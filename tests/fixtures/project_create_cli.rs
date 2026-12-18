use super::*;
use serde_json::json;

fn spec(h: &Harness, project_id: i64, kind: &str, digest: &str, title: &str) -> Value {
    let reference = json!({"source":"fixture/spec.md","digest":digest});
    let input = json!({"project_id":project_id,"kind":kind,
        "spec":{"reference":reference,"requirements":[
            ["scope",{"kind":"Scope","parent":null,"title":"Fixture scope","content":{"description":"","acceptance_checks":[]}}],
            ["item",{"kind":"Leaf","parent":"scope","title":title,"content":{"description":"","acceptance_checks":[]}}]
        ]},
        "observations":{"spec":reference,"repo":{"repository":"fixture-only","commit":"synthetic"},"requirements":{}}
    });
    let path = h.home().join("proposal.json");
    fs::write(&path, serde_json::to_vec(&input).unwrap()).unwrap();
    let review = h.ok(&[
        "spec",
        "prepare",
        "--input",
        path.to_str().unwrap(),
        "--actor",
        "Fixture preparer",
    ]);
    assert_eq!(review["operation"]["project_id"], project_id);
    assert_eq!(review["operation"]["card"]["parent_id"], project_id);
    let id = review["operation"]["card"]["id"].as_i64().unwrap();
    let approved = h.ok(&[
        "spec",
        "approve",
        &id.to_string(),
        "--review-token",
        &review["review_token"].to_string(),
        "--actor",
        "Fixture approver",
    ]);
    assert_eq!(approved["ok"], true);
    approved["approval"].clone()
}

#[test]
fn project_create_is_empty_paused_and_isolates_spec_edits() {
    let h = Harness::new(350);
    h.confirmed(&h.server, "project-root-fixture");
    let original = h.show();
    let original_history = h.ok(&["history", "1"]);
    assert_eq!(original["id"], 1);
    assert_eq!(h.ok(&["board"])["total_cards"], 1);

    let create = [
        "project",
        "create",
        "--title",
        "Fixture secondary",
        "--actor",
        "Fixture operator",
    ];
    for token in ["", "fixture-session"] {
        let out = h
            .cli(Path::new(PANDA))
            .env("PANDA_SESSION", token)
            .args(create)
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("nested sessions"));
    }
    let root = h.ok(&create);
    assert_eq!(
        root,
        json!({"id":2,"parent_id":null,"title":"Fixture secondary",
        "column":"Backlog","pause":"Paused","paused":true,"revision":1})
    );
    let after_create = h.ok(&["board"]);
    assert_eq!(after_create["total_cards"], 2);
    let root_history = h.ok(&["history", "2"]);
    assert_eq!(root_history["revisions"].as_array().unwrap().len(), 1);
    assert_eq!(root_history["revisions"][0]["card"]["pause"], "Paused");
    assert_eq!(
        root_history["revisions"][0]["attribution"]["actor"],
        "Fixture operator"
    );
    for key in ["events", "attempts", "products", "dependencies"] {
        assert_eq!(root_history[key], json!([]), "{key}");
    }

    for duplicate in ["Fixture secondary", original["title"].as_str().unwrap()] {
        let out = h.cmd(&[
            "project",
            "create",
            "--title",
            duplicate,
            "--actor",
            "Fixture retry",
        ]);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("already exists"));
    }
    assert_eq!(h.ok(&["board"]), after_create);
    assert_eq!(h.ok(&["history", "2"]), root_history);
    assert_eq!(h.ok(&["history", "1"]), original_history);
    assert_eq!(h.show(), original);

    // Identical source, digest, repository and requirement identifiers on both roots.
    let primary = spec(&h, 1, "InitialBoard", "v1", "Fixture item");
    let primary_board = h.show();
    let primary_leaf = primary["created"]["item"].as_i64().unwrap().to_string();
    let primary_history = h.ok(&["history", &primary_leaf]);
    let secondary = spec(&h, 2, "InitialBoard", "v1", "Fixture item");
    assert_ne!(primary["created"]["item"], secondary["created"]["item"]);
    let scope = secondary["created"]["scope"].as_i64().unwrap().to_string();
    assert_eq!(h.ok(&["history", &scope])["card"]["parent_id"], 2);
    let leaf = secondary["created"]["item"].as_i64().unwrap().to_string();
    assert_eq!(
        h.ok(&["history", &leaf])["card"]["parent_id"],
        secondary["created"]["scope"]
    );

    let update = spec(&h, 2, "UpdateFromSpec", "v2", "Fixture revised item");
    assert_eq!(update["updated"]["item"], secondary["created"]["item"]);
    let edited = h.ok(&["history", &leaf]);
    assert_eq!(edited["card"]["title"], "Fixture revised item");
    assert_eq!(edited["attempts"], json!([]));
    let project = h.ok(&["history", "2"]);
    assert_eq!(project["card"]["pause"], "Paused");
    assert_eq!(project["revisions"], root_history["revisions"]);
    assert_eq!(h.show(), primary_board);
    assert_eq!(h.ok(&["history", &primary_leaf]), primary_history);
}
