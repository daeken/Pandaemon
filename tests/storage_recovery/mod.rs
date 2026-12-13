use super::*;
use rusqlite::{Connection, OpenFlags};

const TRANSCRIPT: &str = "transcripts/1/transcript.jsonl";

fn partial_migration(h: &Harness) -> PathBuf {
    let script = h.proxy("partial-migration");
    let source = fs::read_to_string(&script).unwrap();
    assert_eq!(source.matches("child = subprocess.Popen").count(), 1);
    fs::write(
        &script,
        source.replace(
            "child = subprocess.Popen",
            &format!(
                "{}\nchild = subprocess.Popen",
                include_str!("../fixtures/partial_migration.py"),
            ),
        ),
    )
    .unwrap();
    script
}

fn has_partial_migration(data: &Path) -> bool {
    let db =
        Connection::open_with_flags(data.join("board.sqlite"), OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    db.query_row(
        "SELECT count(*) FROM pragma_table_info('cards') WHERE name='partially_migrated'",
        [],
        |row| row.get::<_, u32>(0),
    )
    .unwrap()
        == 1
}

#[test]
fn failed_live_migration_restores_original_state_or_refuses_if_backup_is_incomplete() {
    for complete_backup in [true, false] {
        let mut h = Harness::new(350);
        h.confirmed(&h.server, "first");
        let current = h.edit("quiesced title", true, "Sera");
        h.ok(&["ask", "1", "--message", "What evidence is recorded?"]);
        let data = h.home().join("data");
        let original = fs::read(data.join(TRANSCRIPT)).unwrap();
        if !complete_backup {
            fs::write(
                data.join("custom.conf"),
                b"not covered by current snapshot format",
            )
            .unwrap();
        }
        let candidate = partial_migration(&h);
        let queued = h.deploy(&candidate, "partial-migration");
        let failed = h.outcome("partial-migration", "failed");
        let receipt = &failed["deployments"]["partial-migration"];
        assert_eq!(
            failed["confirmed"]["sha256"],
            pandaemon::digest(&h.server).unwrap()
        );
        assert!(
            failed["rejected"]
                .as_array()
                .unwrap()
                .contains(&queued["release"]["sha256"])
        );
        assert!(
            fs::read_to_string(h.home().join(receipt["log"].as_str().unwrap()))
                .unwrap()
                .contains("injected migration failure after committing step 1")
        );
        let backup = h.home().join("backups/partial-migration");
        assert!(!has_partial_migration(&backup));
        assert_eq!(fs::read(backup.join(TRANSCRIPT)).unwrap(), original);
        let mut fragment = original.clone();
        fragment.extend_from_slice(b"candidate fragment\n");
        if complete_backup {
            assert!(receipt["reason"].as_str().unwrap().contains("restored"));
            h.wait(|j| j["phase"] == "running");
            assert_eq!(h.show(), current);
            assert!(!has_partial_migration(&data));
            assert_eq!(fs::read(data.join(TRANSCRIPT)).unwrap(), original);
            let damaged = h.home().join(".restore-partial-migration/damaged");
            assert!(has_partial_migration(&damaged));
            assert_eq!(fs::read(damaged.join(TRANSCRIPT)).unwrap(), fragment);
        } else {
            assert_eq!(failed["phase"], "recovery");
            assert!(
                receipt["reason"]
                    .as_str()
                    .unwrap()
                    .contains("no complete restore coverage")
            );
            assert!(has_partial_migration(&data));
            assert_eq!(fs::read(data.join(TRANSCRIPT)).unwrap(), fragment);
            assert_eq!(
                fs::read(data.join("custom.conf")).unwrap(),
                b"not covered by current snapshot format"
            );
            assert!(!h.cmd(&["show"]).status.success());
            h.stop();
            h.start(350);
            assert_eq!(h.status()["phase"], "recovery");
            let generation = h.status()["generation"].clone();
            let replacement = h.proxy("normal");
            h.deploy(&replacement, "unreconciled");
            let refused = h.outcome("unreconciled", "failed");
            assert_eq!(refused["phase"], "recovery");
            assert_eq!(refused["generation"], generation);
            assert!(
                refused["deployments"]["unreconciled"]["reason"]
                    .as_str()
                    .unwrap()
                    .contains("operator reconciliation")
            );
            assert!(has_partial_migration(&data));
        }
    }
}
