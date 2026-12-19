use panda_board::{
    Attribution, Board, Card, Column, ContentPatch, Dependency, PartialEdit, Pause,
    card_action::{OP, Rejection, TURN_TTL_SECONDS},
};
use serde_json::{Value, json};

const NOW: i64 = 1000;

fn actor() -> Attribution {
    Attribution::new("Reviewer")
}
fn board(path: impl AsRef<std::path::Path>, paused: bool) -> anyhow::Result<(Board, Card, Card)> {
    let mut board = Board::open(path)?;
    let primary = board.create_project("Development", &actor())?;
    assert_eq!(primary.id, 1);
    let root = if paused {
        board.create_paused_project("Research", &actor())?
    } else {
        board.create_project("Research", &actor())?
    };
    let target = board.create_card(root.id, "Summarize outcomes", Column::Ideas, &actor())?;
    Ok((board, root, target))
}
fn run(board: &mut Board, mut request: Value, now: i64) -> anyhow::Result<Value> {
    request["op"] = json!(OP);
    Ok(serde_json::to_value(
        board.card_action(serde_json::from_value(request)?, now)?,
    )?)
}
fn reject(board: &mut Board, request: Value, now: i64, code: &str) {
    let err = run(board, request, now).unwrap_err();
    assert_eq!(err.downcast_ref::<Rejection>().unwrap().0, code);
}
fn read(id: i64) -> Value {
    json!({"action":"read", "id":id})
}
fn begin(target: &Card, allow_paused: bool) -> Value {
    json!({"action":"begin","id":target.id,"revision":target.revision,"actor":"Reviewer","allow_paused":allow_paused})
}
fn finish(started: &Value) -> Value {
    json!({"action":"finish","id":started["card"]["id"],"revision":started["card"]["revision"],
        "actor":"Reviewer","attempt_id":started["attempt"]["id"],"summary":"One result for review",
        "children":[{"title":"Review findings","description":"Follow up","acceptance_checks":["Findings reviewed"]}],"blocked":false})
}
fn movement(target: &Card, column: &str) -> Value {
    json!({"action":"move","id":target.id,"revision":target.revision,"actor":"Reviewer","column":column})
}

#[test]
fn durable_atomic_finish_only_on_exact_reserved_card() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("board.sqlite");
    let (mut board, root, target) = board(&path, true)?;
    assert_eq!(
        run(&mut board, read(target.id), NOW)?["attempt"],
        Value::Null
    );
    reject(&mut board, begin(&target, false), NOW, "paused");
    reject(&mut board, movement(&target, "ready"), NOW, "paused");
    let started = run(&mut board, begin(&target, true), NOW)?;
    assert_eq!(started["card"]["column"], "in_progress");
    assert_eq!(started["attempt"]["base_revision"], target.revision);
    assert_eq!(started["attempt"]["reserved_revision"], target.revision + 1);
    assert_eq!(started["attempt"]["expires_at"], NOW + TURN_TTL_SECONDS);
    assert_eq!(board.get_card(root.id)?, root);

    drop(board);
    let mut board = Board::open(&path)?;
    assert_eq!(run(&mut board, read(target.id), NOW + 1)?, started);
    reject(&mut board, begin(&target, true), NOW + 1, "stale_revision");
    let current = board.get_card(target.id)?;
    reject(&mut board, begin(&current, true), NOW + 1, "active_attempt");
    reject(
        &mut board,
        movement(&current, "ideas"),
        NOW + 1,
        "active_attempt",
    );
    let sibling = board.create_card(root.id, "Different card", Column::Ideas, &actor())?;
    let mut wrong = finish(&started);
    wrong["id"] = json!(sibling.id);
    wrong["revision"] = json!(sibling.revision);
    reject(&mut board, wrong, NOW + 1, "invalid_attempt");
    let expected = finish(&started);
    let mut wrong = expected.clone();
    wrong["actor"] = json!("Other");
    reject(&mut board, wrong, NOW + 1, "invalid_attempt");
    let mut invalid = expected.clone();
    invalid["children"]
        .as_array_mut()
        .unwrap()
        .push(json!({"title":"Bad draft","description":"","acceptance_checks":[]}));
    reject(&mut board, invalid, NOW + 1, "invalid_input");
    assert_eq!(board.cards()?.len(), 4);
    assert_eq!(run(&mut board, read(target.id), NOW + 1)?, started);

    let result = run(&mut board, expected.clone(), NOW + 2)?;
    assert_eq!(result["card"]["column"], "ideas");
    assert_eq!(result["attempt"]["status"], "finished");
    assert_eq!(result["attempt"]["summary"], expected["summary"]);
    let child_id = result["attempt"]["children"][0].as_i64().unwrap();
    let child = run(&mut board, read(child_id), NOW + 2)?;
    assert_eq!(child["card"]["parent_id"], target.id);
    assert_eq!(child["card"]["column"], "ideas");
    assert_eq!(child["card"]["description"], "Follow up");
    assert_eq!(
        child["card"]["acceptance_checks"],
        json!(["Findings reviewed"])
    );
    assert_eq!(child["attempt"], Value::Null);
    drop(board);
    let mut board = Board::open(path)?;
    reject(&mut board, expected, NOW + 10, "stale_revision");
    assert_eq!(run(&mut board, read(target.id), NOW + 10)?, result);
    assert_eq!(board.get_card(root.id)?, root);
    assert_eq!(board.cards()?.len(), 5);
    Ok(())
}

#[test]
fn storage_error_rolls_back_children_result_and_completion_revision() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("board.sqlite");
    let (mut board, _, target) = board(&path, false)?;
    let started = run(&mut board, begin(&target, false), NOW)?;
    let db = rusqlite::Connection::open(&path)?;
    db.execute_batch("CREATE TRIGGER fail_second_idea BEFORE INSERT ON cards WHEN NEW.title='Simulated failure' BEGIN SELECT RAISE(ABORT,'synthetic disk failure'); END;")?;
    let mut result = finish(&started);
    result["children"].as_array_mut().unwrap().push(
        json!({"title":"Simulated failure","description":"","acceptance_checks":["Checked"]}),
    );
    assert!(
        run(&mut board, result, NOW + 1)
            .unwrap_err()
            .to_string()
            .contains("synthetic disk failure")
    );
    assert_eq!(board.cards()?.len(), 3);
    assert_eq!(run(&mut board, read(target.id), NOW + 1)?, started);
    db.execute_batch("DROP TRIGGER fail_second_idea;")?;
    let mut result = finish(&started);
    result["blocked"] = json!(true);
    result["children"] = json!([]);
    let blocked = run(&mut board, result, NOW + 2)?;
    assert_eq!(blocked["card"]["column"], "blocked");
    assert_eq!(blocked["attempt"]["status"], "finished");
    assert_eq!(blocked["attempt"]["blocked"], true);
    assert_eq!(board.cards()?.len(), 3);
    Ok(())
}

#[test]
fn abandoned_turn_expires_across_restart_and_requires_fresh_explicit_begin() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("board.sqlite");
    let (mut board, _, target) = board(&path, false)?;
    let started = run(&mut board, begin(&target, false), NOW)?;
    let stale_finish = finish(&started);
    drop(board); // Durable Begin survives the caller/server going away before Finish.
    let mut board = Board::open(path)?;
    board.recover_card_actions(NOW + TURN_TTL_SECONDS - 1)?;
    assert_eq!(
        run(&mut board, read(target.id), NOW + TURN_TTL_SECONDS - 1)?,
        started
    );
    reject(
        &mut board,
        stale_finish,
        NOW + TURN_TTL_SECONDS,
        "stale_revision",
    );
    let recovered = run(&mut board, read(target.id), NOW + TURN_TTL_SECONDS)?;
    assert_eq!(recovered["attempt"]["status"], "expired");
    assert_eq!(recovered["card"]["column"], "blocked");
    assert_eq!(recovered["card"]["revision"], target.revision + 2);
    assert_eq!(board.cards()?.len(), 3);
    let latest = board.get_card(target.id)?;
    let retry = run(&mut board, begin(&latest, false), NOW + TURN_TTL_SECONDS)?;
    assert_ne!(retry["attempt"]["id"], started["attempt"]["id"]);
    let interrupted = run(
        &mut board,
        json!({"action":"interrupt","id":target.id,"revision":retry["card"]["revision"],
        "actor":"Reviewer","attempt_id":retry["attempt"]["id"]}),
        NOW + TURN_TTL_SECONDS + 1,
    )?;
    assert_eq!(interrupted["attempt"]["status"], "interrupted");
    assert_eq!(interrupted["card"]["column"], "blocked");
    assert_eq!(interrupted["attempt"]["summary"], Value::Null);
    assert_eq!(board.cards()?.len(), 3);
    Ok(())
}

#[test]
fn respects_worker_leases_nested_pauses_dependencies_and_protected_classes() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("board.sqlite");
    let (mut board, root, target) = board(&path, false)?;
    let primary_child = board.create_card(1, "Built-in job", Column::Ideas, &actor())?;
    let registered = board.create_card(root.id, "Registered job", Column::Ideas, &actor())?;
    let db = rusqlite::Connection::open(&path)?;
    db.execute("CREATE TABLE runtime_meta(card_id INTEGER PRIMARY KEY, job_key TEXT UNIQUE NOT NULL, job TEXT NOT NULL)", [])?;
    db.execute(
        "INSERT INTO runtime_meta VALUES(?1,'job','{}')",
        [registered.id],
    )?;
    let operation = board.create_card(root.id, "Spec operation", Column::Blocked, &actor())?;
    db.execute(
        "INSERT INTO runtime_board_spec_operations(card_id,project_id,pending) VALUES(?1,?2,'{}')",
        [operation.id, root.id],
    )?;
    for card in [&root, &primary_child, &registered, &operation] {
        reject(&mut board, read(card.id), NOW, "protected_card");
        reject(&mut board, begin(card, true), NOW, "protected_card");
    }
    reject(&mut board, read(999), NOW, "not_found");
    for column in ["done", "in_progress"] {
        reject(&mut board, movement(&target, column), NOW, "invalid_column");
    }
    let leased = board.create_card(root.id, "Leased", Column::Ready, &actor())?;
    let claim = board.claim(leased.id, "existing-worker", NOW, 100)?;
    let current = board.get_card(leased.id)?;
    reject(
        &mut board,
        movement(&current, "blocked"),
        NOW,
        "active_lease",
    );
    reject(&mut board, begin(&current, true), NOW, "active_lease");
    assert_eq!(
        board.heartbeat(&claim, NOW + 1, 100, false)?.worker,
        claim.worker
    );

    let group = board.create_card(root.id, "Group", Column::Ideas, &actor())?;
    let nested = board.create_card(group.id, "Nested", Column::Blocked, &actor())?;
    board.edit_card_with_content(
        group.id,
        group.revision,
        &PartialEdit {
            pause: Some(Pause::Paused),
            ..Default::default()
        },
        &ContentPatch::default(),
        &actor(),
    )?;
    reject(&mut board, begin(&nested, true), NOW, "paused");
    let dependent = board.add_dependency(
        target.id,
        target.revision,
        Dependency::Completion(leased.id),
        &actor(),
    )?;
    reject(
        &mut board,
        movement(&dependent, "ready"),
        NOW,
        "dependencies",
    );
    reject(&mut board, begin(&dependent, true), NOW, "dependencies");
    assert_eq!(
        run(&mut board, movement(&dependent, "backlog"), NOW)?["card"]["column"],
        "backlog"
    );
    Ok(())
}

#[test]
fn finish_rechecks_scope_pause_and_revision_and_cannot_be_claimed_by_worker() -> anyhow::Result<()>
{
    let (mut board, root, target) = board(":memory:", false)?;
    let started = run(&mut board, begin(&target, true), NOW)?;
    assert!(
        board
            .claim(target.id, "worker", NOW, 100)
            .unwrap_err()
            .to_string()
            .contains("explicit card turn reserved")
    );
    board.edit_card_with_content(
        root.id,
        root.revision,
        &PartialEdit {
            pause: Some(Pause::Paused),
            ..Default::default()
        },
        &ContentPatch::default(),
        &actor(),
    )?;
    // The extra confirmation is not transferable to a pause that did not exist at Begin.
    reject(&mut board, finish(&started), NOW, "paused");
    board.edit_card_with_content(
        target.id,
        target.revision + 1,
        &PartialEdit {
            title: Some("New requirements".into()),
            ..Default::default()
        },
        &ContentPatch::default(),
        &actor(),
    )?;
    reject(&mut board, finish(&started), NOW, "stale_revision");
    let recovered = run(&mut board, read(target.id), NOW)?;
    assert_eq!(recovered["card"]["title"], "New requirements");
    assert_eq!(recovered["card"]["column"], "blocked");
    assert_eq!(recovered["attempt"]["status"], "interrupted");
    assert_eq!(board.cards()?.len(), 3);
    Ok(())
}
