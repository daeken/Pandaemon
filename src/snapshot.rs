//! Recovery snapshots. The caller must keep all application writes quiescent for
//! the entire capture; SQLite and the transcript files have no shared transaction.
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{
    Connection, OpenFlags,
    backup::{Backup, StepResult},
};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

// Capture is performed with a private, quiesced state directory. Check each
// entry before opening it; callers must prevent concurrent path replacement.
fn check_entry(path: &Path, directory: bool) -> Result<Option<fs::Metadata>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let kind = meta.file_type();
    ensure!(
        !kind.is_symlink()
            && if directory {
                kind.is_dir()
            } else {
                kind.is_file()
            },
        "unsafe snapshot source entry: {}",
        path.display()
    );
    #[cfg(unix)]
    if !directory {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            meta.nlink() == 1,
            "hard-linked snapshot source entry: {}",
            path.display()
        );
    }
    Ok(Some(meta))
}

fn require_dir(path: &Path) -> Result<()> {
    ensure!(
        check_entry(path, true)?.is_some(),
        "missing directory: {}",
        path.display()
    );
    Ok(())
}

struct Transcript {
    id: std::ffi::OsString,
    path: PathBuf,
    len: u64,
}

fn transcripts(live: &Path) -> Result<Vec<Transcript>> {
    let dir = live.join("transcripts");
    if check_entry(&dir, true)?.is_none() {
        return Ok(Vec::new());
    }
    let mut result = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let id = entry.file_name();
        let card = entry.path();
        require_dir(&card)?;
        for item in fs::read_dir(&card)? {
            ensure!(
                item?.file_name() == "transcript.jsonl",
                "unexpected transcript directory entry"
            );
        }
        let path = card.join("transcript.jsonl");
        let meta = check_entry(&path, false)?.context("missing transcript")?;
        result.push(Transcript {
            id,
            path,
            len: meta.len(),
        });
    }
    Ok(result)
}

fn backup_database(
    live: &Path,
    destination: &Path,
    #[cfg(test)] fault: Option<BackupFault>,
) -> Result<()> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let source =
        Connection::open_with_flags(live, flags).context("open live database read-only")?;
    source.busy_timeout(Duration::from_millis(100))?;
    let mut target = Connection::open(destination).context("create snapshot database")?;
    target.busy_timeout(Duration::from_millis(100))?;
    #[cfg(test)]
    if let Some(BackupFault::SqlitePageLimit(pages)) = fault {
        // Only this private destination connection is capped, never the source.
        let actual: u32 =
            target.query_row(&format!("PRAGMA max_page_count={pages}"), [], |r| r.get(0))?;
        assert_eq!(actual, pages);
    }
    {
        let backup = Backup::new(&source, &mut target)?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match backup.step(128)? {
                StepResult::Done => break,
                StepResult::Busy | StepResult::Locked => thread::sleep(Duration::from_millis(10)),
                StepResult::More => {}
                _ => bail!("unexpected SQLite backup status"),
            }
            ensure!(
                Instant::now() < deadline,
                "SQLite backup did not finish within the time limit"
            );
        }
    }
    let mut stmt = target.prepare("PRAGMA quick_check")?;
    let results = stmt.query_map([], |row| row.get::<_, String>(0))?;
    let mut rows = 0;
    for row in results {
        let result = row?;
        ensure!(
            result == "ok",
            "snapshot database failed quick_check: {result}"
        );
        rows += 1;
    }
    ensure!(
        rows == 1,
        "snapshot database returned no valid quick_check result"
    );
    drop(stmt);
    target.close().map_err(|(_, error)| error)?;
    File::open(destination)?.sync_all()?;
    Ok(())
}

/// Capture into an existing empty directory. Partial output must be discarded
/// by the caller on error; it is never suitable for recovery.
pub fn capture(live: &Path, destination: &Path) -> Result<()> {
    capture_inner(
        live,
        destination,
        #[cfg(test)]
        None,
    )
}

fn capture_inner(
    live: &Path,
    destination: &Path,
    #[cfg(test)] fault: Option<BackupFault>,
) -> Result<()> {
    require_dir(live)?;
    require_dir(destination)?;
    let output = File::open(destination)?;
    ensure!(
        fs::read_dir(destination)?.next().is_none(),
        "snapshot destination is not empty"
    );
    let source_path = live.canonicalize()?;
    let target_path = destination.canonicalize()?;
    ensure!(
        !target_path.starts_with(&source_path) && !source_path.starts_with(&target_path),
        "snapshot and live directories overlap"
    );

    // Validate sidecars as well; a symlink or hard link must not be followed.
    let db = check_entry(&live.join("board.sqlite"), false)?;
    for name in [
        "board.sqlite-wal",
        "board.sqlite-shm",
        "board.sqlite-journal",
    ] {
        let sidecar = check_entry(&live.join(name), false)?;
        ensure!(
            db.is_some() || sidecar.is_none(),
            "database sidecar exists without a database"
        );
    }
    let captured = transcripts(live)?;
    if db.is_some() {
        backup_database(
            &source_path.join("board.sqlite"),
            &destination.join("board.sqlite"),
            #[cfg(test)]
            fault,
        )?;
    }
    if !captured.is_empty() {
        let transcript_dir = destination.join("transcripts");
        fs::create_dir(&transcript_dir)?;
        for transcript in captured {
            let card_dir: PathBuf = transcript_dir.join(&transcript.id);
            fs::create_dir(&card_dir)?;
            let mut target = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(card_dir.join("transcript.jsonl"))?;
            check_entry(&transcript.path, false)?.context("transcript disappeared")?;
            let mut source = File::open(&transcript.path)?;
            #[cfg(test)]
            if let Some(BackupFault::TranscriptWrite(errno)) = fault {
                return Err(io::Error::from_raw_os_error(errno))
                    .context("write snapshot transcript");
            }
            let copied = io::copy(&mut (&mut source).take(transcript.len), &mut target)?;
            ensure!(
                copied == transcript.len,
                "transcript was truncated during capture"
            );
            target.sync_all()?;
            File::open(&card_dir)?.sync_all()?;
        }
        File::open(&transcript_dir)?.sync_all()?;
    }
    output.sync_all()?;
    Ok(())
}

#[path = "snapshot/recovery.rs"]
mod recovery;
pub(super) use recovery::{publish, restore};

#[cfg(test)]
#[path = "snapshot/storage_failure_tests.rs"]
mod storage_failure_tests;

#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) enum BackupFault {
    TranscriptWrite(i32),
    SqlitePageLimit(u32),
}

#[cfg(test)]
std::thread_local! {
    // Only publication consumes this one-shot fault; rehearsal copies do not.
    pub(crate) static BACKUP_FAULT: std::cell::Cell<Option<BackupFault>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    fn dirs() -> (TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let live = temp.path().join("live");
        let dest = temp.path().join("snapshot");
        fs::create_dir(&live).unwrap();
        fs::create_dir(&dest).unwrap();
        (temp, live, dest)
    }

    #[test]
    fn captures_committed_wal_and_transcript() {
        let (_temp, live, dest) = dirs();
        let db = Connection::open(live.join("board.sqlite")).unwrap();
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        db.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        db.execute_batch(
            "CREATE TABLE items (value TEXT); INSERT INTO items VALUES ('committed');",
        )
        .unwrap();
        assert!(live.join("board.sqlite-wal").exists());
        fs::create_dir_all(live.join("transcripts/123")).unwrap();
        fs::write(
            live.join("transcripts/123/transcript.jsonl"),
            b"{\"event\":1}\n",
        )
        .unwrap();
        fs::write(live.join("writer.lock"), b"lock").unwrap();
        capture(&live, &dest).unwrap();
        let copied = Connection::open(dest.join("board.sqlite")).unwrap();
        assert_eq!(
            copied
                .query_row("SELECT value FROM items", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "committed"
        );
        assert_eq!(
            fs::read(dest.join("transcripts/123/transcript.jsonl")).unwrap(),
            b"{\"event\":1}\n"
        );
        assert!(!dest.join("writer.lock").exists());
    }

    #[test]
    fn allows_empty_first_install() {
        let (_temp, live, dest) = dirs();
        capture(&live, &dest).unwrap();
        assert_eq!(fs::read_dir(dest).unwrap().count(), 0);
    }

    #[test]
    fn rejects_links_and_nonempty_destination() {
        let (_temp, live, dest) = dirs();
        fs::create_dir_all(live.join("transcripts/a")).unwrap();
        fs::write(live.join("original"), b"outside").unwrap();
        symlink(
            live.join("original"),
            live.join("transcripts/a/transcript.jsonl"),
        )
        .unwrap();
        assert!(capture(&live, &dest).is_err());
        fs::remove_file(live.join("transcripts/a/transcript.jsonl")).unwrap();
        fs::hard_link(
            live.join("original"),
            live.join("transcripts/a/transcript.jsonl"),
        )
        .unwrap();
        assert!(capture(&live, &dest).is_err());
        fs::write(dest.join("exists"), b"x").unwrap();
        assert!(capture(&live, &dest).is_err());
    }

    #[test]
    fn rejects_linked_database_and_orphan_sidecar() {
        let (_temp, live, dest) = dirs();
        let external = live.parent().unwrap().join("external");
        fs::write(&external, b"not a database").unwrap();
        symlink(&external, live.join("board.sqlite")).unwrap();
        assert!(capture(&live, &dest).is_err());
        fs::remove_file(live.join("board.sqlite")).unwrap();
        fs::write(live.join("board.sqlite-wal"), b"orphan").unwrap();
        assert!(capture(&live, &dest).is_err());
    }

    #[test]
    fn rejects_bad_database_and_nested_destinations() {
        let (_temp, live, dest) = dirs();
        fs::write(live.join("board.sqlite"), b"not a database").unwrap();
        assert!(capture(&live, &dest).is_err());
        let inside = live.join("inside");
        fs::create_dir(&inside).unwrap();
        assert!(capture(&live, &inside).is_err());
    }
}
