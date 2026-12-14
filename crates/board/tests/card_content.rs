use panda_board::{
    Attribution, Board, Card, CardContent, Column, ContentPatch,
    ContentUpdate::{Clear, Keep, Set},
    Dependency, Edit, PartialEdit, Pause, SeedCard, SeedParent,
};
use rusqlite::{Connection, params};
use std::path::Path;
use tempfile::tempdir;

fn content(description: &str, checks: &[&str]) -> CardContent {
    CardContent {
        description: description.into(),
        acceptance_checks: checks.iter().map(|s| (*s).into()).collect(),
    }
}
fn patch(description: &str, checks: &[&str]) -> ContentPatch {
    ContentPatch {
        description: Set(description.into()),
        acceptance_checks: Set(checks.iter().map(|s| (*s).into()).collect()),
    }
}
fn assert_reopen(path: &Path, id: i64, expected: &CardContent) -> anyhow::Result<Board> {
    let board = Board::open(path)?;
    assert_eq!(&board.card_with_content(id)?.1, expected);
    Ok(board)
}
#[test]
fn mixed_edits_are_single_revision_fenced_and_rollback_on_history_failure() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("board.sqlite");
    let actor = Attribution::new("mixed");
    let mut board = Board::open(&path)?;
    let root = board.create_project("root", &actor)?;
    let card = board.create_card_with_content(
        root.id,
        "before",
        Column::Backlog,
        &patch("old", &["one"]),
        &actor,
    )?;
    let claim = board.claim(card.id, "worker", 10, 100)?;
    let edit = PartialEdit {
        title: Some("after".into()),
        column: Some(Column::Blocked),
        pause: Some(Pause::Paused),
        parent_id: None,
    };
    let updated = board.edit_card_with_content(
        card.id,
        card.revision,
        &edit,
        &patch("new", &["two"]),
        &actor,
    )?;
    assert_eq!(updated.revision, card.revision + 1);
    assert_eq!(updated.title, "after");
    assert_eq!(
        board.card_with_content(card.id)?.1,
        content("new", &["two"])
    );
    assert_eq!(board.history(card.id)?.len(), 2);
    assert!(board.complete(&claim, 11).is_err());
    let before = board.card_with_content(card.id)?;
    let history = board.history(card.id)?;
    assert!(
        board
            .edit_card_with_content(
                card.id,
                card.revision,
                &edit,
                &patch("stale", &["bad"]),
                &actor
            )
            .is_err()
    );
    assert_eq!(board.card_with_content(card.id)?, before);
    assert_eq!(board.history(card.id)?, history);
    let db = Connection::open(&path)?;
    db.execute_batch("CREATE TRIGGER fail_mixed_history BEFORE INSERT ON card_history BEGIN SELECT RAISE(ABORT, 'injected'); END;")?;
    let edit2 = PartialEdit {
        title: Some("must rollback".into()),
        ..edit
    };
    assert!(
        board
            .edit_card_with_content(
                card.id,
                updated.revision,
                &edit2,
                &patch("must rollback", &["bad"]),
                &actor
            )
            .is_err()
    );
    assert_eq!(board.card_with_content(card.id)?, before);
    assert_eq!(board.history(card.id)?, history);
    Ok(())
}

#[test]
fn competing_mixed_edits_never_commit_partial_values() -> anyhow::Result<()> {
    use std::sync::{Arc, Barrier};
    let dir = tempdir()?;
    let path = dir.path().join("board.sqlite");
    let mut board = Board::open(&path)?;
    let actor = Attribution::new("seed");
    let root = board.create_project("root", &actor)?;
    let card = board.create_card(root.id, "start", Column::Backlog, &actor)?;
    let gate = Arc::new(Barrier::new(3));
    let threads: Vec<_> = ["one", "two"]
        .into_iter()
        .map(|value| {
            let path = path.clone();
            let gate = gate.clone();
            let card = card.clone();
            std::thread::spawn(move || {
                let mut board = Board::open(path).unwrap();
                let edit = PartialEdit {
                    title: Some(value.into()),
                    ..Default::default()
                };
                gate.wait();
                board
                    .edit_card_with_content(
                        card.id,
                        card.revision,
                        &edit,
                        &patch(value, &[value]),
                        &Attribution::new(value),
                    )
                    .is_ok()
            })
        })
        .collect();
    gate.wait();
    let wins = threads
        .into_iter()
        .map(|t| t.join().unwrap())
        .filter(|won| *won)
        .count();
    assert_eq!(wins, 1);
    let (after, content) = board.card_with_content(card.id)?;
    assert_eq!(after.revision, 2);
    assert_eq!(after.title, content.description);
    assert_eq!(content.acceptance_checks, vec![after.title.clone()]);
    let history = board.history(card.id)?;
    assert_eq!(history.len(), 2);
    assert_eq!(history[1].attribution.actor, after.title);
    Ok(())
}

fn metadata(path: &Path) -> anyhow::Result<Vec<(i64, String, String)>> {
    let db = Connection::open(path)?;
    let mut s = db.prepare("SELECT card_id,job_key,job FROM runtime_meta ORDER BY card_id")?;
    let rows = s
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

#[test]
fn exact_content_omissions_independent_edits_and_clears_survive_reopen() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("board.sqlite");
    let actor = Attribution::new("Marten");
    let mut b = Board::open(&path)?;
    let root = b.create_project("project", &actor)?;
    let checks = &[" check ", "✓", " check ", ""];
    let initial = content(" first\n第二 line\n\n", checks);
    let mut card = b.create_card_with_content(
        root.id,
        "ordinary",
        Column::Backlog,
        &patch(&initial.description, checks),
        &actor,
    )?;
    assert_eq!(
        b.card_with_content(card.id)?,
        (card.clone(), initial.clone())
    );
    assert_eq!(card.revision, 1);
    assert_eq!(b.history(card.id)?[0].attribution, actor);
    drop(b);
    let mut b = assert_reopen(&path, card.id, &initial)?;

    for (change, expected) in [
        (
            ContentPatch {
                description: Set("edited\n  description".into()),
                ..Default::default()
            },
            content("edited\n  description", checks),
        ),
        (
            ContentPatch {
                acceptance_checks: Set(vec!["b".into(), "a".into()]),
                ..Default::default()
            },
            content("edited\n  description", &["b", "a"]),
        ),
        (
            patch("both\nfields", &["2", "1"]),
            content("both\nfields", &["2", "1"]),
        ),
        (
            ContentPatch {
                description: Clear,
                acceptance_checks: Keep,
            },
            content("", &["2", "1"]),
        ),
        (
            patch("restore", &["restored"]),
            content("restore", &["restored"]),
        ),
        (
            ContentPatch {
                acceptance_checks: Clear,
                ..Default::default()
            },
            content("restore", &[]),
        ),
        (patch("", &[]), CardContent::default()),
    ] {
        let previous = card.revision;
        card = b.edit_card_content(card.id, previous, &change, &actor)?;
        assert_eq!(card.revision, previous + 1);
        assert_eq!(
            b.card_with_content(card.id)?,
            (card.clone(), expected.clone())
        );
        drop(b);
        b = assert_reopen(&path, card.id, &expected)?;
    }

    for (initial, expected) in [
        (ContentPatch::default(), CardContent::default()),
        (
            ContentPatch {
                description: Set("only description".into()),
                ..Default::default()
            },
            content("only description", &[]),
        ),
        (
            ContentPatch {
                acceptance_checks: Set(vec!["only check".into()]),
                ..Default::default()
            },
            content("", &["only check"]),
        ),
        (
            ContentPatch {
                description: Clear,
                acceptance_checks: Clear,
            },
            CardContent::default(),
        ),
    ] {
        let created =
            b.create_card_with_content(root.id, "defaults", Column::Backlog, &initial, &actor)?;
        drop(b);
        b = assert_reopen(&path, created.id, &expected)?;
    }
    Ok(())
}

#[test]
fn stale_writers_history_claim_fencing_and_failed_storage_are_atomic() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("board.sqlite");
    let actor = Attribution {
        actor: "writer".into(),
        reason: Some("clarify".into()),
        origin: Some("test".into()),
    };
    let mut b = Board::open(&path)?;
    let root = b.create_project("root", &actor)?;
    let card = b.create_card_with_content(
        root.id,
        "card",
        Column::Backlog,
        &patch("original", &["x", "y"]),
        &actor,
    )?;
    let mut other = Board::open(&path)?;
    let updated = b.edit_card_content(
        card.id,
        card.revision,
        &patch("winner", &["y", "x"]),
        &actor,
    )?;
    let before = b.card_with_content(card.id)?;
    let history = b.history(card.id)?;
    let dependencies = b.dependencies(card.id)?;
    let attempts = b.attempts(card.id)?;
    let products = b.products(card.id)?;
    let err = other
        .edit_card_content(card.id, card.revision, &patch("loser", &["bad"]), &actor)
        .unwrap_err();
    assert_eq!(err.to_string(), "revision conflict");
    assert_eq!(b.card_with_content(card.id)?, before);
    assert_eq!(b.history(card.id)?, history);
    assert_eq!(b.dependencies(card.id)?, dependencies);
    assert_eq!(b.attempts(card.id)?, attempts);
    assert_eq!(b.products(card.id)?, products);
    assert_eq!(history.last().unwrap().attribution, actor);
    assert!(
        b.edit_card_content(
            card.id,
            updated.revision,
            &ContentPatch::default(),
            &Attribution::new("  ")
        )
        .is_err()
    );
    assert!(
        b.edit_card_content(-1, 1, &ContentPatch::default(), &actor)
            .is_err()
    );
    assert!(b.card_with_content(-1).is_err());
    assert!(
        b.edit_card_content(
            root.id,
            root.revision,
            &patch("not a card", &["check"]),
            &actor
        )
        .is_err()
    );
    let claim = b.claim(card.id, "worker", 10, 10)?;
    let edited =
        b.edit_card_content(card.id, updated.revision, &ContentPatch::default(), &actor)?;
    assert_eq!(edited.revision, updated.revision + 1);
    assert!(
        b.publish(&claim, "output", "text", "stale", "", 11)
            .is_err()
    );
    assert!(b.complete(&claim, 11).is_err());
    let replacement = b.claim(card.id, "replacement", 20, 10)?;
    assert_eq!(replacement.card_revision, edited.revision);
    b.relinquish(&replacement, 21)?;
    drop(other);
    let db = Connection::open(&path)?;
    db.execute_batch("CREATE TRIGGER fail_content BEFORE UPDATE ON runtime_board_card_content BEGIN SELECT RAISE(ABORT, 'injected failure'); END;")?;
    let before = b.card_with_content(card.id)?;
    let history = b.history(card.id)?;
    assert!(
        b.edit_card_content(card.id, edited.revision, &patch("fail", &["fail"]), &actor)
            .is_err()
    );
    assert_eq!(b.card_with_content(card.id)?, before);
    assert_eq!(b.history(card.id)?, history);
    db.execute_batch("DROP TRIGGER fail_content; CREATE TRIGGER fail_history BEFORE INSERT ON card_history BEGIN SELECT RAISE(ABORT, 'injected history failure'); END;")?;
    assert!(
        b.edit_card_content(
            card.id,
            edited.revision,
            &patch("rolled back", &["after write"]),
            &actor
        )
        .is_err()
    );
    assert_eq!(b.card_with_content(card.id)?, before);
    assert_eq!(b.history(card.id)?, history);
    let cards = b.cards()?;
    assert!(
        b.create_card_with_content(
            root.id,
            "failed create",
            Column::Backlog,
            &patch("content", &["check"]),
            &actor
        )
        .is_err()
    );
    assert_eq!(b.cards()?, cards);
    db.execute_batch("DROP TRIGGER fail_history;")?;
    db.execute(
        "UPDATE runtime_board_card_content SET acceptance_checks='not json' WHERE card_id=?1",
        [card.id],
    )?;
    assert!(b.card_with_content(card.id).is_err());
    assert!(
        b.edit_card_content(card.id, edited.revision, &ContentPatch::default(), &actor)
            .is_err()
    );
    assert_eq!(b.get_card(card.id)?, before.0);
    assert_eq!(b.history(card.id)?, history);
    Ok(())
}

#[test]
fn simultaneous_writers_have_one_winner() -> anyhow::Result<()> {
    use std::{
        sync::{Arc, Barrier},
        thread,
    };
    let dir = tempdir()?;
    let path = dir.path().join("board.sqlite");
    let actor = Attribution::new("writer");
    let mut board = Board::open(&path)?;
    let root = board.create_project("project", &actor)?;
    let card = board.create_card_with_content(
        root.id,
        "child",
        Column::Backlog,
        &patch("start", &["start"]),
        &actor,
    )?;
    drop(board);
    let barrier = Arc::new(Barrier::new(3));
    let workers: Vec<_> = ["first", "second"]
        .into_iter()
        .map(|value| {
            let b = Board::open(&path)?;
            Ok((b, value))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let workers: Vec<_> = workers
        .into_iter()
        .map(|(mut b, value)| {
            let barrier = barrier.clone();
            let id = card.id;
            let revision = card.revision;
            thread::spawn(move || -> anyhow::Result<bool> {
                barrier.wait();
                match b.edit_card_content(
                    id,
                    revision,
                    &patch(value, &[value]),
                    &Attribution::new(value),
                ) {
                    Ok(_) => Ok(true),
                    Err(err) if err.to_string() == "revision conflict" => Ok(false),
                    Err(err) => Err(err),
                }
            })
        })
        .collect();
    barrier.wait();
    let winners: Vec<_> = workers
        .into_iter()
        .map(|w| w.join().unwrap())
        .collect::<anyhow::Result<Vec<_>>>()?;
    assert_eq!(winners.iter().filter(|won| **won).count(), 1);
    let b = Board::open(&path)?;
    let (current, current_content) = b.card_with_content(card.id)?;
    assert_eq!(current.revision, card.revision + 1);
    assert!(
        current_content == content("first", &["first"])
            || current_content == content("second", &["second"])
    );
    assert_eq!(b.history(card.id)?.len(), 2);
    drop(b);
    let b = assert_reopen(&path, card.id, &current_content)?;
    assert_eq!(b.get_card(card.id)?, current);
    Ok(())
}

#[test]
fn paired_reads_remain_coherent_while_a_writer_updates() -> anyhow::Result<()> {
    use std::{
        sync::{
            Arc, Barrier,
            atomic::{AtomicBool, Ordering},
        },
        thread,
    };
    let dir = tempdir()?;
    let path = dir.path().join("snapshot.sqlite");
    let actor = Attribution::new("writer");
    let mut b = Board::open(&path)?;
    let root = b.create_project("root", &actor)?;
    let card = b.create_card_with_content(
        root.id,
        "child",
        Column::Backlog,
        &patch("1", &["1"]),
        &actor,
    )?;
    let barrier = Arc::new(Barrier::new(2));
    let done = Arc::new(AtomicBool::new(false));
    let mut writer_board = Board::open(&path)?;
    let writer_barrier = barrier.clone();
    let writer_done = done.clone();
    let writer = thread::spawn(move || -> anyhow::Result<()> {
        writer_barrier.wait();
        for revision in 2..=101 {
            let value = revision.to_string();
            writer_board.edit_card_content(
                card.id,
                revision - 1,
                &patch(&value, &[&value]),
                &Attribution::new("writer"),
            )?;
        }
        writer_done.store(true, Ordering::SeqCst);
        Ok(())
    });
    barrier.wait();
    // Bounded even if the writer fails before setting its completion flag.
    for _ in 0..10_000 {
        let (card, body) = b.card_with_content(card.id)?;
        assert_eq!(body.description, card.revision.to_string());
        assert_eq!(body.acceptance_checks, vec![card.revision.to_string()]);
        if done.load(Ordering::SeqCst) {
            break;
        }
    }
    writer.join().unwrap()?;
    drop(b);
    let b = Board::open(path)?;
    assert_eq!(b.card_with_content(card.id)?.0.revision, 101);
    Ok(())
}

#[test]
fn existing_callers_and_protected_runtime_metadata_are_untouched() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("board.sqlite");
    let actor = Attribution::new("planner");
    let mut b = Board::open(&path)?;
    let root = b.create_project("project", &actor)?;
    let feature = b.create_card(root.id, "feature", Column::Backlog, &actor)?;
    let plan_card = b.create_card(feature.id, "plan", Column::Backlog, &actor)?;
    let plan_claim = b.claim(plan_card.id, "planner", 1, 10)?;
    let plan = b.finish(
        &plan_claim,
        "work-graph",
        "planning",
        r#"{"acceptance_checks":["planned protected check"]}"#,
        "criteria",
        2,
    )?;
    let db = Connection::open(&path)?;
    db.execute_batch("CREATE TABLE runtime_meta(card_id INTEGER PRIMARY KEY, job_key TEXT UNIQUE NOT NULL, job TEXT NOT NULL); CREATE TABLE runtime_sessions(digest TEXT PRIMARY KEY, card_id INTEGER NOT NULL, activation INTEGER NOT NULL, lease TEXT NOT NULL, snapshot TEXT NOT NULL); CREATE TABLE runtime_queue(card_id INTEGER PRIMARY KEY, retry_at INTEGER NOT NULL, reason TEXT NOT NULL);")?;
    let job = r#"{"key":"feature","kind":"project","description":"reviewed","output":"","feature":{"id":"f","title":"Brief","actor":"A","acceptance_checks":["protected 1","protected 2"],"release":false}}"#;
    db.execute(
        "INSERT INTO runtime_meta VALUES(?1,?2,?3)",
        params![feature.id, "feature/f", job],
    )?;
    db.execute(
        "INSERT INTO runtime_sessions VALUES('digest',?1,4,'lease','feature snapshot')",
        [feature.id],
    )?;
    db.execute(
        "INSERT INTO runtime_queue VALUES(?1,7,'reason')",
        [feature.id],
    )?;
    drop(db);
    let original = metadata(&path)?;
    let runtime_extra = |path: &Path| -> anyhow::Result<(String, String)> {
        let db = Connection::open(path)?;
        Ok((db.query_row("SELECT digest||':'||card_id||':'||activation||':'||lease||':'||snapshot FROM runtime_sessions", [], |r| r.get(0))?, db.query_row("SELECT card_id||':'||retry_at||':'||reason FROM runtime_queue", [], |r| r.get(0))?))
    };
    let original_extra = runtime_extra(&path)?;
    let mut card = b.create_card_with_content(
        feature.id,
        "ordinary",
        Column::Backlog,
        &patch("body", &["a", "b"]),
        &actor,
    )?;
    assert_eq!(metadata(&path)?, original);
    let mut feature = b.edit_card_content(
        feature.id,
        feature.revision,
        &patch("not a brief", &["not feature checks"]),
        &actor,
    )?;
    assert_eq!(metadata(&path)?, original);
    for p in [
        ContentPatch {
            description: Set("changed".into()),
            ..Default::default()
        },
        ContentPatch {
            acceptance_checks: Set(vec!["b".into(), "a".into()]),
            ..Default::default()
        },
        patch("both", &["two", "one"]),
        ContentPatch {
            description: Clear,
            ..Default::default()
        },
        ContentPatch {
            acceptance_checks: Clear,
            ..Default::default()
        },
    ] {
        feature = b.edit_card_content(feature.id, feature.revision, &p, &actor)?;
        assert_eq!(metadata(&path)?, original);
        assert_eq!(runtime_extra(&path)?, original_extra);
        assert_eq!(b.get_product(plan.id)?, plan);
        card = b.edit_card_content(card.id, card.revision, &p, &actor)?;
        assert_eq!(metadata(&path)?, original);
        assert_eq!(runtime_extra(&path)?, original_extra);
        assert_eq!(b.get_product(plan.id)?, plan);
        assert_eq!(b.output(plan_card.id, "work-graph")?, Some(plan.clone()));
    }
    card = b.edit_card_content(card.id, card.revision, &patch("body", &["a", "b"]), &actor)?;
    assert_eq!(metadata(&path)?, original);
    let legacy = b.create_card(root.id, "old API", Column::Backlog, &actor)?;
    assert_eq!(b.card_with_content(legacy.id)?.1, CardContent::default());
    let literal = Card {
        id: card.id,
        parent_id: card.parent_id,
        title: card.title.clone(),
        column: card.column,
        pause: card.pause,
        revision: card.revision,
    };
    assert_eq!(literal, card);
    let edited = b.edit_card(
        card.id,
        card.revision,
        &Edit {
            title: "renamed".into(),
            column: card.column,
            pause: card.pause,
            parent_id: card.parent_id,
        },
        &actor,
    )?;
    let edited = b.add_dependency(
        edited.id,
        edited.revision,
        Dependency::Completion(legacy.id),
        &actor,
    )?;
    let edited =
        b.edit_card_content(edited.id, edited.revision, &ContentPatch::default(), &actor)?;
    assert_eq!(
        b.history(edited.id)?.last().unwrap().dependencies,
        vec![Dependency::Completion(legacy.id)]
    );
    let seeded = b.seed_graph(
        &[SeedCard {
            parent: SeedParent::Existing(edited.id),
            title: "seeded".into(),
            column: Column::Backlog,
            pause: Pause::Inherit,
        }],
        &[],
        &actor,
    )?;
    assert_eq!(b.card_with_content(seeded[0].id)?.1, CardContent::default());
    let seeded_content = b.edit_card_content(
        seeded[0].id,
        seeded[0].revision,
        &patch("lifecycle", &["kept"]),
        &actor,
    )?;
    let claim = b.claim(seeded_content.id, "worker", 10, 10)?;
    b.publish(&claim, "out", "text", "payload", "criteria", 11)?;
    b.complete(&claim, 12)?;
    assert_eq!(
        b.card_with_content(seeded_content.id)?.1,
        content("lifecycle", &["kept"])
    );
    assert_eq!(
        b.card_with_content(card.id)?.1,
        content("body", &["a", "b"])
    );
    b.seed_graph_with(
        &[SeedCard {
            parent: SeedParent::Existing(root.id),
            title: "callback seed".into(),
            column: Column::Backlog,
            pause: Pause::Inherit,
        }],
        &[],
        &actor,
        |_, _| Ok(()),
    )?;
    assert_eq!(b.card_with_content(root.id)?.1, CardContent::default());
    assert_eq!(metadata(&path)?, original);
    drop(b);
    let b = Board::open(&path)?;
    assert_eq!(
        b.card_with_content(card.id)?.1,
        content("body", &["a", "b"])
    );
    assert_eq!(b.card_with_content(feature.id)?.1, CardContent::default());
    assert_eq!(b.card_with_content(root.id)?.1, CardContent::default());
    assert_eq!(metadata(&path)?, original);
    assert_eq!(runtime_extra(&path)?, original_extra);
    assert_eq!(b.get_product(plan.id)?, plan);
    Ok(())
}
