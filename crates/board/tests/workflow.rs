use panda_board::{Attribution, Board, Card, Column, Dependency, Edit, Input, Pause};
use tempfile::tempdir;

fn edit(card: &Card) -> Edit {
    Edit {
        title: card.title.clone(),
        column: card.column,
        pause: card.pause,
        parent_id: card.parent_id,
    }
}

#[test]
fn rejected_review_then_approval_locks_exact_inputs_and_consumers() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let mut b = Board::open(dir.path().join("board.sqlite"))?;
    let a = Attribution::new("Sera");
    let project = b.create_project("Pandaemon", &a)?;
    let spec = b.create_card(project.id, "Specification", Column::Backlog, &a)?;
    let negative = b.create_card(project.id, "Review v1", Column::Backlog, &a)?;
    let approved = b.create_card(project.id, "Review v2", Column::Backlog, &a)?;
    let implement = b.create_card(project.id, "Implement", Column::Backlog, &a)?;
    let negative = b.add_dependency(
        negative.id,
        negative.revision,
        Dependency::Delivery {
            card_id: spec.id,
            name: "spec".into(),
        },
        &a,
    )?;
    let approved = b.add_dependency(
        approved.id,
        approved.revision,
        Dependency::Delivery {
            card_id: spec.id,
            name: "spec".into(),
        },
        &a,
    )?;
    b.add_dependency(
        implement.id,
        implement.revision,
        Dependency::Delivery {
            card_id: approved.id,
            name: "approved".into(),
        },
        &a,
    )?;
    let c = b.claim(spec.id, "writer", 10, 20)?;
    let v1 = b.publish(&c, "spec", "text", "v1", "criteria", 11)?;
    b.complete(&c, 12)?;
    let c = b.claim(negative.id, "reviewer", 13, 20)?;
    assert_eq!(
        c.inputs,
        vec![Input {
            product_id: v1.id,
            revision: v1.revision
        }]
    );
    b.publish(&c, "review", "review", "rejected", "criteria", 14)?;
    b.complete(&c, 15)?; // adverse verdict is still completion
    assert!(!b.eligibility(implement.id, 16)?.eligible);
    let mut revised = edit(&b.get_card(spec.id)?);
    revised.column = Column::Backlog;
    revised.title = "Specification v2".into();
    let updated = b.edit_card(spec.id, spec.revision, &revised, &a)?;
    let c = b.claim(updated.id, "writer", 17, 20)?;
    let v2 = b.publish(&c, "spec", "text", "v2", "criteria", 18)?;
    b.complete(&c, 19)?;
    let c = b.claim(approved.id, "reviewer", 20, 20)?;
    assert_eq!(
        c.inputs,
        vec![Input {
            product_id: v2.id,
            revision: v2.revision
        }]
    );
    let approval = b.publish(&c, "approved", "decision", "approved v2", "criteria", 21)?;
    assert_eq!(
        approval.id,
        b.publish(&c, "approved", "decision", "approved v2", "criteria", 21)?
            .id
    );
    assert!(
        b.publish(&c, "approved", "decision", "changed", "criteria", 21)
            .is_err()
    );
    b.complete(&c, 22)?;
    let c = b.claim(implement.id, "implementer", 23, 20)?;
    assert_eq!(
        c.inputs,
        vec![Input {
            product_id: approval.id,
            revision: approval.revision
        }]
    );
    let implementation = b.publish(&c, "code", "commit", "abc", "criteria", 24)?;
    assert_eq!(implementation.inputs, c.inputs);
    assert_eq!(
        b.consumers(
            &Input {
                product_id: v2.id,
                revision: v2.revision
            },
            true
        )?,
        vec![
            Input {
                product_id: approval.id,
                revision: approval.revision
            },
            Input {
                product_id: implementation.id,
                revision: implementation.revision
            }
        ]
    );
    drop(b);
    let b = Board::open(dir.path().join("board.sqlite"))?;
    assert_eq!(
        b.get_product(approval.id)?.inputs,
        vec![Input {
            product_id: v2.id,
            revision: v2.revision
        }]
    );
    assert_eq!(b.get_product(v1.id)?.payload, "v1");
    Ok(())
}

#[test]
fn recovery_expiry_revision_fencing_and_backup() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let path = dir.path().join("board.sqlite");
    let a = Attribution::new("Sera");
    let mut b = Board::open(&path)?;
    let p = b.create_project("Pandaemon", &a)?;
    let card = b.create_card(p.id, "Interrupted", Column::Backlog, &a)?;
    let old = b.claim(card.id, "old", 100, 10)?;
    assert!(b.claim(card.id, "new", 109, 10).is_err());
    drop(b);
    let mut b = Board::open(&path)?;
    let new = b.claim(card.id, "new", 110, 20)?;
    assert_eq!(new.generation, old.generation + 1);
    assert!(b.publish(&old, "x", "text", "stale", "", 111).is_err());
    assert!(b.complete(&old, 111).is_err());
    let new = b.heartbeat(&new, 112, 20, false)?;
    assert_eq!(b.attempts(card.id)?[1].progress_at, 110);
    let new = b.heartbeat(&new, 113, 20, true)?;
    assert_eq!(b.attempts(card.id)?[1].progress_at, 113);
    let mut e = edit(&b.get_card(card.id)?);
    e.title = "Changed while working".into();
    let update = b.edit_card(
        card.id,
        card.revision,
        &e,
        &Attribution {
            actor: "Sera".into(),
            reason: Some("clarify".into()),
            origin: Some("chat".into()),
        },
    )?;
    assert!(b.publish(&new, "x", "text", "outdated", "", 114).is_err());
    assert!(b.edit_card(card.id, card.revision, &e, &a).is_err());
    b.backup(dir.path().join("backup.sqlite"))?;
    let copy = Board::open(dir.path().join("backup.sqlite"))?;
    assert_eq!(copy.get_card(card.id)?.title, "Changed while working");
    assert_eq!(
        copy.history(card.id)?
            .last()
            .unwrap()
            .attribution
            .reason
            .as_deref(),
        Some("clarify")
    );
    let recovered = b.claim(card.id, "replacement", 133, 10)?;
    assert_eq!(recovered.card_revision, update.revision);
    b.publish(&recovered, "x", "text", "correct", "", 134)?;
    b.complete(&recovered, 135)?;
    Ok(())
}

#[test]
fn pause_ideas_subtree_cycles_and_forwarding() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let mut b = Board::open(dir.path().join("board.sqlite"))?;
    let a = Attribution::new("planner");
    let p = b.create_project("P", &a)?;
    let group = b.create_card(p.id, "group", Column::Backlog, &a)?;
    let child = b.create_card(group.id, "child", Column::Backlog, &a)?;
    let idea = b.create_card(group.id, "idea", Column::Ideas, &a)?;
    let waiter = b.create_card(p.id, "waiter", Column::Backlog, &a)?;
    let waiter = b.add_dependency(
        waiter.id,
        waiter.revision,
        Dependency::Subtree(group.id),
        &a,
    )?;
    assert!(!b.eligibility(waiter.id, 1)?.eligible);
    assert!(!b.eligibility(idea.id, 1)?.eligible);
    let mut e = edit(&group);
    e.pause = Pause::Paused;
    let paused = b.edit_card(group.id, group.revision, &e, &a)?;
    assert!(!b.eligibility(child.id, 1)?.eligible);
    e.pause = Pause::High;
    let group = b.edit_card(group.id, paused.revision, &e, &a)?;
    let c = b.claim(child.id, "worker", 1, 10)?;
    let product = b.publish(&c, "out", "text", "result", "", 2)?;
    b.complete(&c, 3)?;
    assert!(b.eligibility(waiter.id, 3)?.eligible); // idea does not keep subtree open
    assert!(
        b.add_dependency(child.id, child.revision, Dependency::Subtree(group.id), &a)
            .is_err()
    );
    assert!(
        b.add_dependency(
            group.id,
            group.revision,
            Dependency::Completion(group.id),
            &a
        )
        .is_err()
    );
    let group = b.add_dependency(
        group.id,
        group.revision,
        Dependency::Delivery {
            card_id: child.id,
            name: "out".into(),
        },
        &a,
    )?;
    let c = b.claim(group.id, "worker", 4, 10)?;
    b.forward_output(&c, "group-out", product.id, 5)?;
    assert_eq!(b.output(group.id, "group-out")?.unwrap().id, product.id);
    let mut e = edit(&b.get_card(group.id)?);
    e.parent_id = Some(child.id);
    assert!(b.edit_card(group.id, group.revision, &e, &a).is_err());
    assert_eq!(b.get_card(group.id)?.parent_id, Some(p.id));
    assert_eq!(waiter.id, b.get_card(waiter.id)?.id);
    Ok(())
}

#[test]
fn competing_connections_grant_only_one_claim_and_history_records_dependencies()
-> anyhow::Result<()> {
    use std::sync::{Arc, Barrier};
    let dir = tempdir()?;
    let path = dir.path().join("board.sqlite");
    let mut board = Board::open(&path)?;
    let actor = Attribution::new("planner");
    let root = board.create_project("project", &actor)?;
    let prerequisite = board.create_card(root.id, "prerequisite", Column::Ideas, &actor)?;
    let task = board.create_card(root.id, "task", Column::Backlog, &actor)?;
    let task = board.add_dependency(
        task.id,
        task.revision,
        Dependency::Completion(prerequisite.id),
        &actor,
    )?;
    assert!(board.history(task.id)?[0].dependencies.is_empty());
    assert_eq!(
        board.history(task.id)?[1].dependencies,
        vec![Dependency::Completion(prerequisite.id)]
    );
    assert!(board.claim(task.id, "worker", 1, 10).is_err());
    let mut e = edit(&prerequisite);
    e.column = Column::Backlog;
    board.edit_card(prerequisite.id, prerequisite.revision, &e, &actor)?;
    let claim = board.claim(prerequisite.id, "worker", 1, 10)?;
    board.complete(&claim, 2)?;
    let barrier = Arc::new(Barrier::new(2));
    let handles: Vec<_> = (0..2)
        .map(|i| {
            let path = path.clone();
            let barrier = barrier.clone();
            let id = task.id;
            std::thread::spawn(move || {
                let mut b = Board::open(path).unwrap();
                barrier.wait();
                b.claim(id, &format!("worker-{i}"), 3, 10).is_ok()
            })
        })
        .collect();
    assert_eq!(
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .filter(|won| *won)
            .count(),
        1
    );
    Ok(())
}
