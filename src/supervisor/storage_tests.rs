use super::*;
use rusqlite::Connection;
use std::os::unix::fs::PermissionsExt;

// Minimal private-protocol fixture: no external service or fixture worker.
fn build(home: &Path, name: &str, startup: &str) -> Release {
    let path = home.join(name);
    let protocol = crate::protocol::VERSION;
    fs::write(&path, format!(r#"#!/bin/sh
{startup}
parent=${{0%/*}}
digest=${{parent##*/}}
tick=0
while IFS= read -r request; do
    case "$request" in
        '"Probe"')
            tick=$((tick + 1))
            printf '{{"Health":{{"sha256":"%s","generation":%s,"tick":%s,"protocol":{protocol}}}}}\n' "$digest" "$2" "$tick"
            ;;
        '"Admit"'|'"Drain"') printf '"Ok"\n' ;;
        *) exit 1 ;;
    esac
done
"#)).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    releases::stage(home, &path, name.into(), None).unwrap()
}

#[test]
fn injected_enospc_during_preparation_resumes_confirmed_without_launching_candidate() {
    assert_preparation_failure(
        snapshot::BackupFault::TranscriptWrite(libc::ENOSPC),
        &format!(
            "write snapshot transcript: {}",
            std::io::Error::from_raw_os_error(libc::ENOSPC)
        ),
    );
}

#[test]
fn sqlite_full_during_preparation_resumes_confirmed_without_launching_candidate() {
    assert_preparation_failure(
        snapshot::BackupFault::SqlitePageLimit(1),
        "database or disk is full",
    );
}

fn assert_preparation_failure(fault: snapshot::BackupFault, cause: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    let data = home.join("data");
    let transcript = data.join("transcripts/1/transcript.jsonl");
    fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    for dir in ["backups", "logs", "clients"] {
        fs::create_dir(home.join(dir)).unwrap();
    }
    fs::write(&transcript, b"preserve transcript\n").unwrap();
    let db = Connection::open(data.join("board.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE board (title TEXT); INSERT INTO board VALUES ('original')")
        .unwrap();
    drop(db);
    let confirmed = build(&home, "confirmed", "");
    let candidate = build(
        &home,
        "candidate",
        "if [ \"$#\" -eq 2 ]; then : > candidate-launched; fi",
    );
    change(&home, |j| {
        j.confirmed = Some(confirmed.clone());
        Ok(())
    })
    .unwrap();
    let mut supervisor = Supervisor {
        home: home.clone(),
        timing: Timing {
            readiness: Duration::from_secs(3),
            trial: Duration::from_secs(3),
            probe: Duration::from_millis(30),
        },
        live: None,
        next_probe: Instant::now(),
        promote_after: None,
    };
    supervisor.resume().unwrap();
    let receipt = releases::submit(
        &home,
        "full".to_owned(),
        Some(candidate.clone()),
        None,
        false,
    )
    .unwrap();
    let before = releases::read(&home).unwrap();
    snapshot::BACKUP_FAULT.set(Some(fault));
    supervisor.deploy(&before, &receipt).unwrap();
    let after = releases::read(&home).unwrap();
    let receipt = &after.deployments["full"];
    assert_eq!(receipt.outcome, Outcome::Failed);
    let reason = receipt.reason.as_deref().unwrap();
    assert!(
        reason.starts_with(&format!("preparation failed: {cause}")),
        "{reason}"
    );
    assert_eq!(after.phase, Phase::Running);
    assert_eq!(
        after.generation,
        before.generation + 1,
        "only confirmed restarted"
    );
    assert_eq!(after.confirmed.unwrap(), confirmed);
    assert!(after.pending.is_none());
    assert!(!after.rejected.contains(&candidate.sha256));
    assert!(supervisor.live.is_some());
    assert!(!data.join("candidate-launched").exists());
    assert_eq!(fs::read_dir(home.join("backups")).unwrap().count(), 0);
    assert_eq!(fs::read(&transcript).unwrap(), b"preserve transcript\n");
    let db = Connection::open(&data.join("board.sqlite")).unwrap();
    assert_eq!(
        db.query_row("SELECT title FROM board", [], |row| row.get::<_, String>(0))
            .unwrap(),
        "original"
    );
}
