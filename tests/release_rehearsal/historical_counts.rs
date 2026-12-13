//! Capture raw production wire reads for the offline self-build verifier.
use super::{Attribution, Board, Column, Reply, Request, Server, TempDir, Value, assert_total};
use serde_json::json;

fn card_reply(reply: Reply) -> Value {
    match reply {
        Reply::Card(value) => value,
        other => panic!("expected card reply, got {other:?}"),
    }
}

#[test]
fn capture_isolated_count_fixture() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let mut db = Board::open(dir.path().join("board.sqlite"))?;
    let actor = Attribution::new("Historical count fixture");
    let ideas = db.create_project("Historical Ideas parent", &actor)?;
    let done = db.create_project("Historical Done parent", &actor)?;
    let idea = db.create_card(ideas.id, "Only direct Idea", Column::Ideas, &actor)?;
    let completed = db.create_card(done.id, "Only direct Done", Column::Backlog, &actor)?;
    let claim = db.claim(completed.id, "fixture", 1, 60)?;
    db.complete(&claim, 2)?;
    drop(db);

    // No intervening writes: both parents and subjects are in a single fixture
    // snapshot, never in the supervised board used for rollback and promotion.
    let mut server = Server::start(dir.path());
    let board = server.board();
    let show = card_reply(server.request(Request::Show));
    let history = card_reply(server.request(Request::History { id: done.id }));
    assert_total(&board, 4);
    assert_eq!(board["truncated"], 0);
    assert_eq!(show["id"], ideas.id);
    assert_eq!(history["card"]["id"], done.id);
    let evidence = json!({
        "board": board,
        "parents": [
            {"id": ideas.id, "subject": idea.id, "single_card": show},
            {"id": done.id, "subject": completed.id, "single_card": history["card"]},
        ],
    });
    if let Some(path) = std::env::var_os("PANDA_REHEARSAL_COUNT_READS") {
        // Do not accidentally accept a prior run's snapshot.
        let out = std::fs::File::create_new(path)?;
        serde_json::to_writer(out, &evidence)?;
    }
    Ok(())
}
