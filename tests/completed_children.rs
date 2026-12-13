//! The wire response uses one complete card snapshot, even under concurrent edits.
#![cfg(unix)]
use panda_board::{Attribution, Board, Card, Column, Edit, SeedCard, SeedParent};
use pandaemon::protocol::{Reply, Request};
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{Arc, Barrier},
    thread,
    time::Duration,
};
use tempfile::TempDir;

#[path = "release_rehearsal/historical_counts.rs"]
mod historical_counts;

struct Server {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}
impl Server {
    fn start(path: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_panda-server"))
            .current_dir(path)
            .args(["--generation", "1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            input,
            output,
        }
    }
    fn request(&mut self, request: Request) -> Reply {
        serde_json::to_writer(&mut self.input, &request).unwrap();
        self.input.write_all(b"\n").unwrap();
        self.input.flush().unwrap();
        let mut line = String::new();
        assert!(
            self.output.read_line(&mut line).unwrap() > 0,
            "server closed unexpectedly"
        );
        serde_json::from_str(&line).unwrap()
    }
    fn board(&mut self) -> Value {
        match self.request(Request::Board) {
            Reply::Card(value) => value,
            other => panic!("{other:?}"),
        }
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn root(value: &Value) -> &Value {
    &value["cards"][0]
}
fn assert_total(value: &Value, expected: usize) {
    let total = value["total_cards"]
        .as_u64()
        .expect("total_cards must be a nonnegative integer") as usize;
    let cards = value["cards"].as_array().unwrap();
    let truncated = value["truncated"].as_u64().unwrap() as usize;
    assert_eq!(total, expected);
    assert_eq!(total, cards.len() + truncated);
}

// Representative old Board consumer: serde ignores the new field by default.
#[derive(serde::Deserialize)]
struct OldBoard {
    cards: Vec<Card>,
    truncated: usize,
}

#[test]
fn counts_include_children_omitted_by_truncation_and_survive_restart() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let mut board = Board::open(dir.path().join("board.sqlite"))?;
    let actor = Attribution::new("test");
    let project = board.create_project("Root", &actor)?;
    let children: Vec<_> = (0..180)
        .map(|i| SeedCard {
            parent: SeedParent::Existing(project.id),
            title: format!("{i} {}", "x".repeat(3500)),
            column: Column::Backlog,
            pause: panda_board::Pause::Inherit,
        })
        .collect();
    board.seed_graph(&children, &[], &actor)?;
    let expected = board.cards()?;
    drop(board);
    let mut server = Server::start(dir.path());
    let response = server.board();
    assert!(response["truncated"].as_u64().unwrap() > 0);
    assert_total(&response, expected.len());
    let returned = response["cards"].as_array().unwrap();
    let mut bytes = 0;
    let prefix = expected
        .iter()
        .take_while(|card| {
            // Card-level fields plus fixed derived values for this fixture. For the
            // actual budget use the wire values, then check the next one cannot fit.
            returned.iter().any(|item| item["id"] == card.id)
        })
        .count();
    assert_eq!(prefix, returned.len());
    for (item, card) in returned.iter().zip(&expected) {
        let parsed: Card = serde_json::from_value(item.clone())?;
        assert_eq!(&parsed, card);
        bytes += serde_json::to_vec(item)?.len() + 1;
    }
    assert!(bytes <= 384_000);
    assert_eq!(
        response["truncated"].as_u64().unwrap() as usize,
        expected.len() - prefix
    );
    assert_eq!(root(&response)["completed_children"], 0);
    assert_eq!(root(&response)["total_children"], children.len());
    // An existing client that only understands the old shape still parses it.
    let old_client: Card = serde_json::from_value(root(&response).clone())?;
    assert_eq!(old_client.id, project.id);
    drop(server);
    let mut server = Server::start(dir.path());
    let after = server.board();
    assert_eq!(root(&after)["total_children"], children.len());
    assert_total(&after, expected.len());
    assert_eq!(after["cards"], response["cards"]);
    Ok(())
}

#[test]
fn fresh_and_full_wire_snapshots_include_all_columns_and_roots() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let mut server = Server::start(dir.path());
    let fresh = server.board();
    assert_total(&fresh, 1);
    assert_eq!(fresh["truncated"], 0);
    assert_eq!(root(&fresh)["id"], 1);
    assert_eq!(root(&fresh)["title"], "Pandaemon");
    drop(server);

    let mut board = Board::open(dir.path().join("board.sqlite"))?;
    let actor = Attribution::new("test");
    let idea = board.create_card(1, "Idea", Column::Ideas, &actor)?;
    let done = board.create_card(1, "Done", Column::Backlog, &actor)?;
    let claim = board.claim(done.id, "test", 1, 60)?;
    board.complete(&claim, 2)?;
    board.create_card(1, "Backlog", Column::Backlog, &actor)?;
    board.create_project("Other root", &actor)?;
    let expected = board.cards()?;
    drop(board);
    let mut server = Server::start(dir.path());
    let response = server.board();
    assert_total(&response, 5);
    assert_eq!(response["truncated"], 0);
    assert_eq!(root(&response)["total_children"], 2);
    assert_eq!(root(&response)["completed_children"], 1);
    assert_eq!(root(&response)["paused"], false);
    assert!(root(&response)["reasons"].is_array());
    let old: OldBoard = serde_json::from_value(response.clone())?;
    assert_eq!(old.truncated, 0);
    assert_eq!(old.cards, expected);
    assert!(
        old.cards
            .iter()
            .any(|c| c.id == idea.id && c.column == Column::Ideas)
    );
    assert!(
        old.cards
            .iter()
            .any(|c| c.id == done.id && c.column == Column::Done)
    );
    Ok(())
}

#[test]
fn returned_parent_links_and_counts_are_coherent_during_reparenting() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let path = dir.path().join("board.sqlite");
    let mut board = Board::open(&path)?;
    let actor = Attribution::new("test");
    let root = board.create_project("Root", &actor)?;
    let a = board.create_card(root.id, "A", Column::Backlog, &actor)?;
    let b = board.create_card(root.id, "B", Column::Backlog, &actor)?;
    let child = board.create_card(a.id, "Moving", Column::Backlog, &actor)?;
    let claim = board.claim(child.id, "test", 1, 60)?;
    board.complete(&claim, 2)?;
    drop(board);
    let mut server = Server::start(dir.path());
    let barrier = Arc::new(Barrier::new(2));
    let writer_barrier = barrier.clone();
    let writer = thread::spawn(move || -> anyhow::Result<()> {
        let mut board = Board::open(path)?;
        let actor = Attribution::new("concurrent-test");
        writer_barrier.wait();
        for i in 0..150 {
            let card = board.get_card(child.id)?;
            board.edit_card(
                card.id,
                card.revision,
                &Edit {
                    title: card.title,
                    column: card.column,
                    pause: card.pause,
                    parent_id: Some(if i % 2 == 0 { b.id } else { a.id }),
                },
                &actor,
            )?;
            thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    });
    barrier.wait();
    for _ in 0..100 {
        let response = server.board();
        assert_eq!(response["truncated"], 0);
        assert_total(&response, 4);
        let cards = response["cards"].as_array().unwrap();
        for parent in cards {
            let direct: Vec<_> = cards
                .iter()
                .filter(|c| c["parent_id"] == parent["id"] && c["column"] != "Ideas")
                .collect();
            let completed = direct.iter().filter(|c| c["column"] == "Done").count();
            assert_eq!(parent["total_children"], direct.len());
            assert_eq!(parent["completed_children"], completed);
        }
    }
    writer.join().unwrap()?;
    Ok(())
}

#[test]
fn wire_counts_refresh_after_edits_and_conflicts() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let mut server = Server::start(dir.path());
    assert!(matches!(server.request(Request::Admit), Reply::Ok));
    let added = match server.request(Request::Add {
        parent: 1,
        title: "Idea".into(),
        actor: "Sera".into(),
        column: "ideas".into(),
    }) {
        Reply::Card(card) => card,
        other => panic!("{other:?}"),
    };
    let initial = server.board();
    assert_eq!(
        (
            root(&initial)["completed_children"].as_u64(),
            root(&initial)["total_children"].as_u64()
        ),
        (Some(0), Some(0))
    );
    let update = || Request::Update {
        id: added["id"].as_i64().unwrap(),
        expected_revision: added["revision"].as_i64().unwrap(),
        title: None,
        pause: None,
        column: Some("backlog".into()),
        actor: "Sera".into(),
    };
    assert!(matches!(server.request(update()), Reply::Card(_)));
    assert!(matches!(server.request(update()), Reply::Error(_)));
    let response = server.board();
    assert_eq!(root(&response)["completed_children"], 0);
    assert_eq!(root(&response)["total_children"], 1);
    let mut board = Board::open(dir.path().join("board.sqlite"))?;
    let claim = board.claim(added["id"].as_i64().unwrap(), "test", 1, 60)?;
    board.complete(&claim, 2)?;
    let response = server.board();
    assert_eq!(root(&response)["completed_children"], 1);
    assert_eq!(root(&response)["total_children"], 1);
    drop(board);
    drop(server);
    let mut server = Server::start(dir.path());
    let response = server.board();
    assert_eq!(root(&response)["completed_children"], 1);
    assert_eq!(root(&response)["total_children"], 1);
    Ok(())
}
