//! Pre-admission restore. Never run this after the durable `Trial` record:
//! an Admit request may already have reached the candidate in that phase.
use super::{capture, check_entry, require_dir};
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File},
    os::unix::fs::MetadataExt,
    path::Path,
};

const COMPLETE: &str = "restore-ready";

fn validate_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
        "invalid deployment ID for recovery"
    );
    Ok(())
}

fn sync_dir(dir: &Path) -> Result<()> {
    File::open(dir)?.sync_all()?;
    Ok(())
}

// The snapshot format covers the database and transcripts. Do not claim a
// complete recovery copy if the quiesced data directory has extra state.
fn covered(data: &Path) -> Result<bool> {
    for entry in fs::read_dir(data)? {
        if !matches!(
            entry?.file_name().to_str(),
            Some(
                "board.sqlite"
                    | "board.sqlite-wal"
                    | "board.sqlite-shm"
                    | "board.sqlite-journal"
                    | "transcripts"
                    | "writer.lock"
            )
        ) {
            return Ok(false);
        }
    }
    Ok(check_entry(&data.join("board.sqlite"), false)?.is_some())
}

/// Atomically publish a complete capture, discarding partial bytes on failure.
pub(crate) fn publish(data: &Path, backups: &Path, id: &str) -> Result<()> {
    validate_id(id)?;
    require_dir(backups)?;
    let tmp = tempfile::tempdir_in(backups)?;
    super::capture_inner(
        data,
        tmp.path(),
        #[cfg(test)]
        super::BACKUP_WRITE_ERROR.take(),
    )?;
    if covered(data)? {
        File::create_new(tmp.path().join(COMPLETE))?.sync_all()?;
        sync_dir(tmp.path())?;
    }
    fs::rename(tmp.path(), backups.join(id)).context("publish recovery snapshot")?;
    sync_dir(backups)
}

// Unlike captured state, the empty coordination file is deliberately linked
// across restores: creating a fresh inode would bypass the held writer lock.
fn verify_lock(dir: &Path, owner: &File) -> Result<()> {
    let named = fs::symlink_metadata(dir.join("writer.lock"))?;
    let held = owner.metadata()?;
    ensure!(
        named.is_file() && (named.dev(), named.ino()) == (held.dev(), held.ino()),
        "ownership uncertain: restore directories do not share the held writer lock"
    );
    Ok(())
}

/// Called only with exclusive supervisor ownership and a still-durable
/// StartingTrial intent. The backup never moves. Keep the failed data under
/// `.restore-<id>/damaged` and let a restarted supervisor finish either rename
/// before it can clear the StartingTrial intent or create/launch `data`.
pub(crate) fn restore(
    home: &Path,
    id: &str,
    confirm_quiescent: impl FnOnce(&Path) -> Result<File>,
) -> Result<()> {
    validate_id(id)?;
    let backups = home.join("backups");
    require_dir(&backups)?;
    let backup = backups.join(id);
    require_dir(&backup).context("no published pre-admission backup")?;
    ensure!(
        check_entry(&backup.join(COMPLETE), false)?.is_some(),
        "backup has no complete restore coverage"
    );
    ensure!(
        check_entry(&backup.join("board.sqlite"), false)?.is_some(),
        "backup has no board database"
    );

    let work = home.join(format!(".restore-{id}"));
    let data = home.join("data");
    let stage = work.join("stage");
    let damaged = work.join("damaged");
    if check_entry(&work, true)?.is_none() {
        fs::create_dir(&work)?;
        sync_dir(home)?;
    }
    let has_data = check_entry(&data, true)?.is_some();
    let has_stage = check_entry(&stage, true)?.is_some();
    let has_damaged = check_entry(&damaged, true)?.is_some();
    let old_state = if has_damaged {
        ensure!(
            has_stage != has_data,
            "ambiguous pre-admission restore directories"
        );
        &damaged
    } else {
        ensure!(
            has_data,
            "missing original state during pre-admission restore"
        );
        &data
    };
    let lock = old_state.join("writer.lock");
    ensure!(
        fs::symlink_metadata(&lock)
            .context("ownership uncertain: cannot inspect original writer lock")?
            .is_file(),
        "ownership uncertain: original writer lock is not a regular file"
    );
    let owner = confirm_quiescent(old_state)?;
    verify_lock(old_state, &owner)?;
    if has_stage || has_damaged {
        let restored = if has_stage { &stage } else { &data };
        verify_lock(restored, &owner)?;
        ensure!(covered(restored)?, "unexpected staged recovery contents");
    }
    if !has_damaged {
        if !has_stage {
            let tmp = tempfile::tempdir_in(&work)?;
            capture(&backup, tmp.path()).context("stage the published backup")?;
            fs::hard_link(&lock, tmp.path().join("writer.lock"))
                .context("preserve writer exclusion in staged state")?;
            verify_lock(tmp.path(), &owner)?;
            sync_dir(tmp.path())?;
            fs::rename(tmp.path(), &stage)?;
        }
        sync_dir(&work)?;
        fs::rename(&data, &damaged).context("retain failed candidate state")?;
    }
    // If restarted immediately after a rename, also flush that rename before
    // advancing. The journal is not cleared until both directory changes are durable.
    sync_dir(&work)?;
    sync_dir(home)?;
    if !has_damaged || has_stage {
        fs::rename(&stage, &data).context("install staged pre-admission state")?;
        sync_dir(&work)?;
        sync_dir(home)?;
    }
    Ok(())
}
