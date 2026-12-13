//! Regression examples from card 13, product 4 v1 and approval 5 v1.
use panda_board::{Attribution, Board, Column};

#[test]
fn committed_direct_children_only() -> anyhow::Result<()> {
    let mut board = Board::open(":memory:")?;
    let actor = Attribution::new("counts-test");
    let parent = board.create_project("Feature", &actor)?;
    let child = board.create_card(parent.id, "In scope", Column::Backlog, &actor)?;
    board.create_card(parent.id, "Idea", Column::Ideas, &actor)?;
    let grandchild = board.create_card(child.id, "Grandchild", Column::Backlog, &actor)?;
    let claim = board.claim(grandchild.id, "test", 1, 60)?;
    board.complete(&claim, 2)?;
    // A completed grandchild is not a completed child of the root.
    assert_eq!(board.child_counts(parent.id)?, (0, 1));
    assert_eq!(board.child_counts(child.id)?, (1, 1));
    Ok(())
}

#[test]
fn counts_follow_direct_committed_children_through_edits_and_restart() -> anyhow::Result<()> {
    use panda_board::{Dependency, Edit, Pause};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("board.sqlite");
    let mut board = Board::open(&path)?;
    let actor = Attribution::new("counts-test");
    let a = board.create_project("A", &actor)?;
    let b = board.create_project("B", &actor)?;
    assert_eq!(board.child_counts(a.id)?, (0, 0));
    assert!(board.child_counts(999_999).is_err());
    let idea = board.create_card(a.id, "Idea", Column::Ideas, &actor)?;
    assert_eq!(board.child_counts(a.id)?, (0, 0));
    let committed = board.edit_card(
        idea.id,
        idea.revision,
        &Edit {
            title: idea.title.clone(),
            column: Column::Backlog,
            pause: idea.pause,
            parent_id: idea.parent_id,
        },
        &actor,
    )?;
    assert_eq!(board.child_counts(a.id)?, (0, 1));
    let claim = board.claim(committed.id, "worker", 1, 60)?;
    board.finish(
        &claim,
        "review",
        "review",
        "{\"verdict\":\"adverse\"}",
        "criteria",
        2,
    )?;
    let done = board.get_card(committed.id)?;
    assert_eq!(board.child_counts(a.id)?, (1, 1));
    let done = board.edit_card(
        done.id,
        done.revision,
        &Edit {
            title: done.title.clone(),
            column: done.column,
            pause: Pause::Paused,
            parent_id: done.parent_id,
        },
        &actor,
    )?;
    assert_eq!(board.child_counts(a.id)?, (1, 1)); // own pause
    let a = board.edit_card(
        a.id,
        a.revision,
        &Edit {
            title: a.title.clone(),
            column: a.column,
            pause: Pause::Paused,
            parent_id: a.parent_id,
        },
        &actor,
    )?;
    let done = board.edit_card(
        done.id,
        done.revision,
        &Edit {
            title: done.title.clone(),
            column: done.column,
            pause: Pause::Inherit,
            parent_id: done.parent_id,
        },
        &actor,
    )?;
    assert_eq!(board.child_counts(a.id)?, (1, 1)); // inherited pause
    let backlog = board.create_card(a.id, "Unfinished", Column::Backlog, &actor)?;
    let grandchild = board.create_card(backlog.id, "Grandchild", Column::Backlog, &actor)?;
    // Unpause temporarily so the grandchild can finish. A pause doesn't affect counts.
    let a = board.edit_card(
        a.id,
        a.revision,
        &Edit {
            title: a.title.clone(),
            column: a.column,
            pause: Pause::Normal,
            parent_id: a.parent_id,
        },
        &actor,
    )?;
    let claim = board.claim(grandchild.id, "worker", 3, 60)?;
    board.complete(&claim, 4)?;
    board.add_dependency(
        backlog.id,
        backlog.revision,
        Dependency::Completion(done.id),
        &actor,
    )?;
    assert_eq!(board.child_counts(a.id)?, (1, 2));
    assert_eq!(board.child_counts(backlog.id)?, (1, 1));
    assert!(
        board
            .edit_card(
                done.id,
                done.revision - 1,
                &Edit {
                    title: done.title.clone(),
                    column: done.column,
                    pause: done.pause,
                    parent_id: Some(b.id)
                },
                &actor
            )
            .is_err()
    );
    assert_eq!(board.child_counts(a.id)?, (1, 2));
    assert_eq!(board.child_counts(b.id)?, (0, 0));
    let moved = board.edit_card(
        done.id,
        done.revision,
        &Edit {
            title: done.title.clone(),
            column: done.column,
            pause: done.pause,
            parent_id: Some(b.id),
        },
        &actor,
    )?;
    assert_eq!(board.child_counts(a.id)?, (0, 1));
    assert_eq!(board.child_counts(b.id)?, (1, 1));
    let reopened = board.edit_card(
        moved.id,
        moved.revision,
        &Edit {
            title: moved.title.clone(),
            column: Column::Backlog,
            pause: moved.pause,
            parent_id: moved.parent_id,
        },
        &actor,
    )?;
    assert_eq!(board.child_counts(b.id)?, (0, 1));
    drop(board);
    let board = Board::open(&path)?;
    assert_eq!(board.child_counts(a.id)?, (0, 1));
    assert_eq!(board.child_counts(b.id)?, (0, 1));
    assert_eq!(board.get_card(reopened.id)?.column, Column::Backlog);
    Ok(())
}

#[test]
fn counts_propagate_database_read_errors() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("board.sqlite");
    let mut board = Board::open(&path)?;
    let root = board.create_project("root", &Attribution::new("test"))?;
    let other = rusqlite::Connection::open(&path)?;
    other.execute_batch("PRAGMA foreign_keys=OFF; DROP TABLE cards;")?;
    assert!(board.child_counts(root.id).is_err());
    Ok(())
}

#[test]
fn all_columns_count_only_done_and_exclude_ideas() -> anyhow::Result<()> {
    let mut board = Board::open(":memory:")?;
    let actor = Attribution::new("test");
    let root = board.create_project("Root", &actor)?;
    board.create_card(root.id, "Idea", Column::Ideas, &actor)?;
    board.create_card(root.id, "Backlog", Column::Backlog, &actor)?;
    board.create_card(root.id, "Ready", Column::Ready, &actor)?;
    board.create_card(root.id, "Blocked", Column::Blocked, &actor)?;
    let running = board.create_card(root.id, "Running", Column::Backlog, &actor)?;
    board.claim(running.id, "worker", 1, 60)?;
    let done = board.create_card(root.id, "Done", Column::Backlog, &actor)?;
    let claim = board.claim(done.id, "worker", 1, 60)?;
    board.complete(&claim, 2)?;
    assert_eq!(board.child_counts(root.id)?, (1, 5));
    Ok(())
}
