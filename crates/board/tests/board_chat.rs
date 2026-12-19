use panda_board::{
    Attribution, Board, CardContent, Column, Pause,
    board_chat::{
        ChatError, HISTORY_TURNS, MAX_MESSAGE_BYTES, Proposal, ProposalKind, Role, Snapshot,
    },
};
use rusqlite::Connection;
use std::{sync::Barrier, thread};

fn proposal(kind: ProposalKind, title: &str) -> Proposal {
    Proposal {
        kind,
        title: title.into(),
        description: String::new(),
        acceptance_checks: Vec::new(),
    }
}

fn code(result: anyhow::Result<Snapshot>, expected: ChatError) {
    assert_eq!(
        result.unwrap_err().downcast_ref::<ChatError>(),
        Some(&expected)
    );
}

#[test]
fn exact_scopes_and_only_constrained_creation() -> anyhow::Result<()> {
    let mut board = Board::open(":memory:")?;
    let actor = Attribution::new("Reviewer");
    let root = board.create_project("Existing", &actor)?;
    let parent = board.create_card(root.id, "Parent", Column::Ideas, &actor)?;
    let draft = Proposal {
        description: "Stored description".into(),
        acceptance_checks: vec!["First".into(), "Second".into()],
        ..proposal(ProposalKind::Idea, "Stored title")
    };
    for (scope, draft) in [
        (0, &draft),
        (root.id, &proposal(ProposalKind::Project, "New")),
    ] {
        assert_eq!(
            board
                .append_board_chat(scope, 0, "Ask", "Answer", Some(draft))
                .unwrap_err()
                .downcast_ref::<ChatError>()
                .unwrap()
                .code(),
            "invalid_input"
        );
        assert_eq!(board.read_board_chat(scope)?.version, 0);
    }
    let invalid_project = Proposal {
        description: " ".into(),
        ..proposal(ProposalKind::Project, "Not title only")
    };
    assert!(
        board
            .append_board_chat(0, 0, "Ask", "Answer", Some(&invalid_project))
            .is_err()
    );
    code(board.read_board_chat(i64::MAX), ChatError::ScopeNotFound);
    code(
        board.append_board_chat(i64::MAX, 0, "Ask", "Answer", None),
        ChatError::ScopeNotFound,
    );
    code(
        board.confirm_board_chat(i64::MAX, 0, "Reviewer"),
        ChatError::ScopeNotFound,
    );
    assert!(board.read_board_chat(-1).is_err());
    assert!(
        board
            .append_board_chat(0, -1, "Ask", "Answer", None)
            .is_err()
    );
    assert!(
        board
            .append_board_chat(0, 0, &"é".repeat(MAX_MESSAGE_BYTES / 2 + 1), "Answer", None)
            .is_err()
    );
    assert!(
        board
            .append_board_chat(0, 0, "Ask\0", "Answer", None)
            .is_err()
    );
    assert!(board.append_board_chat(0, 0, "Ask", "  \n", None).is_err());
    assert_eq!(board.read_board_chat(0)?.version, 0);

    board.append_board_chat(parent.id, 0, "Ask parent", "Answer parent", Some(&draft))?;
    board.append_board_chat(root.id, 0, "Ask root", "Answer root", None)?;
    assert!(board.read_board_chat(0)?.messages.is_empty());
    assert!(board.read_board_chat(root.id)?.proposal.is_none());
    code(
        board.confirm_board_chat(root.id, 1, "Reviewer"),
        ChatError::NoProposal,
    );
    assert!(board.confirm_board_chat(parent.id, 1, " ").is_err());
    assert_eq!(board.cards()?, vec![root.clone(), parent.clone()]);
    assert_eq!(
        board.read_board_chat(parent.id)?.proposal,
        Some(draft.clone())
    );
    let receipt = board.confirm_board_chat(parent.id, 1, "Reviewer")?;
    assert_eq!(receipt.version, 2);
    assert!(receipt.proposal.is_none());
    let created = receipt.created_id.unwrap();
    let (card, content) = board.card_with_content(created)?;
    assert_eq!(card.parent_id, Some(parent.id));
    assert_eq!(card.column, Column::Ideas);
    assert_eq!(card.pause, Pause::Inherit);
    assert_eq!(card.title, draft.title);
    assert_eq!(content.description, draft.description);
    assert_eq!(content.acceptance_checks, draft.acceptance_checks);
    assert_eq!(board.history(created)?[0].attribution, actor);
    assert_eq!(board.get_card(parent.id)?, parent);
    assert_eq!(board.get_card(root.id)?, root);
    assert!(board.read_board_chat(created)?.messages.is_empty());

    let duplicate = proposal(ProposalKind::Project, "Existing");
    let pending = board.append_board_chat(0, 0, "Ask", "Answer", Some(&duplicate))?;
    code(
        board.confirm_board_chat(0, 1, "Reviewer"),
        ChatError::DuplicateProject,
    );
    assert_eq!(board.read_board_chat(0)?, pending);
    let new = proposal(ProposalKind::Project, "New root");
    board.append_board_chat(0, 1, "Try again", "Answer", Some(&new))?;
    code(
        board.confirm_board_chat(0, 1, "Reviewer"),
        ChatError::StaleVersion,
    );
    let id = board
        .confirm_board_chat(0, 2, "Reviewer")?
        .created_id
        .unwrap();
    let (project, content) = board.card_with_content(id)?;
    assert_eq!(project.parent_id, None);
    assert_eq!(project.column, Column::Backlog);
    assert_eq!(project.pause, Pause::Paused);
    assert_eq!(project.title, new.title);
    assert_eq!(content, CardContent::default());
    Ok(())
}

#[test]
fn lazy_history_backup_and_lost_confirmation_receipt_survive_restart() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("board.sqlite");
    let backup_path = temp.path().join("backup.sqlite");
    let mut board = Board::open(&path)?;
    let inspection = Connection::open(&path)?;
    let tables = || {
        inspection.query_row(
            "SELECT COUNT(*) FROM sqlite_schema WHERE name GLOB 'runtime_board_chat_*'",
            [],
            |r| r.get::<_, i64>(0),
        )
    };
    assert_eq!(tables()?, 0);
    assert_eq!(board.read_board_chat(0)?.version, 0);
    code(
        board.confirm_board_chat(0, 0, "Reviewer"),
        ChatError::NoProposal,
    );
    assert_eq!(tables()?, 0);

    let turns = HISTORY_TURNS + 4;
    for version in 0..turns {
        let draft = proposal(ProposalKind::Project, "Project");
        board.append_board_chat(
            0,
            version,
            &format!("Question {version}"),
            &format!("Answer {version}"),
            Some(&draft),
        )?;
    }
    assert_eq!(tables()?, 2);
    assert_eq!(
        inspection.query_row("SELECT count(*) FROM runtime_board_chat_turns", [], |r| r
            .get::<_, i64>(
            0
        ))?,
        turns
    );
    let pending = board.read_board_chat(0)?;
    let response = board.confirm_board_chat(0, turns, "Reviewer")?;
    let id = response.created_id.unwrap();
    assert_eq!(response.version, turns + 1);
    assert_eq!(response.messages, pending.messages);
    assert_eq!(response.messages.len(), 2 * HISTORY_TURNS as usize);
    assert_eq!(response.messages.first().unwrap().text, "Question 4");
    assert_eq!(response.messages.first().unwrap().role, Role::User);
    assert_eq!(
        response.messages.last().unwrap().text,
        format!("Answer {}", turns - 1)
    );
    assert_eq!(response.messages.last().unwrap().role, Role::Assistant);
    board.backup(&backup_path)?;
    drop(board);

    for path in [&path, &backup_path] {
        let mut board = Board::open(path)?;
        assert_eq!(board.read_board_chat(0)?, response);
        code(
            board.confirm_board_chat(0, turns, "Reviewer"),
            ChatError::StaleVersion,
        );
        code(
            board.confirm_board_chat(0, turns + 1, "Reviewer"),
            ChatError::NoProposal,
        );
        code(
            board.append_board_chat(0, turns, "Stale", "Stale", None),
            ChatError::StaleVersion,
        );
        assert_eq!(board.read_board_chat(0)?.created_id, Some(id));
        assert_eq!(board.cards()?.len(), 1);
        board.append_board_chat(0, turns + 1, "Next", "No draft", None)?;
        assert_eq!(board.read_board_chat(0)?.created_id, None);
        assert_eq!(board.read_board_chat(0)?.proposal, None);
    }
    assert_eq!(
        inspection.query_row("SELECT count(*) FROM runtime_board_chat_turns", [], |r| r
            .get::<_, i64>(
            0
        ))?,
        turns + 1
    );
    Ok(())
}

#[test]
fn concurrent_appends_and_confirms_only_commit_once() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("board.sqlite");
    let mut board = Board::open(&path)?;
    let parent = board
        .create_project("Root", &Attribution::new("Reviewer"))?
        .id;
    let contender = |confirm: bool| {
        let ready = Barrier::new(2);
        let race = |mut board: Board| {
            ready.wait();
            if confirm {
                board.confirm_board_chat(parent, 1, "Reviewer")
            } else {
                board.append_board_chat(
                    parent,
                    0,
                    "Question",
                    "Answer",
                    Some(&proposal(ProposalKind::Idea, "Idea")),
                )
            }
        };
        let a = Board::open(&path).unwrap();
        let b = Board::open(&path).unwrap();
        thread::scope(|s| {
            let t = s.spawn(|| race(a));
            [race(b), t.join().unwrap()]
        })
    };
    for confirm in [false, true] {
        let [first, second] = contender(confirm);
        let (winner, loser) = if first.is_ok() {
            (first, second)
        } else {
            (second, first)
        };
        assert_eq!(board.read_board_chat(parent)?, winner?);
        code(loser, ChatError::StaleVersion);
    }
    assert_eq!(board.child_counts(parent)?, (0, 0));
    assert_eq!(board.read_board_chat(parent)?.messages.len(), 2);
    Ok(())
}

#[test]
fn confirmation_rolls_back_creation_if_proposal_consumption_fails() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("board.sqlite");
    let mut board = Board::open(&path)?;
    let parent = board.create_project("Parent", &Attribution::new("Reviewer"))?;
    let draft = proposal(ProposalKind::Idea, "Idea");
    let pending = board.append_board_chat(parent.id, 0, "Question", "Answer", Some(&draft))?;
    let conn = Connection::open(&path)?;
    conn.execute_batch(
        "CREATE TRIGGER fail_consume BEFORE UPDATE ON runtime_board_chat_heads
        WHEN NEW.created_id IS NOT NULL BEGIN SELECT RAISE(ABORT, 'fault'); END;",
    )?;
    assert!(board.confirm_board_chat(parent.id, 1, "Reviewer").is_err());
    assert_eq!(board.cards()?, vec![parent.clone()]);
    assert_eq!(board.read_board_chat(parent.id)?, pending);
    conn.execute_batch("DROP TRIGGER fail_consume;")?;
    assert!(
        board
            .confirm_board_chat(parent.id, 1, "Reviewer")?
            .created_id
            .is_some()
    );
    Ok(())
}
