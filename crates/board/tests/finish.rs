use panda_board::{Attribution, Board, Column, Edit, Pause};
use rusqlite::Connection;
use tempfile::tempdir;

#[test]
fn finish_is_atomic_and_fenced() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("board.sqlite");
    let mut board = Board::open(&path)?;
    let actor = Attribution::new("user");
    let root = board.create_project("project", &actor)?;
    let card = board.create_card(root.id, "work", Column::Backlog, &actor)?;
    let claim = board.claim(card.id, "worker", 1, 10)?;

    // Fail the final status update after publication has run in the transaction.
    let conn = Connection::open(&path)?;
    conn.execute_batch(
        "CREATE TRIGGER fail_completion BEFORE UPDATE OF column_name ON cards
        WHEN NEW.column_name='done' BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
    )?;
    assert!(
        board
            .finish(&claim, "result", "text", "data", "criteria", 2)
            .is_err()
    );
    assert!(board.products(card.id)?.is_empty());
    assert!(board.output(card.id, "result")?.is_none());
    assert_eq!(board.get_card(card.id)?.column, Column::InProgress);
    assert!(!board.attempts(card.id)?[0].ended);
    conn.execute_batch("DROP TRIGGER fail_completion;")?;

    let product = board.finish(&claim, "result", "text", "data", "criteria", 3)?;
    assert_eq!(board.output(card.id, "result")?, Some(product.clone()));
    assert_eq!(board.get_card(card.id)?.column, Column::Done);
    assert!(board.attempts(card.id)?[0].ended);
    assert!(
        board
            .finish(&claim, "result", "text", "data", "criteria", 4)
            .is_err()
    );
    assert_eq!(board.products(card.id)?, vec![product]);

    let other = board.create_card(root.id, "revision fence", Column::Backlog, &actor)?;
    let stale = board.claim(other.id, "worker", 5, 10)?;
    board.edit_card(
        other.id,
        other.revision,
        &Edit {
            title: "revised".into(),
            column: Column::InProgress,
            parent_id: Some(root.id),
            pause: Pause::Inherit,
        },
        &actor,
    )?;
    assert!(
        board
            .finish(&stale, "result", "text", "stale", "criteria", 6)
            .is_err()
    );
    assert!(board.products(other.id)?.is_empty());
    Ok(())
}

#[test]
fn relinquish_preserves_history_and_fences_old_workers() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("board.sqlite");
    let mut board = Board::open(&path)?;
    let actor = Attribution::new("user");
    let root = board.create_project("project", &actor)?;
    let card = board.create_card(root.id, "work", Column::Backlog, &actor)?;
    let old = board.claim(card.id, "old", 10, 10)?;
    let mut imposter = old.clone();
    imposter.worker = "other".into();
    assert!(board.relinquish(&imposter, 11).is_err());
    // A requirements edit fences publishing but does not prevent its holder from releasing.
    board.edit_card(
        card.id,
        card.revision,
        &Edit {
            title: "revised".into(),
            parent_id: Some(root.id),
            column: Column::InProgress,
            pause: Pause::Inherit,
        },
        &actor,
    )?;
    assert!(board.finish(&old, "x", "text", "stale", "", 11).is_err());
    board.relinquish(&old, 11)?;
    assert_eq!(board.get_card(card.id)?.column, Column::Backlog);
    assert!(board.attempts(card.id)?[0].ended);
    assert_eq!(board.history(card.id)?.len(), 2);
    let replacement = board.claim(card.id, "new", 12, 10)?;
    assert!(board.relinquish(&old, 13).is_err());
    assert!(board.finish(&old, "x", "text", "stale", "", 13).is_err());
    board.relinquish(&replacement, 13)?;
    let expired = board.claim(card.id, "expired", 20, 2)?;
    assert!(board.relinquish(&expired, 22).is_err());
    let newer = board.claim(card.id, "newer", 22, 10)?;
    assert!(board.relinquish(&expired, 23).is_err());
    board.relinquish(&newer, 23)?;
    let status_card = board.create_card(root.id, "status", Column::Backlog, &actor)?;
    let claim = board.claim(status_card.id, "worker", 30, 10)?;
    board.edit_card(
        status_card.id,
        status_card.revision,
        &Edit {
            title: status_card.title.clone(),
            parent_id: status_card.parent_id,
            column: Column::Blocked,
            pause: Pause::Inherit,
        },
        &actor,
    )?;
    board.relinquish(&claim, 31)?;
    assert_eq!(board.get_card(status_card.id)?.column, Column::Blocked);
    drop(board);
    let board = Board::open(path)?;
    assert_eq!(board.get_card(card.id)?.column, Column::Backlog);
    assert_eq!(board.attempts(card.id)?.len(), 4);
    Ok(())
}

#[test]
fn runtime_tables_and_indexes_survive_reopen_and_legacy_adoption() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("board.sqlite");
    let mut board = Board::open(&path)?;
    let project = board.create_project("existing", &Attribution::new("user"))?;
    drop(board);
    let conn = Connection::open(&path)?;
    conn.execute_batch(
        "CREATE TABLE runtime_meta(value TEXT);
        CREATE TABLE runtime_queue(id INTEGER PRIMARY KEY, value TEXT);
        CREATE INDEX runtime_queue_value ON runtime_queue(value);
        INSERT INTO runtime_meta VALUES('retained');
        PRAGMA user_version=0;",
    )?;
    drop(conn);
    let board = Board::open(&path)?;
    assert_eq!(board.get_card(project.id)?.title, "existing");
    drop(board);
    let board = Board::open(&path)?;
    drop(board);
    let conn = Connection::open(&path)?;
    assert_eq!(
        conn.query_row("SELECT value FROM runtime_meta", [], |r| r
            .get::<_, String>(0))?,
        "retained"
    );
    assert_eq!(
        conn.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))?,
        1
    );
    Ok(())
}
