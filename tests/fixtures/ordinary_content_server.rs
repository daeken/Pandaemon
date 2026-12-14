use super::*;
use panda_board::{Attribution, Board, Column, ContentPatch, ContentUpdate};

fn write(s: &mut Server, id: i64, revision: i64, patch: Value) -> Value {
    s.agent(json!({"op":"ordinary-card-update-v1","id":id,"expected_revision":revision,"actor":"Ada","content":patch}))
}
fn read(s: &mut Server, id: i64, content: Value, revision: i64) {
    let board = s.value(Request::Board);
    let card = board["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
        .unwrap();
    let history = s.value(Request::History { id });
    for card in [card, &history["card"]] {
        assert_eq!(card["revision"], revision);
        assert_eq!(card["ordinary_content"], content);
    }
    assert!(serde_json::to_vec(&Reply::Card(board)).unwrap().len() <= 900_000);
    assert!(serde_json::to_vec(&Reply::Card(history)).unwrap().len() + 1 <= 1_048_576);
}

#[test]
fn reads_content_seeded_before_server_start() {
    let dir = tempfile::tempdir().unwrap();
    let mut board = Board::open(dir.path().join("board.sqlite")).unwrap();
    let actor = Attribution::new("seed");
    board.create_project("root", &actor).unwrap();
    let card = board
        .create_card_with_content(
            1,
            "seeded",
            Column::Backlog,
            &ContentPatch {
                description: ContentUpdate::Set("existing\n🐼".into()),
                acceptance_checks: ContentUpdate::Set(vec![
                    "".into(),
                    " same ".into(),
                    " same ".into(),
                ]),
            },
            &actor,
        )
        .unwrap();
    drop(board);
    let (child, input, output) = Server::spawn(&dir, 1, SERVER.as_ref());
    let mut s = Server {
        dir,
        child,
        input,
        output,
    };
    assert!(matches!(s.exchange(Request::Admit), Reply::Ok));
    read(
        &mut s,
        card.id,
        json!({"description":"existing\n🐼", "acceptance_checks":["", " same ", " same "]}),
        1,
    );
    s.restart();
    read(
        &mut s,
        card.id,
        json!({"description":"existing\n🐼", "acceptance_checks":["", " same ", " same "]}),
        1,
    );
}

#[test]
fn legacy_and_versioned_content_preserve_fields_and_reject_bad_requests() {
    let mut s = Server::new();
    let Reply::Card(legacy) = s
        .exchange_wire(json!({"Add":{"parent":1,"title":"legacy","actor":"Ada","column":"ideas"}}))
    else {
        panic!("legacy add rejected");
    };
    assert!(legacy.get("ordinary_content").is_none());
    let id = legacy["id"].as_i64().unwrap();
    read(
        &mut s,
        id,
        json!({"description":"", "acceptance_checks":[]}),
        1,
    );
    write(
        &mut s,
        id,
        1,
        json!({"description":" seeded \n🐼 ", "acceptance_checks":["a", "", "a"]}),
    );
    // None serialized by the new client is null, not omission. Send the actual
    // old wire shape with keys absent, including a pause-only edit.
    for (i, (fields, title, pause, column)) in [
        (
            json!({"title":"legacy edit"}),
            "legacy edit",
            "Inherit",
            "Ideas",
        ),
        (json!({"pause":"paused"}), "legacy edit", "Paused", "Ideas"),
        (
            json!({"column":"backlog"}),
            "legacy edit",
            "Paused",
            "Backlog",
        ),
        (json!({}), "legacy edit", "Paused", "Backlog"),
    ]
    .into_iter()
    .enumerate()
    {
        let revision = i as i64 + 2;
        let mut payload = json!({"id":id,"expected_revision":revision,"actor":"Ada"});
        payload
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let Reply::Card(old) = s.exchange_wire(json!({"Update":payload})) else {
            panic!("legacy update rejected")
        };
        assert!(old.get("ordinary_content").is_none());
        assert_eq!(old["revision"], revision + 1);
        assert_eq!(old["title"], title);
        assert_eq!(old["pause"], pause);
        assert_eq!(old["column"], column);
        read(
            &mut s,
            id,
            json!({"description":" seeded \n🐼 ", "acceptance_checks":["a", "", "a"]}),
            revision + 1,
        );
    }
    let before = s.value(Request::History { id });
    for patch in [
        json!({"description":3}),
        json!({"acceptance_checks":[1]}),
        json!({"unexpected":true}),
    ] {
        let err = s.error(Request::Agent(json!({"op":"ordinary-card-update-v1","id":id,"expected_revision":6,"actor":"Ada","content":patch})));
        assert!(!err.is_empty());
    }
    assert!(!s.error(Request::Agent(json!({"op":"ordinary-card-update-v1","id":id,"expected_revision":6,"actor":"Ada","session":"invalid","content":{"description":"bad"}}))).is_empty());
    assert_eq!(s.value(Request::History { id }), before);
    s.restart();
    read(
        &mut s,
        id,
        json!({"description":" seeded \n🐼 ", "acceptance_checks":["a", "", "a"]}),
        6,
    );
}

#[test]
fn both_fields_below_at_and_above_encoded_cap() {
    let mut s = Server::new();
    let id = s.value(Request::Add {
        parent: 1,
        title: "encoded".into(),
        actor: "Ada".into(),
        column: "backlog".into(),
    })["id"]
        .as_i64()
        .unwrap();
    let add = |patch| {
        Request::Agent(
            json!({"op":"ordinary-card-add-v1","parent":1,"title":"boundary add","actor":"Ada","column":"backlog","content":patch}),
        )
    };
    let description = format!("\"\n🐼{}", "x".repeat(128_000 - 10));
    let check = format!("\"\n🐼{}", "x".repeat(128_000 - 12));
    let exact = json!({"description":description,"acceptance_checks":[check]});
    let created = s.value(add(exact.clone()));
    let created_id = created["id"].as_i64().unwrap();
    assert_eq!(created, json!({"id":created_id,"revision":1}));
    read(&mut s, created_id, exact, 1);
    for (revision, length) in [(1, 127_999), (2, 128_000)] {
        // Include escaped quote, escaped control, and multibyte UTF-8.
        let description = format!("\"\n🐼{}", "x".repeat(length - 10));
        let check = format!("\"\n🐼{}", "x".repeat(length - 12));
        assert_eq!(serde_json::to_vec(&description).unwrap().len(), length);
        assert_eq!(serde_json::to_vec(&vec![&check]).unwrap().len(), length);
        assert_eq!(
            write(
                &mut s,
                id,
                revision,
                json!({"description":description,"acceptance_checks":[check]})
            )["revision"],
            revision + 1
        );
        read(
            &mut s,
            id,
            json!({"description":description,"acceptance_checks":[check]}),
            revision + 1,
        );
    }
    let before = s.value(Request::History { id });
    let oversized_description = format!("\"\n🐼{}", "x".repeat(128_001 - 10));
    let oversized_check = format!("\"\n🐼{}", "x".repeat(128_001 - 12));
    let board_before = s.value(Request::Board);
    let total = board_before["total_cards"].clone();
    for patch in [
        json!({"description":oversized_description,"acceptance_checks":["valid"]}),
        json!({"description":"valid","acceptance_checks":[oversized_check]}),
    ] {
        assert!(s.error(add(patch.clone())).contains("size"));
        assert_eq!(s.value(Request::Board)["total_cards"], total);
        assert!(!s.error(Request::Agent(json!({"op":"ordinary-card-update-v1","id":id,"expected_revision":3,"actor":"Ada","title":"must not change","content":patch}))).is_empty());
        assert_eq!(s.value(Request::History { id }), before);
    }
}

#[test]
fn previously_stored_huge_content_is_preserved_by_legacy_and_versioned_writes() {
    let mut s = Server::new();
    let id = s.value(Request::Add {
        parent: 1,
        title: "large".into(),
        actor: "Ada".into(),
        column: "backlog".into(),
    })["id"]
        .as_i64()
        .unwrap();
    let huge = "x".repeat(950_000);
    let mut board = Board::open(s.dir.path().join("board.sqlite")).unwrap();
    board
        .edit_card_content(
            id,
            1,
            &ContentPatch {
                description: ContentUpdate::Set(huge.clone()),
                acceptance_checks: ContentUpdate::Set(vec!["small".into()]),
            },
            &Attribution::new("seed"),
        )
        .unwrap();
    drop(board);
    let legacy = s.value(Request::Update {
        id,
        expected_revision: 2,
        title: Some("legacy".into()),
        pause: None,
        column: None,
        actor: "Ada".into(),
    });
    assert_eq!(legacy["revision"], 3);
    assert!(legacy.get("ordinary_content").is_none());
    assert!(serde_json::to_vec(&Reply::Card(legacy)).unwrap().len() + 1 < 1_048_576);
    assert_eq!(
        write(&mut s, id, 3, json!({"acceptance_checks":["replaced"]})),
        json!({"id":id,"revision":4})
    );
    assert_eq!(
        write(&mut s, id, 4, json!({"acceptance_checks":null})),
        json!({"id":id,"revision":5})
    );
    assert!(!s.error(Request::History { id }).is_empty());
    assert!(!s.error(Request::Board).is_empty());
    let board = Board::open(s.dir.path().join("board.sqlite")).unwrap();
    let (card, content) = board.card_with_content(id).unwrap();
    assert_eq!(card.revision, 5);
    assert_eq!(content.description, huge);
    assert!(content.acceptance_checks.is_empty());
    assert_eq!(board.history(id).unwrap().len(), 5);
}

#[test]
fn stored_content_on_feature_metadata_card_cannot_change_inputs_or_products() {
    let mut s = Server::new();
    let seed = s.agent(json!({"op":GUARDED_FEATURE_OP,"id":"protected-content","title":"Original goal","actor":"Ada","acceptance_checks":["original check"]}));
    let id = seed["planning"].as_i64().unwrap();
    let claim = s.claim(id);
    let plan = s.deliver(
        session(&claim),
        json!({"summary":"protected plan","acceptance_checks":["plan check"]}),
    );
    let before = s.value(Request::History { id });
    assert_eq!(before["products"].as_array().unwrap().len(), 1);
    assert_eq!(before["products"][0]["id"], plan["id"]);
    let before_card = before["card"].clone();
    let board = Board::open(s.dir.path().join("board.sqlite")).unwrap();
    let card = board.get_card(id).unwrap();
    let products = board.products(id).unwrap();
    drop(board);
    write(
        &mut s,
        id,
        card.revision,
        json!({"description":"ordinary", "acceptance_checks":["not feature criteria"]}),
    );
    let after = s.value(Request::History { id });
    for key in ["key", "kind", "feature", "description"] {
        assert_eq!(before_card.get(key), after["card"].get(key), "{key}");
    }
    assert_eq!(before["products"], after["products"]);
    assert_eq!(before["input_products"], after["input_products"]);
    assert_eq!(before["attempts"], after["attempts"]);
    assert_eq!(before["dependencies"], after["dependencies"]);
    let board = Board::open(s.dir.path().join("board.sqlite")).unwrap();
    assert_eq!(board.products(id).unwrap(), products);
    drop(board);
    s.restart();
    read(
        &mut s,
        id,
        json!({"description":"ordinary","acceptance_checks":["not feature criteria"]}),
        card.revision + 1,
    );
}

#[test]
fn real_rendered_board_prefix_and_history_trimming_are_bounded() {
    let mut s = Server::new();
    let mut board = Board::open(s.dir.path().join("board.sqlite")).unwrap();
    let actor = Attribution::new("seed");
    let payload = "🌲\"\n".repeat(18_000);
    let patch = ContentPatch {
        description: ContentUpdate::Set(payload.clone()),
        acceptance_checks: ContentUpdate::Keep,
    };
    let first = board
        .create_card_with_content(1, "first", Column::Backlog, &patch, &actor)
        .unwrap();
    let second = board
        .create_card_with_content(1, "second", Column::Backlog, &patch, &actor)
        .unwrap();
    let third = board
        .create_card_with_content(1, "third", Column::Backlog, &patch, &actor)
        .unwrap();
    let mut current = first.clone();
    for n in 0..30 {
        let edit = panda_board::Edit {
            title: format!("{n} {}", "x".repeat(4000)),
            column: current.column,
            pause: current.pause,
            parent_id: current.parent_id,
        };
        current = board
            .edit_card(current.id, current.revision, &edit, &actor)
            .unwrap();
    }
    drop(board);
    let response = s.value(Request::Board);
    let cards = response["cards"].as_array().unwrap();
    assert_eq!(response["total_cards"], 4);
    assert_eq!(
        response["returned_cards"].as_u64().unwrap() as usize,
        cards.len()
    );
    assert_eq!(
        response["truncated"].as_u64().unwrap() as usize,
        4 - cards.len()
    );
    assert!(cards.iter().any(|c| c["id"] == first.id));
    assert!(cards.iter().any(|c| c["id"] == second.id));
    assert!(!cards.iter().any(|c| c["id"] == third.id));
    let bytes: usize = cards
        .iter()
        .map(|c| serde_json::to_vec(c).unwrap().len() + 1)
        .sum();
    assert!(bytes <= 384_000);
    for c in cards.iter().filter(|c| c["id"] != 1) {
        assert_eq!(c["ordinary_content"]["description"], payload);
    }
    assert!(serde_json::to_vec(&Reply::Card(response)).unwrap().len() + 1 <= 1_048_576);
    let history = s.value(Request::History { id: first.id });
    assert_eq!(history["card"]["ordinary_content"]["description"], payload);
    assert_eq!(history["revisions"].as_array().unwrap().len(), 24);
    assert_eq!(history["truncated"]["revisions"], 7);
    assert!(serde_json::to_vec(&history).unwrap().len() <= 384_000);
    assert!(serde_json::to_vec(&Reply::Card(history)).unwrap().len() <= 900_000);
}

#[test]
fn history_budget_counts_additional_byte_trimming() {
    let mut s = Server::new();
    let mut board = Board::open(s.dir.path().join("board.sqlite")).unwrap();
    let actor = Attribution::new("seed");
    let patch = ContentPatch {
        description: ContentUpdate::Set("x".repeat(350_000)),
        acceptance_checks: ContentUpdate::Keep,
    };
    let mut card = board
        .create_card_with_content(1, "initial", Column::Backlog, &patch, &actor)
        .unwrap();
    for i in 0..30 {
        let edit = panda_board::Edit {
            title: format!("{i} {}", "y".repeat(3900)),
            parent_id: card.parent_id,
            column: card.column,
            pause: card.pause,
        };
        card = board
            .edit_card(card.id, card.revision, &edit, &actor)
            .unwrap();
    }
    drop(board);
    let history = s.value(Request::History { id: card.id });
    let kept = history["revisions"].as_array().unwrap().len();
    assert!(kept < 24);
    assert_eq!(
        history["truncated"]["revisions"].as_u64().unwrap() as usize,
        31 - kept
    );
    assert_eq!(
        history["card"]["ordinary_content"]["description"],
        "x".repeat(350_000)
    );
    assert!(serde_json::to_vec(&history).unwrap().len() <= 384_000);
    assert!(serde_json::to_vec(&Reply::Card(history)).unwrap().len() <= 900_000);
}

#[test]
fn root_content_is_forbidden_but_ordinary_root_edit_remains_allowed() {
    let mut s = Server::new();
    let before = s.value(Request::History { id: 1 });
    let rev = before["card"]["revision"].as_i64().unwrap();
    for patch in [
        json!({"description":"x"}),
        json!({"description":null}),
        json!({"acceptance_checks":null}),
    ] {
        assert!(!s.error(Request::Agent(json!({"op":"ordinary-card-update-v1","id":1,"expected_revision":rev,"actor":"Ada","title":"no","content":patch}))).is_empty());
        assert_eq!(s.value(Request::History { id: 1 }), before);
    }
    let edited = s.value(Request::Update {
        id: 1,
        expected_revision: rev,
        title: Some("yes".into()),
        pause: None,
        column: None,
        actor: "Ada".into(),
    });
    assert_eq!(edited["title"], "yes");
}
