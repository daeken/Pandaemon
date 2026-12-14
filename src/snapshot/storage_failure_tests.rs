use super::{BACKUP_FAULT, BackupFault, publish, restore};
use rusqlite::{Connection, OpenFlags};
use std::{
    fs::{self, File},
    io,
    path::Path,
};

fn lock_writer(dir: &Path) -> anyhow::Result<File> {
    let lock = File::options()
        .read(true)
        .write(true)
        .open(dir.join("writer.lock"))?;
    lock.try_lock()?;
    Ok(lock)
}

const TRANSCRIPT: &str = "transcripts/one/transcript.jsonl";
const ORIGINAL: &[u8] = b"{\"actor\":\"Sera\",\"event\":\"acknowledged\"}\n";

fn fixture(home: &Path) -> Connection {
    let data = home.join("data");
    fs::create_dir_all(data.join("transcripts/one")).unwrap();
    fs::create_dir(home.join("backups")).unwrap();
    fs::File::create(data.join("writer.lock")).unwrap();
    fs::write(data.join(TRANSCRIPT), ORIGINAL).unwrap();
    let db = Connection::open(data.join("board.sqlite")).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
         CREATE TABLE items (value TEXT); INSERT INTO items VALUES ('committed');",
    )
    .unwrap();
    assert!(data.join("board.sqlite-wal").exists());
    db
}

fn assert_original(data: &Path) {
    let board =
        Connection::open_with_flags(data.join("board.sqlite"), OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let value: String = board
        .query_row("SELECT value FROM items", [], |r| r.get(0))
        .unwrap();
    assert_eq!(value, "committed");
    let extra: u32 = board
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='half_migrated'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(extra, 0);
    assert_eq!(fs::read(data.join(TRANSCRIPT)).unwrap(), ORIGINAL);
}

#[test]
fn enospc_during_backup_write_does_not_publish_or_modify_live_data() {
    let home = tempfile::tempdir().unwrap();
    let live_db = fixture(home.path());
    let data = home.path().join("data");
    let backups = home.path().join("backups");

    // A genuine io::Error carrying ENOSPC, injected at the first transcript
    // write after real SQLite backup pages have been copied and synced. No
    // blocks are reserved or exhausted on the host.
    BACKUP_FAULT.set(Some(BackupFault::TranscriptWrite(libc::ENOSPC)));
    let err = publish(&data, &backups, "attempt").unwrap_err();
    assert!(err.to_string().contains("write snapshot transcript"));
    assert_eq!(
        err.downcast_ref::<io::Error>().unwrap().raw_os_error(),
        Some(libc::ENOSPC)
    );
    assert_eq!(
        fs::read_dir(&backups).unwrap().count(),
        0,
        "partial backup escaped staging"
    );
    assert_original(&data);

    // Refuse to restore from failed capture. Retrying without the fault captures
    // the original committed WAL contents and matching transcript.
    let err = restore(home.path(), "attempt", |_| -> anyhow::Result<File> {
        panic!("no backup to install")
    })
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("no published pre-admission backup")
    );
    publish(&data, &backups, "retry").unwrap();
    assert_original(&backups.join("retry"));
    drop(live_db);
}

#[test]
fn sqlite_full_during_backup_discards_staging_and_leaves_source_readable() {
    let home = tempfile::tempdir().unwrap();
    let live_db = fixture(home.path());
    let data = home.path().join("data");
    let backups = home.path().join("backups");
    let pages: u32 = live_db
        .query_row("PRAGMA page_count", [], |row| row.get(0))
        .unwrap();
    assert!(pages > 1, "fixture must exceed the destination page limit");

    BACKUP_FAULT.set(Some(BackupFault::SqlitePageLimit(1)));
    let err = publish(&data, &backups, "sqlite-full").unwrap_err();
    let sqlite = err.downcast_ref::<rusqlite::Error>().unwrap();
    assert_eq!(
        sqlite.sqlite_error().unwrap().extended_code,
        rusqlite::ffi::SQLITE_FULL
    );
    assert_eq!(fs::read_dir(&backups).unwrap().count(), 0);
    assert_original(&data);

    // Retry with the same ID and no fault while the committed WAL is still open.
    publish(&data, &backups, "sqlite-full").unwrap();
    assert_original(&backups.join("sqlite-full"));
    drop(live_db);
}

#[test]
fn interrupted_restore_can_resume_after_either_directory_rename() {
    for rename_count in 0..=2 {
        let home = tempfile::tempdir().unwrap();
        let data = home.path().join("data");
        let db = fixture(home.path());
        let backups = home.path().join("backups");
        publish(&data, &backups, "trial").unwrap();
        db.execute_batch("CREATE TABLE half_migrated (value TEXT)")
            .unwrap();
        drop(db);
        fs::write(data.join(TRANSCRIPT), b"candidate fragment\n").unwrap();
        // Model filesystem states left by a restart mid-restore. The process
        // test covers real candidate startup; these do not simulate power loss.
        let work = home.path().join(".restore-trial");
        let stage = work.join("stage");
        let damaged = work.join("damaged");
        if rename_count > 0 {
            fs::create_dir_all(&stage).unwrap();
            super::capture(&backups.join("trial"), &stage).unwrap();
            fs::hard_link(data.join("writer.lock"), stage.join("writer.lock")).unwrap();
            fs::rename(&data, &damaged).unwrap();
            if rename_count == 2 {
                fs::rename(&stage, &data).unwrap();
            }
        }
        let mut held = None;
        restore(home.path(), "trial", |dir| {
            assert_eq!(dir, if rename_count == 0 { &data } else { &damaged });
            let owner = lock_writer(dir)?;
            held = Some(owner.try_clone()?);
            Ok(owner)
        })
        .unwrap();
        let next = File::options()
            .read(true)
            .write(true)
            .open(data.join("writer.lock"))
            .unwrap();
        assert!(
            matches!(next.try_lock(), Err(std::fs::TryLockError::WouldBlock)),
            "the installed data bypassed the old directory's writer lock"
        );
        // Another parallel test may fork and temporarily inherit the descriptor.
        held.as_ref().unwrap().unlock().unwrap();
        drop(held);
        next.try_lock().unwrap();
        assert_original(&data);
        assert_original(&backups.join("trial"));
        assert_eq!(
            fs::read(damaged.join(TRANSCRIPT)).unwrap(),
            b"candidate fragment\n"
        );
        assert!(!stage.exists());
    }
}

#[test]
fn interrupted_restore_refuses_stage_with_a_distinct_lock() {
    let home = tempfile::tempdir().unwrap();
    drop(fixture(home.path()));
    let data = home.path().join("data");
    let backups = home.path().join("backups");
    publish(&data, &backups, "trial").unwrap();
    let work = home.path().join(".restore-trial");
    let stage = work.join("stage");
    fs::create_dir_all(&stage).unwrap();
    super::capture(&backups.join("trial"), &stage).unwrap();
    File::create(stage.join("writer.lock")).unwrap();
    let err = restore(home.path(), "trial", lock_writer).unwrap_err();
    assert!(
        err.to_string()
            .contains("do not share the held writer lock")
    );
    assert_original(&data);
    assert_original(&stage);
    assert!(!work.join("damaged").exists());
}

#[test]
fn snapshot_with_uncovered_state_is_not_eligible_for_automatic_restore() {
    let home = tempfile::tempdir().unwrap();
    drop(fixture(home.path()));
    let data = home.path().join("data");
    fs::write(data.join("extra.conf"), "original config").unwrap();
    publish(&data, &home.path().join("backups"), "trial").unwrap();
    let err = restore(home.path(), "trial", |_| -> anyhow::Result<File> {
        panic!("backup is incomplete")
    })
    .unwrap_err();
    assert!(err.to_string().contains("no complete restore coverage"));
    assert_original(&data);
    assert_eq!(
        fs::read_to_string(data.join("extra.conf")).unwrap(),
        "original config"
    );
    assert!(!home.path().join(".restore-trial").exists());
}
