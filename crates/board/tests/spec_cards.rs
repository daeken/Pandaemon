use panda_board::spec_cards::{
    MAX_SPEC_OPERATION_BYTES, SpecOperationCard, SpecOperationError, SpecOperationKind::*,
    SpecOperationSummary,
};
use panda_board::spec_proposal::{
    Action, Assessment, Coverage, Evidence, EvidenceLink, Fields, NodeKind, Observations, RepoRef,
    RequirementId, SourceChange, SpecFields, SpecRef, SpecSnapshot,
};
use panda_board::{
    Attribution, Board, Card, CardContent, Column, ContentPatch, PartialEdit, Pause,
};
use std::collections::BTreeMap;

#[test]
fn board_chat_cannot_create_children_of_spec_operations() -> anyhow::Result<()> {
    use panda_board::board_chat::{ChatError, Proposal, ProposalKind};

    let mut board = Board::open(":memory:")?;
    let project = board.create_project("Project", &actor())?;
    let spec = snapshot(
        "source",
        "digest",
        vec![node("req", "Requirement", NodeKind::Leaf, None)],
    );
    let operation = prepare(&mut board, &project, &spec, true).card;
    let draft = Proposal {
        kind: ProposalKind::Idea,
        title: "Not allowed here".into(),
        description: String::new(),
        acceptance_checks: Vec::new(),
    };
    assert_eq!(board.read_board_chat(operation.id)?.version, 0);
    assert_eq!(
        board
            .append_board_chat(operation.id, 0, "Ask", "Draft", Some(&draft))
            .unwrap_err()
            .downcast_ref(),
        Some(&ChatError::ForbiddenParent)
    );
    assert_eq!(board.read_board_chat(operation.id)?.version, 0);
    assert_eq!(board.cards()?, vec![project, operation]);
    Ok(())
}

#[test]
fn small_summary_and_typed_errors_do_not_require_deserializing_proposals() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("board.sqlite");
    let mut board = Board::open(&path).unwrap();
    let project = board.create_project("Project", &actor()).unwrap();
    assert_eq!(board.spec_operation_summary(project.id).unwrap(), None);
    assert_eq!(
        board.spec_operation(project.id).unwrap_err().downcast_ref(),
        Some(&SpecOperationError::NotFound)
    );
    let spec = snapshot(
        "source",
        "digest",
        vec![node("req", "Earlier", NodeKind::Leaf, None)],
    );
    let pending = prepare(&mut board, &project, &spec, true);
    assert_eq!(
        board.spec_operation_summary(pending.card.id).unwrap(),
        Some(SpecOperationSummary {
            kind: InitialBoard,
            approved: false
        })
    );
    let mut wrong = pending.review();
    wrong.repo.commit = "wrong".into();
    assert_eq!(
        board
            .approve_spec_operation(pending.card.id, &wrong, &actor())
            .unwrap_err()
            .downcast_ref(),
        Some(&SpecOperationError::Stale)
    );
    let receipt = board
        .approve_spec_operation(pending.card.id, &pending.review(), &actor())
        .unwrap();
    assert_eq!(
        board.spec_operation_summary(pending.card.id).unwrap(),
        Some(SpecOperationSummary {
            kind: InitialBoard,
            approved: true
        })
    );
    let work_id = receipt.created[&key("req")];
    board
        .edit_card_with_content(
            work_id,
            1,
            &PartialEdit {
                title: Some("Operator edit".into()),
                ..Default::default()
            },
            &ContentPatch::default(),
            &actor(),
        )
        .unwrap();
    let next = snapshot(
        "source",
        "new",
        vec![node("req", "Spec edit", NodeKind::Leaf, None)],
    );
    let update = prepare(&mut board, &project, &next, false);
    assert_eq!(
        board
            .approve_spec_operation(update.card.id, &update.review(), &actor())
            .unwrap_err()
            .downcast_ref(),
        Some(&SpecOperationError::Conflict)
    );
    drop(board);

    // The summary must not add columns to the existing operation table.
    let conn = rusqlite::Connection::open(&path).unwrap();
    let columns = conn
        .prepare("SELECT name FROM pragma_table_info('runtime_board_spec_operations') ORDER BY cid")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(columns, ["card_id", "project_id", "pending", "approval"]);
    let board = Board::open(&path).unwrap();
    assert_eq!(
        board.spec_operation_summary(pending.card.id).unwrap(),
        Some(SpecOperationSummary {
            kind: InitialBoard,
            approved: true
        })
    );
    assert_eq!(
        board.spec_operation_summary(update.card.id).unwrap(),
        Some(SpecOperationSummary {
            kind: UpdateFromSpec,
            approved: false
        })
    );
    assert_eq!(board.spec_operation(update.card.id).unwrap(), update);
    // A valid JSON payload whose proposal no longer matches the Rust type
    // still exposes the persisted kind and receipt presence to the listing.
    conn.execute("UPDATE runtime_board_spec_operations SET pending=json_remove(pending,'$.proposal') WHERE card_id=?1", [update.card.id]).unwrap();
    assert!(board.spec_operation(update.card.id).is_err());
    assert_eq!(
        board.spec_operation_summary(update.card.id).unwrap(),
        Some(SpecOperationSummary {
            kind: UpdateFromSpec,
            approved: false
        })
    );
}

#[test]
fn oversized_operation_changes_neither_card_history_nor_accepted_baseline() {
    let mut board = Board::open(":memory:").unwrap();
    let project = board.create_project("Project", &actor()).unwrap();
    let mut requirement = node("req", "Title", NodeKind::Leaf, None);
    // Two-byte UTF-8 characters demonstrate that the limit counts bytes.
    requirement.1.content.description = "é".repeat(MAX_SPEC_OPERATION_BYTES / 4 + 1);
    let spec = snapshot("source", "one", vec![requirement]);
    let before = board.cards().unwrap();
    let error = board
        .prepare_spec_operation(
            project.id,
            InitialBoard,
            &spec,
            &observations(&spec),
            &actor(),
        )
        .unwrap_err();
    assert_eq!(error.downcast_ref(), Some(&SpecOperationError::TooLarge));
    assert_eq!(board.cards().unwrap(), before);
    let small = snapshot(
        "source",
        "two",
        vec![node("req", "Short", NodeKind::Leaf, None)],
    );
    let pending = prepare(&mut board, &project, &small, true);
    let oversized_reviewer = Attribution {
        reason: Some("x".repeat(MAX_SPEC_OPERATION_BYTES)),
        ..actor()
    };
    let before = board.cards().unwrap();
    let error = board
        .approve_spec_operation(pending.card.id, &pending.review(), &oversized_reviewer)
        .unwrap_err();
    assert_eq!(error.downcast_ref(), Some(&SpecOperationError::TooLarge));
    assert_eq!(board.cards().unwrap(), before);
    assert_eq!(board.history(pending.card.id).unwrap().len(), 1);
    assert!(
        !board
            .spec_operation_summary(pending.card.id)
            .unwrap()
            .unwrap()
            .approved
    );
    board
        .approve_spec_operation(pending.card.id, &pending.review(), &actor())
        .unwrap();
}

fn actor() -> Attribution {
    Attribution::new("operator")
}

fn key(id: &str) -> RequirementId {
    RequirementId(id.into())
}

fn node(
    id: &str,
    title: &str,
    kind: NodeKind,
    parent: Option<&str>,
) -> (RequirementId, SpecFields) {
    (
        key(id),
        Fields {
            kind,
            parent: parent.map(key),
            title: title.into(),
            content: CardContent {
                description: format!("Description: {title}"),
                acceptance_checks: vec![format!("Check {id}")],
            },
        },
    )
}

fn snapshot(
    source: &str,
    digest: &str,
    requirements: Vec<(RequirementId, SpecFields)>,
) -> SpecSnapshot {
    SpecSnapshot {
        reference: SpecRef {
            source: source.into(),
            digest: digest.into(),
        },
        requirements,
    }
}

fn observations(spec: &SpecSnapshot) -> Observations {
    Observations {
        spec: spec.reference.clone(),
        repo: RepoRef {
            repository: "synthetic-repository".into(),
            commit: "synthetic-commit-1".into(),
        },
        requirements: BTreeMap::new(),
    }
}

fn prepare(
    board: &mut Board,
    project: &Card,
    spec: &SpecSnapshot,
    initial: bool,
) -> SpecOperationCard {
    board
        .prepare_spec_operation(
            project.id,
            if initial {
                InitialBoard
            } else {
                UpdateFromSpec
            },
            spec,
            &observations(spec),
            &actor(),
        )
        .unwrap()
}

#[test]
fn durable_initial_review_nested_ideas_and_idempotent_exact_tokens() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("board.sqlite");
    let mut board = Board::open(&path).unwrap();
    let project = board.create_project("Project", &actor()).unwrap();
    let legacy = board
        .create_card(project.id, "Leaf", Column::Ready, &actor())
        .unwrap();
    let spec = snapshot(
        "source",
        "digest-1",
        vec![
            node("a-leaf", "Leaf", NodeKind::Leaf, Some("m-area")),
            node("m-area", "Area", NodeKind::Scope, Some("z-root")),
            node("z-root", "Root", NodeKind::Scope, None),
        ],
    );
    let mut observations = observations(&spec);
    observations.requirements.insert(
        key("a-leaf"),
        Assessment {
            coverage: Coverage::Present,
            evidence: vec![Evidence {
                link: EvidenceLink::File {
                    path: "src/example.rs".into(),
                    lines: Some((1, 2)),
                },
                note: "Observed behavior, not completion".into(),
            }],
        },
    );
    let operation = board
        .prepare_spec_operation(project.id, InitialBoard, &spec, &observations, &actor())
        .unwrap();
    let rival = board
        .prepare_spec_operation(project.id, InitialBoard, &spec, &observations, &actor())
        .unwrap();
    assert_eq!(board.cards().unwrap().len(), 4);
    assert_eq!(operation.card.column, Column::Ideas);
    assert_eq!(operation.card.pause, Pause::Paused);
    assert_eq!(
        operation.proposal.rows[0].assessment,
        observations.requirements[&key("a-leaf")]
    );
    assert!(board.claim(operation.card.id, "worker", 1, 10).is_err());
    assert!(
        board
            .edit_card_with_content(
                operation.card.id,
                1,
                &PartialEdit {
                    column: Some(Column::Ready),
                    ..Default::default()
                },
                &ContentPatch::default(),
                &actor()
            )
            .is_err()
    );
    assert!(
        board
            .create_card(operation.card.id, "Not a parent", Column::Ideas, &actor())
            .is_err()
    );
    drop(board);

    let mut board = Board::open(&path).unwrap();
    assert_eq!(board.spec_operation(operation.card.id).unwrap(), operation);
    let token = operation.review();
    assert!(
        board
            .approve_spec_operation(rival.card.id, &token, &actor())
            .is_err()
    );
    for bad in [
        {
            let mut bad = token.clone();
            bad.operation_revision += 1;
            bad
        },
        {
            let mut bad = token.clone();
            bad.spec.digest.push('x');
            bad
        },
        {
            let mut bad = token.clone();
            bad.repo.commit.push('x');
            bad
        },
        {
            let mut bad = token.clone();
            bad.repo.repository.push('x');
            bad
        },
    ] {
        assert!(
            board
                .approve_spec_operation(operation.card.id, &bad, &actor())
                .is_err()
        );
    }
    assert_eq!(board.cards().unwrap().len(), 4);
    let approval = board
        .approve_spec_operation(operation.card.id, &token, &actor())
        .unwrap();
    assert!(approval.updated.is_empty());
    assert_eq!(approval.created.len(), 3);
    let leaf = approval.created[&key("a-leaf")];
    let area = approval.created[&key("m-area")];
    let root = approval.created[&key("z-root")];
    for (id, parent) in [(leaf, area), (area, root), (root, project.id)] {
        let card = board.get_card(id).unwrap();
        assert_eq!(card.parent_id, Some(parent));
        assert_eq!(card.column, Column::Ideas);
        assert_eq!(board.history(id).unwrap().len(), 1);
        assert!(!board.eligibility(id, 1).unwrap().eligible);
    }
    assert_eq!(
        board.card_with_content(leaf).unwrap().1,
        spec.requirements[0].1.content
    );
    assert_eq!(board.get_card(legacy.id).unwrap(), legacy);
    assert!(
        board
            .approve_spec_operation(rival.card.id, &rival.review(), &actor())
            .is_err()
    );
    drop(board);

    let mut board = Board::open(&path).unwrap();
    let applied = board.spec_operation(operation.card.id).unwrap();
    assert_eq!(applied.card.revision, 2);
    assert_eq!(applied.review(), token);
    assert_eq!(applied.approval, Some(approval.clone()));
    assert_eq!(
        board
            .approve_spec_operation(operation.card.id, &token, &Attribution::new("retry"))
            .unwrap(),
        approval
    );
    assert_eq!(board.history(operation.card.id).unwrap().len(), 2);
    assert_eq!(board.cards().unwrap().len(), 7);
}

#[test]
fn update_moves_and_renames_keeps_removed_and_preserves_an_independent_manual_field() {
    let mut board = Board::open(":memory:").unwrap();
    let project = board.create_project("Project", &actor()).unwrap();
    let area = node("area", "Original area", NodeKind::Scope, None);
    let leaf = node("leaf", "Leaf", NodeKind::Leaf, Some("area"));
    let removed = node("removed", "Keep my card", NodeKind::Leaf, None);
    let spec = snapshot("source", "one", vec![area.clone(), leaf.clone(), removed]);
    let initial = prepare(&mut board, &project, &spec, true);
    let approval = board
        .approve_spec_operation(initial.card.id, &initial.review(), &actor())
        .unwrap();
    let leaf_id = approval.created[&key("leaf")];
    let area_id = approval.created[&key("area")];
    let retained = board.get_card(approval.created[&key("removed")]).unwrap();
    let patch = ContentPatch {
        description: panda_board::ContentUpdate::Set("Operator description".into()),
        ..Default::default()
    };
    board
        .edit_card_content(leaf_id, 1, &patch, &actor())
        .unwrap();

    let mut area = area;
    area.1.title = "Renamed area".into();
    let mut leaf = leaf;
    leaf.1.parent = Some(key("new"));
    let spec2 = snapshot(
        "source",
        "two",
        vec![area, leaf, node("new", "New scope", NodeKind::Scope, None)],
    );
    let update = prepare(&mut board, &project, &spec2, false);
    assert!(update.proposal.rows.iter().any(|r| r.id == key("removed")
        && r.action == Action::RetainRemoved
        && r.change == SourceChange::Removed));
    let approval = board
        .approve_spec_operation(update.card.id, &update.review(), &actor())
        .unwrap();
    let new = approval.created[&key("new")];
    assert_eq!(
        approval.updated,
        BTreeMap::from([(key("leaf"), leaf_id), (key("area"), area_id)])
    );
    assert_eq!(board.get_card(area_id).unwrap().title, "Renamed area");
    assert_eq!(board.get_card(retained.id).unwrap(), retained);
    let (card, content) = board.card_with_content(leaf_id).unwrap();
    assert_eq!(card.parent_id, Some(new));
    assert_eq!(card.column, Column::Ideas);
    assert_eq!(card.revision, 3);
    assert_eq!(content.description, "Operator description");
    let unchanged = prepare(&mut board, &project, &spec2, false);
    assert!(
        unchanged
            .proposal
            .rows
            .iter()
            .all(|r| r.action == Action::Keep)
    );
    let empty = board
        .approve_spec_operation(unchanged.card.id, &unchanged.review(), &actor())
        .unwrap();
    assert!(empty.created.is_empty() && empty.updated.is_empty());
    assert_eq!(board.get_card(leaf_id).unwrap(), card);
    assert_eq!(
        board
            .approve_spec_operation(update.card.id, &update.review(), &actor())
            .unwrap(),
        approval
    );
}

#[test]
fn stale_bound_cards_conflicts_and_running_work_never_apply_part_of_a_batch() {
    let mut board = Board::open(":memory:").unwrap();
    let project = board.create_project("Project", &actor()).unwrap();
    let original = snapshot(
        "source",
        "one",
        vec![node("leaf", "Original", NodeKind::Leaf, None)],
    );
    let initial = prepare(&mut board, &project, &original, true);
    let initial = board
        .approve_spec_operation(initial.card.id, &initial.review(), &actor())
        .unwrap();
    let leaf = initial.created[&key("leaf")];
    let revised = snapshot(
        "source",
        "two",
        vec![
            node("leaf", "Changed by spec", NodeKind::Leaf, None),
            node("new", "Must not exist", NodeKind::Leaf, None),
        ],
    );
    let stale = prepare(&mut board, &project, &revised, false);
    let changed = board
        .edit_card_with_content(
            leaf,
            1,
            &PartialEdit {
                title: Some("Operator title".into()),
                ..Default::default()
            },
            &ContentPatch::default(),
            &actor(),
        )
        .unwrap();
    let len = board.cards().unwrap().len();
    assert!(
        board
            .approve_spec_operation(stale.card.id, &stale.review(), &actor())
            .unwrap_err()
            .to_string()
            .contains("stale proposal")
    );
    assert_eq!(board.cards().unwrap().len(), len);
    let conflict = prepare(&mut board, &project, &revised, false);
    let len = board.cards().unwrap().len();
    assert!(
        board
            .approve_spec_operation(conflict.card.id, &conflict.review(), &actor())
            .unwrap_err()
            .to_string()
            .contains("unresolved")
    );
    assert_eq!(board.cards().unwrap().len(), len);
    assert_eq!(board.get_card(leaf).unwrap(), changed);
    assert!(
        board
            .spec_operation(conflict.card.id)
            .unwrap()
            .approval
            .is_none()
    );

    let queued = board
        .edit_card_with_content(
            leaf,
            2,
            &PartialEdit {
                title: Some("Original".into()),
                column: Some(Column::Ready),
                ..Default::default()
            },
            &ContentPatch::default(),
            &actor(),
        )
        .unwrap();
    let safe_at_review = prepare(&mut board, &project, &revised, false);
    board.claim(leaf, "worker", 1, 10).unwrap();
    assert_eq!(board.get_card(leaf).unwrap().revision, queued.revision);
    assert!(
        board
            .approve_spec_operation(safe_at_review.card.id, &safe_at_review.review(), &actor())
            .unwrap_err()
            .to_string()
            .contains("running or completed")
    );
    assert_eq!(board.get_card(leaf).unwrap().column, Column::InProgress);
    assert!(
        board
            .cards()
            .unwrap()
            .iter()
            .all(|c| c.title != "Must not exist")
    );
}

#[test]
fn spec_scope_and_evidence_are_not_inferred_by_title_or_other_project_ids() {
    let mut board = Board::open(":memory:").unwrap();
    let a = board.create_project("A", &actor()).unwrap();
    let b = board.create_project("B", &actor()).unwrap();
    let spec_a = snapshot(
        "source-A",
        "one",
        vec![node("same", "Same title", NodeKind::Leaf, None)],
    );
    let spec_b = snapshot("source-B", "one", spec_a.requirements.clone());
    let prepare_all = [
        prepare(&mut board, &a, &spec_a, true),
        prepare(&mut board, &b, &spec_a, true),
        prepare(&mut board, &a, &spec_b, true),
    ];
    let ids: Vec<_> = prepare_all
        .iter()
        .map(|op| {
            board
                .approve_spec_operation(op.card.id, &op.review(), &actor())
                .unwrap()
                .created[&key("same")]
        })
        .collect();
    assert_ne!(ids[0], ids[1]);
    assert_ne!(ids[0], ids[2]);
    let spec = snapshot("new-source", "one", spec_b.requirements.clone());
    let mut observations = observations(&spec);
    let evidence = |card_id| Assessment {
        coverage: Coverage::Unknown,
        evidence: vec![Evidence {
            link: EvidenceLink::Work {
                card_id,
                revision: 1,
            },
            note: "Related work only".into(),
        }],
    };
    observations
        .requirements
        .insert(key("same"), evidence(ids[1]));
    assert!(
        board
            .prepare_spec_operation(a.id, InitialBoard, &spec, &observations, &actor())
            .is_err()
    );
    observations
        .requirements
        .insert(key("same"), evidence(ids[0]));
    let deferred = board
        .prepare_spec_operation(a.id, InitialBoard, &spec, &observations, &actor())
        .unwrap();
    assert!(matches!(
        deferred.proposal.rows[0].action,
        Action::Review(_)
    ));
    assert!(
        board
            .approve_spec_operation(deferred.card.id, &deferred.review(), &actor())
            .is_err()
    );
    let spec_update = prepare(&mut board, &a, &spec_a, false);
    board
        .edit_card_with_content(
            ids[0],
            1,
            &PartialEdit {
                parent_id: Some(Some(b.id)),
                ..Default::default()
            },
            &ContentPatch::default(),
            &actor(),
        )
        .unwrap();
    assert!(
        board
            .approve_spec_operation(spec_update.card.id, &spec_update.review(), &actor())
            .is_err()
    );
    let moved = prepare(&mut board, &a, &spec_a, false);
    assert!(matches!(moved.proposal.rows[0].action, Action::Review(_)));
    assert!(
        board
            .approve_spec_operation(moved.card.id, &moved.review(), &actor())
            .is_err()
    );
}

#[test]
fn incompatible_resulting_graph_rolls_back_new_rows_and_history() {
    let mut board = Board::open(":memory:").unwrap();
    let project = board.create_project("Project", &actor()).unwrap();
    let original = snapshot(
        "source",
        "one",
        vec![node("scope", "Scope", NodeKind::Scope, None)],
    );
    let initial = prepare(&mut board, &project, &original, true);
    let approval = board
        .approve_spec_operation(initial.card.id, &initial.review(), &actor())
        .unwrap();
    let scope = approval.created[&key("scope")];
    board
        .create_card(scope, "Manual child", Column::Ideas, &actor())
        .unwrap();
    let unsafe_spec = snapshot(
        "source",
        "two",
        vec![
            node("scope", "Scope as leaf", NodeKind::Leaf, None),
            node("new", "Must rollback", NodeKind::Leaf, None),
        ],
    );
    let pending = prepare(&mut board, &project, &unsafe_spec, false);
    let before = board.cards().unwrap();
    assert!(
        board
            .approve_spec_operation(pending.card.id, &pending.review(), &actor())
            .unwrap_err()
            .to_string()
            .contains("still has children")
    );
    assert_eq!(board.history(scope).unwrap().len(), 1);
    assert_eq!(board.cards().unwrap(), before);
    assert!(
        board
            .spec_operation(pending.card.id)
            .unwrap()
            .approval
            .is_none()
    );
    // A new safe review still uses the previous approved baseline.
    let retry = prepare(&mut board, &project, &original, false);
    assert_eq!(retry.proposal.rows[0].action, Action::Keep);
    board
        .approve_spec_operation(retry.card.id, &retry.review(), &actor())
        .unwrap();
}

#[test]
fn project_edits_fence_pending_reviews_even_without_an_accepted_baseline() {
    let mut board = Board::open(":memory:").unwrap();
    let project = board.create_project("Project", &actor()).unwrap();
    let spec = snapshot(
        "source",
        "one",
        vec![node("item", "Item", NodeKind::Leaf, None)],
    );
    let old = prepare(&mut board, &project, &spec, true);
    let project = board
        .edit_card_with_content(
            project.id,
            project.revision,
            &PartialEdit {
                title: Some("Changed project".into()),
                ..Default::default()
            },
            &ContentPatch::default(),
            &actor(),
        )
        .unwrap();
    assert!(
        board
            .approve_spec_operation(old.card.id, &old.review(), &actor())
            .unwrap_err()
            .to_string()
            .contains("stale project revision")
    );
    let new = prepare(&mut board, &project, &spec, true);
    board
        .approve_spec_operation(new.card.id, &new.review(), &actor())
        .unwrap();
}
