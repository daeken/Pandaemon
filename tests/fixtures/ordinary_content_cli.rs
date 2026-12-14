use super::*;
use serde_json::json;

fn read_both(h: &Harness, id: i64, description: &str, checks: &[&str], revision: i64) -> Value {
    let board = h.ok(&["board"]);
    let card = board["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
        .unwrap();
    let history = h.ok(&["history", &id.to_string()]);
    for c in [card, &history["card"]] {
        assert_eq!(
            c["ordinary_content"],
            json!({"description":description,"acceptance_checks":checks})
        );
        assert_eq!(c["revision"], revision);
    }
    history
}

#[test]
fn cli_updates_preserve_oversized_omitted_fields_in_both_directions() {
    use panda_board::{Attribution, Board, Column, ContentPatch, ContentUpdate};
    let h = Harness::new(350);
    h.confirmed(&h.server, "oversized-fixture");
    let path = h.home().join("data/board.sqlite");
    for size in [130_000, 950_000] {
        for description_is_large in [true, false] {
            let huge = "x".repeat(size);
            let mut board = Board::open(&path).unwrap();
            let patch = if description_is_large {
                ContentPatch {
                    description: ContentUpdate::Set(huge.clone()),
                    acceptance_checks: ContentUpdate::Set(vec!["small".into()]),
                }
            } else {
                ContentPatch {
                    description: ContentUpdate::Set("small".into()),
                    acceptance_checks: ContentUpdate::Set(vec![huge.clone()]),
                }
            };
            let card = board
                .create_card_with_content(
                    1,
                    "oversized",
                    Column::Backlog,
                    &patch,
                    &Attribution::new("seed"),
                )
                .unwrap();
            drop(board);
            let id = card.id.to_string();
            let flags = if description_is_large {
                ["--acceptance-check", "changed"]
            } else {
                ["--description", "changed"]
            };
            assert_eq!(
                h.ok(&[
                    "update",
                    &id,
                    "--revision",
                    "1",
                    "--actor",
                    "Ada",
                    flags[0],
                    flags[1]
                ]),
                json!({"id":card.id,"revision":2})
            );
            if size == 130_000 {
                if description_is_large {
                    read_both(&h, card.id, &huge, &["changed"], 2);
                } else {
                    read_both(&h, card.id, "changed", &[&huge], 2);
                }
            } else {
                assert!(!h.cmd(&["history", &id]).status.success());
            }
            let clear = if description_is_large {
                "--clear-acceptance-checks"
            } else {
                "--clear-description"
            };
            assert_eq!(
                h.ok(&["update", &id, "--revision", "2", "--actor", "Ada", clear]),
                json!({"id":card.id,"revision":3})
            );
            let board = Board::open(&path).unwrap();
            let (after, content) = board.card_with_content(card.id).unwrap();
            assert_eq!(after.revision, 3);
            if description_is_large {
                assert_eq!(content.description, huge);
                assert!(content.acceptance_checks.is_empty());
            } else {
                assert_eq!(content.description, "");
                assert_eq!(content.acceptance_checks, vec![huge]);
            }
            assert_eq!(board.history(card.id).unwrap().len(), 3);
            drop(board);
            // Remove large content so the next board fixture can be read.
            let mut board = Board::open(&path).unwrap();
            board
                .edit_card_content(
                    card.id,
                    3,
                    &ContentPatch {
                        description: ContentUpdate::Clear,
                        acceptance_checks: ContentUpdate::Clear,
                    },
                    &Attribution::new("cleanup"),
                )
                .unwrap();
        }
    }
}

#[test]
fn unsupported_server_rejects_content_without_false_success() {
    let h = Harness::new(350);
    let old = h.proxy("unsupported-content");
    h.confirmed(&old, "old-server");
    let legacy = h.ok(&["add", "1", "--title", "legacy", "--actor", "Ada"]);
    let id = legacy["id"].as_i64().unwrap().to_string();
    let before = h.ok(&["board"]);
    let history = h.ok(&["history", &id]);
    let result = h.cmd(&[
        "update",
        &id,
        "--revision",
        "1",
        "--actor",
        "Ada",
        "--title",
        "must not change",
        "--clear-acceptance-checks",
    ]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("no legacy fallback"));
    assert_eq!(h.ok(&["history", &id]), history);
    let output = h.cmd(&[
        "add",
        "1",
        "--title",
        "must not exist",
        "--actor",
        "Ada",
        "--description",
        "content",
    ]);
    assert!(!output.status.success());
    assert_eq!(h.ok(&["board"]), before);
}

#[test]
fn actual_cli_content_round_trip_updates_clear_conflict_and_restart() {
    let mut h = Harness::new(350);
    let installed = h.confirmed(&h.server, "content-fixture");
    let description = "  first\n第二行 🐼 \n";
    let checks = [" a ", "重复\nline", "", " a "];
    let receipt = h.ok(&[
        "add",
        "1",
        "--title",
        "Content",
        "--actor",
        "Ada",
        "--description",
        description,
        "--acceptance-check",
        checks[0],
        "--acceptance-check",
        checks[1],
        "--acceptance-check",
        checks[2],
        "--acceptance-check",
        checks[3],
    ]);
    let id = receipt["id"].as_i64().unwrap();
    assert_eq!(receipt, json!({"id":id,"revision":1}));
    read_both(&h, id, description, &checks, 1);
    let id = id.to_string();
    let result = h.ok(&[
        "update",
        &id,
        "--revision",
        "1",
        "--actor",
        "Ada",
        "--description",
        "new\n description",
    ]);
    assert_eq!(result["revision"], 2);
    read_both(&h, id.parse().unwrap(), "new\n description", &checks, 2);
    h.ok(&[
        "update",
        &id,
        "--revision",
        "2",
        "--actor",
        "Ada",
        "--acceptance-check",
        "",
        "--acceptance-check",
        " x ",
    ]);
    read_both(
        &h,
        id.parse().unwrap(),
        "new\n description",
        &["", " x "],
        3,
    );
    h.ok(&[
        "update",
        &id,
        "--revision",
        "3",
        "--actor",
        "Ada",
        "--title",
        "mixed",
        "--description",
        "both",
        "--pause",
        "paused",
        "--column",
        "blocked",
        "--acceptance-check",
        "new",
    ]);
    let before = read_both(&h, id.parse().unwrap(), "both", &["new"], 4);
    assert_eq!(before["card"]["title"], "mixed");
    assert_eq!(before["card"]["pause"], "Paused");
    assert_eq!(before["card"]["column"], "Blocked");
    let stale = h.cmd(&[
        "update",
        &id,
        "--revision",
        "3",
        "--actor",
        "Ada",
        "--title",
        "stale",
        "--description",
        "lost",
    ]);
    assert!(!stale.status.success());
    assert_eq!(
        read_both(&h, id.parse().unwrap(), "both", &["new"], 4),
        before
    );
    let oversized = "\n".repeat(64_000); // raw argument fits; JSON escaping crosses the cap
    for option in ["--description", "--acceptance-check"] {
        let failed = h.cmd(&[
            "update",
            &id,
            "--revision",
            "4",
            "--actor",
            "Ada",
            "--title",
            "too big",
            option,
            &oversized,
        ]);
        assert!(!failed.status.success());
        assert!(String::from_utf8_lossy(&failed.stderr).contains("size limit"));
    }
    for flags in [
        vec!["--description", "x", "--clear-description"],
        vec!["--clear-description", "--description", "x"],
        vec!["--acceptance-check", "x", "--clear-acceptance-checks"],
        vec!["--clear-acceptance-checks", "--acceptance-check", "x"],
        vec!["--description", "x", "--description", "y"],
        vec!["--clear-description", "--clear-description"],
        vec!["--description", "--clear-description"],
        vec!["--acceptance-check", "--clear-description"],
    ] {
        let mut args = vec!["update", &id, "--revision", "4", "--actor", "Ada"];
        args.extend(flags);
        assert!(!h.cmd(&args).status.success());
    }
    assert_eq!(
        read_both(&h, id.parse().unwrap(), "both", &["new"], 4),
        before
    );
    h.ok(&[
        "update",
        &id,
        "--revision",
        "4",
        "--actor",
        "Ada",
        "--clear-description",
    ]);
    read_both(&h, id.parse().unwrap(), "", &["new"], 5);
    h.ok(&[
        "update",
        &id,
        "--revision",
        "5",
        "--actor",
        "Ada",
        "--description=-again",
        "--clear-acceptance-checks",
    ]);
    read_both(&h, id.parse().unwrap(), "-again", &[], 6);
    h.ok(&[
        "update",
        &id,
        "--revision",
        "6",
        "--actor",
        "Ada",
        "--acceptance-check",
        "",
    ]);
    read_both(&h, id.parse().unwrap(), "-again", &[""], 7);
    h.ok(&[
        "update",
        &id,
        "--revision",
        "7",
        "--actor",
        "Ada",
        "--clear-description",
        "--clear-acceptance-checks",
    ]);
    read_both(&h, id.parse().unwrap(), "", &[], 8);
    h.ok(&[
        "update",
        &id,
        "--revision",
        "8",
        "--actor",
        "Ada",
        "--description",
        description,
        "--acceptance-check",
        "last",
    ]);
    let legacy = h.ok(&[
        "update",
        &id,
        "--revision",
        "9",
        "--actor",
        "Ada",
        "--title",
        "legacy ordinary edit",
    ]);
    assert!(legacy.get("ordinary_content").is_none());
    read_both(&h, id.parse().unwrap(), description, &["last"], 10);
    h.ok(&[
        "update",
        &id,
        "--revision",
        "10",
        "--actor",
        "Ada",
        "--clear-description",
        "--acceptance-check",
        "mixed",
    ]);
    read_both(&h, id.parse().unwrap(), "", &["mixed"], 11);
    h.ok(&[
        "update",
        &id,
        "--revision",
        "11",
        "--actor",
        "Ada",
        "--description",
        description,
        "--acceptance-check",
        "last",
    ]);
    h.stop();
    h.start(350);
    h.wait(|j| {
        j["phase"] == "running" && j["generation"].as_u64() > installed["generation"].as_u64()
    });
    read_both(&h, id.parse().unwrap(), description, &["last"], 12);
}
