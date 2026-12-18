//! Process-level bootstrap and attempt-fencing exercises with no provider calls.
#![cfg(unix)]
use pandaemon::{
    protocol::{Reply, Request},
    runtime::GUARDED_FEATURE_OP,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};
use tempfile::TempDir;

#[path = "fixtures/ordinary_content_server.rs"]
mod ordinary_content_server;

const SERVER: &str = env!("CARGO_BIN_EXE_panda-server");
const COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const WRONG_COMMIT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

struct Server {
    dir: TempDir,
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}
impl Server {
    fn spawn(
        dir: &TempDir,
        generation: u64,
        binary: &std::path::Path,
    ) -> (Child, ChildStdin, BufReader<ChildStdout>) {
        let mut child = Command::new(binary)
            .env_clear()
            .env("HOME", dir.path())
            .env("TMPDIR", dir.path())
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .current_dir(dir.path())
            .arg("--generation")
            .arg(generation.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        (child, input, output)
    }
    fn new() -> Self {
        Self::with_binary(SERVER.as_ref())
    }
    fn with_binary(binary: &std::path::Path) -> Self {
        Self::in_directory(tempfile::tempdir().unwrap(), binary)
    }
    fn in_directory(dir: TempDir, binary: &std::path::Path) -> Self {
        let (child, input, output) = Self::spawn(&dir, 1, binary);
        let mut server = Self {
            dir,
            child,
            input,
            output,
        };
        assert!(matches!(server.exchange(Request::Admit), Reply::Ok));
        server
    }
    fn restart(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
        let (child, input, output) = Self::spawn(&self.dir, 2, SERVER.as_ref());
        self.child = child;
        self.input = input;
        self.output = output;
        assert!(matches!(self.exchange(Request::Admit), Reply::Ok));
    }
    fn exchange(&mut self, request: Request) -> Reply {
        self.exchange_wire(request)
    }
    fn exchange_wire(&mut self, request: impl serde::Serialize) -> Reply {
        serde_json::to_writer(&mut self.input, &request).unwrap();
        self.input.write_all(b"\n").unwrap();
        self.input.flush().unwrap();
        let mut line = String::new();
        assert_ne!(
            self.output.read_line(&mut line).unwrap(),
            0,
            "server exited unexpectedly"
        );
        assert!(
            line.ends_with('\n') && line.len() <= 900_001,
            "invalid reply frame"
        );
        serde_json::from_str(&line).unwrap()
    }
    fn value(&mut self, request: Request) -> Value {
        match self.exchange(request) {
            Reply::Card(v) => v,
            other => panic!("unexpected reply: {other:?}"),
        }
    }
    fn error(&mut self, request: Request) -> String {
        match self.exchange(request) {
            Reply::Error(e) => e,
            other => panic!("expected error, got {other:?}"),
        }
    }
    fn agent(&mut self, payload: Value) -> Value {
        self.value(Request::Agent(payload))
    }
    fn claim(&mut self, id: i64) -> Value {
        self.agent(json!({"op":"claim", "worker":"local-test-worker", "card":id}))
    }
    fn deliver(&mut self, session: &str, result: Value) -> Value {
        self.agent(json!({"op":"deliver", "session":session, "result":result}))
    }
    fn card(&mut self, id: i64) -> Value {
        self.value(Request::Board)["cards"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == id)
            .unwrap()
            .clone()
    }
    fn update(&mut self, id: i64, title: Option<&str>, pause: Option<&str>) -> Value {
        let revision = self.card(id)["revision"].as_i64().unwrap();
        self.value(Request::Update {
            id,
            expected_revision: revision,
            title: title.map(str::to_owned),
            pause: pause.map(str::to_owned),
            column: None,
            actor: "Sera".into(),
        })
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn imported_root_is_ordinary_even_when_ready_and_does_not_pause_development() {
    // Seed the two roots offline, then use the real operator RPC to import.
    let dir = tempfile::tempdir().unwrap();
    let project = {
        use panda_board::{Attribution, Board};
        let mut board = Board::open(dir.path().join("board.sqlite")).unwrap();
        let fixture = Attribution::new("fixture");
        assert_eq!(
            board
                .create_project("Renamed development", &fixture)
                .unwrap()
                .id,
            1
        );
        // Titles are not project identity.
        board.create_project("Pandaemon", &fixture).unwrap().id
    };
    let mut s = Server::in_directory(dir, SERVER.as_ref());
    s.update(project, None, Some("paused"));
    let spec_ref = json!({"source":"example.md","digest":"v1"});
    let prepare = s.agent(json!({
        "op":"spec-operation-prepare-v1", "project_id":project, "kind":"InitialBoard", "actor":"fixture",
        "spec":{"reference":spec_ref,"requirements":[
            ["group",{"kind":"Scope","parent":null,"title":"Example group","content":{"description":"","acceptance_checks":[]}}],
            ["leaf",{"kind":"Leaf","parent":"group","title":"Example leaf","content":{"description":"Example source description","acceptance_checks":["Observe result"]}}]
        ]},
        "observations":{"spec":spec_ref,"repo":{"repository":"example-repo","commit":"example-commit"},"requirements":{}}
    }));
    assert_eq!(prepare["ok"], true, "{prepare}");
    let approved = s.agent(json!({
        "op":"spec-operation-approve-v1", "operation_id":prepare["operation"]["card"]["id"],
        "review_token":prepare["review_token"], "actor":"fixture"
    }));
    assert_eq!(approved["ok"], true, "{approved}");
    let group = approved["approval"]["created"]["group"].as_i64().unwrap();
    let leaf = approved["approval"]["created"]["leaf"].as_i64().unwrap();
    let old = s.card(leaf);
    assert_eq!(old["parent_id"], group);
    let edited = s.agent(json!({
        "op":"ordinary-card-update-v1","id":leaf,"expected_revision":old["revision"],
        "column":"Backlog","title":"Edited example","actor":"fixture",
        "content":{"description":"Edited example description","acceptance_checks":["Observe edited result"]}
    }));
    assert_eq!(edited["id"], leaf);
    let added = s.agent(json!({
        "op":"ordinary-card-add-v1","parent":group,"column":"Backlog","title":"Example follow-up","actor":"fixture","content":{}
    }))["id"].as_i64().unwrap();
    assert!(
        s.card(leaf)["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r.as_str().unwrap().contains("paused"))
    );

    let new_feature = json!({"op":GUARDED_FEATURE_OP,"id":"scope-fixture","title":"Built-in feature","actor":"fixture"});
    let mut targeted = new_feature.clone();
    targeted["project_id"] = json!(project);
    let before = s.value(Request::Board);
    assert!(s.error(Request::Agent(targeted)).contains("built-in only"));
    assert_eq!(s.value(Request::Board), before);
    let feature = s.agent(new_feature);
    let feature_id = feature["feature"].as_i64().unwrap();
    let planner = feature["planning"].as_i64().unwrap();
    assert_eq!(s.card(feature_id)["parent_id"], 1);
    let next = json!({"op":"claim","worker":"local-test-worker"});
    let assignment = s.agent(next.clone());
    assert_eq!(assignment["card"]["id"], planner);
    assert_eq!(assignment["inputs"], json!([]));

    s.update(project, None, Some("normal"));
    for id in [leaf, added] {
        let card = s.card(id);
        assert_eq!(card["reasons"], json!([])); // ordinarily ready, not a development job
        assert!(card.get("key").is_none() && card.get("kind").is_none());
        assert_eq!(s.claim(id), Value::Null);
    }
    assert_eq!(s.agent(next.clone()), Value::Null);
    let history = s.value(Request::History { id: leaf });
    assert_eq!(history["card"]["title"], "Edited example");
    assert_eq!(
        history["card"]["ordinary_content"]["description"],
        "Edited example description"
    );
    for field in ["attempts", "events", "products"] {
        assert_eq!(history[field], json!([]));
    }
    assert!(
        s.error(Request::Agent(
            json!({"op":"release-evidence-v1","card":leaf})
        ))
        .contains("outside the built-in")
    );

    let ordinary = s.value(Request::Add {
        parent: 1,
        title: "Local development work".into(),
        actor: "fixture".into(),
        column: "Backlog".into(),
    });
    let ordinary_assignment = s.agent(next);
    assert_eq!(ordinary_assignment["card"]["id"], ordinary["id"]);
    assert_eq!(ordinary_assignment["job"]["kind"], "implementation");
    assert_eq!(ordinary_assignment["inputs"], json!([]));
    assert_eq!(ordinary_assignment["context"], json!([]));
}

#[test]
fn a_pinned_delivery_from_another_root_is_not_an_assignment_input() {
    use panda_board::{Attribution, Board, Column, Dependency};
    let dir = tempfile::tempdir().unwrap();
    let target = {
        // Synthetic historical data built with the generic Board API, which
        // does not give every application the Pandaemon-specific scope rule.
        let mut board = Board::open(dir.path().join("board.sqlite")).unwrap();
        let actor = Attribution::new("fixture");
        let builtin = board.create_project("Development", &actor).unwrap().id;
        let separate = board.create_project("Example", &actor).unwrap().id;
        let mut upstream = None;
        for (parent, title) in [
            (separate, "Example producer"),
            (builtin, "Derived output"),
            (builtin, "Consumer"),
        ] {
            let card = board
                .create_card(parent, title, Column::Backlog, &actor)
                .unwrap();
            if let Some(card_id) = upstream {
                board
                    .add_dependency(
                        card.id,
                        card.revision,
                        Dependency::Delivery {
                            card_id,
                            name: "sample".into(),
                        },
                        &actor,
                    )
                    .unwrap();
            }
            if title != "Consumer" {
                let claim = board.claim(card.id, "fixture", 0, 100).unwrap();
                board
                    .finish(
                        &claim,
                        "sample",
                        "example",
                        "Synthetic result",
                        "Example check",
                        1,
                    )
                    .unwrap();
            }
            upstream = Some(card.id);
        }
        upstream.unwrap()
    };
    let mut s = Server::in_directory(dir, SERVER.as_ref());
    assert!(
        s.error(Request::Agent(
            json!({"op":"claim","worker":"fixture","card":target})
        ))
        .contains("outside the built-in")
    );
    assert_eq!(
        s.value(Request::History { id: target })["events"],
        json!([])
    );
}

fn session(assignment: &Value) -> &str {
    assignment["session"].as_str().unwrap()
}
fn links(value: &Value) -> BTreeSet<(i64, i64)> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["product_id"].as_i64().unwrap(),
                p["revision"].as_i64().unwrap(),
            )
        })
        .collect()
}
fn products(value: &Value) -> BTreeSet<(i64, i64)> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p["id"].as_i64().unwrap(), p["revision"].as_i64().unwrap()))
        .collect()
}
fn pair(product: &Value) -> (i64, i64) {
    (
        product["id"].as_i64().unwrap(),
        product["revision"].as_i64().unwrap(),
    )
}
fn assert_inputs(assignment: &Value, expected: &[&Value]) {
    assert_eq!(
        products(&assignment["inputs"]),
        expected.iter().map(|p| pair(p)).collect()
    );
}
fn bootstrap(s: &mut Server) -> (Value, i64) {
    let seed = s.value(Request::Bootstrap);
    let before = s.value(Request::Board);
    assert_eq!(seed, s.value(Request::Bootstrap));
    assert_eq!(
        before,
        s.value(Request::Board),
        "bootstrap duplicated or altered cards"
    );
    let plan = seed["planning"].as_i64().unwrap();
    assert_eq!(s.card(plan)["key"], "plan");
    (seed, plan)
}
fn planned(s: &mut Server) -> (Value, Vec<i64>) {
    let (_, id) = bootstrap(s);
    let claim = s.claim(id);
    assert_eq!(claim["job"]["key"], "plan");
    let output = s.deliver(
        session(&claim),
        json!({"summary":"Plan the reviewed change"}),
    );
    let payload: Value = serde_json::from_str(output["payload"].as_str().unwrap()).unwrap();
    let ids: Vec<i64> = payload["created_cards"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_i64().unwrap())
        .collect();
    assert_eq!(ids.len(), 8);
    assert_eq!(ids.iter().copied().collect::<BTreeSet<_>>().len(), 8);
    let board_before = s.value(Request::Board);
    s.value(Request::Bootstrap);
    assert_eq!(board_before, s.value(Request::Board));
    for (&id, key) in ids.iter().zip([
        "definition",
        "challenge",
        "revision",
        "approval",
        "implement",
        "integrate",
        "verify",
        "release",
    ]) {
        assert_eq!(s.card(id)["key"], key);
    }
    (output, ids)
}
fn deliver_simple(s: &mut Server, id: i64, expected: &[&Value], result: Value) -> Value {
    let assignment = s.claim(id);
    assert!(!assignment.is_null(), "card {id} was not claimable");
    assert_inputs(&assignment, expected);
    let out = s.deliver(session(&assignment), result);
    assert_eq!(
        links(&out["inputs"]),
        expected.iter().map(|p| pair(p)).collect()
    );
    out
}
fn through_revision(s: &mut Server) -> (Vec<i64>, Value, Value) {
    let (plan, ids) = planned(s);
    for &id in &ids[1..] {
        assert!(
            s.claim(id).is_null(),
            "downstream card unexpectedly runnable: {id}"
        );
    }
    let definition = deliver_simple(s, ids[0], &[&plan], json!({"summary":"First definition"}));
    assert!(s.claim(ids[2]).is_null());
    let challenge = deliver_simple(
        s,
        ids[1],
        &[&definition],
        json!({"summary":"Clarify Ideas and adverse verdicts", "verdict":"changes_requested"}),
    );
    assert!(s.claim(ids[4]).is_null());
    let revision = deliver_simple(
        s,
        ids[2],
        &[&definition, &challenge],
        json!({"summary":"Revised criteria"}),
    );
    (ids, revision, challenge)
}

#[test]
fn bootstrap_review_and_delivery_graph_runs_twice_with_pinned_inputs() {
    for _ in 0..2 {
        let mut s = Server::new();
        let (ids, revision, challenge) = through_revision(&mut s);
        let approval = deliver_simple(
            &mut s,
            ids[3],
            &[&revision, &challenge],
            json!({"summary":"Approved revised criteria", "verdict":"approved"}),
        );
        let implementation = deliver_simple(
            &mut s,
            ids[4],
            &[&revision, &approval],
            json!({"summary":"Implementation", "commit":COMMIT}),
        );
        let integration = deliver_simple(
            &mut s,
            ids[5],
            &[&implementation, &approval],
            json!({"summary":"Integrated", "commit":COMMIT}),
        );
        assert!(
            s.claim(ids[7]).is_null(),
            "release must wait for verification"
        );
        let verify = s.claim(ids[6]);
        assert_inputs(&verify, &[&integration, &revision, &approval]);
        let mismatch = s.error(Request::Agent(json!({"op":"deliver", "session":session(&verify), "result":{"summary":"Wrong revision", "verdict":"passed", "commit":WRONG_COMMIT}})));
        assert!(mismatch.contains("integrated commit"));
        let verification = s.deliver(
            session(&verify),
            json!({"summary":"Verified", "verdict":"passed", "commit":COMMIT}),
        );
        assert_eq!(
            links(&verification["inputs"]),
            [&integration, &revision, &approval]
                .iter()
                .map(|p| pair(p))
                .collect()
        );
        let release = s.claim(ids[7]);
        assert_inputs(&release, &[&integration, &verification]);
        let waiting = s.agent(json!({"op":"release", "session":session(&release), "reason":"awaiting supervised deployment"}));
        assert_eq!(waiting["waiting"], "awaiting supervised deployment");
        assert!(
            s.card(ids[7])["waiting"]["reason"]
                .as_str()
                .unwrap()
                .contains("supervised")
        );
    }
}

#[test]
fn adverse_review_and_failed_verification_do_not_unlock_downstream_work() {
    let mut s = Server::new();
    let (ids, revision, challenge) = through_revision(&mut s);
    let review = deliver_simple(
        &mut s,
        ids[3],
        &[&revision, &challenge],
        json!({"summary":"More work required", "verdict":"changes_requested"}),
    );
    assert_eq!(review["name"], "review");
    assert!(s.claim(ids[4]).is_null());
    assert!(s.claim(ids[5]).is_null());
    assert!(s.claim(ids[7]).is_null());

    let mut s = Server::new();
    let (ids, revision, challenge) = through_revision(&mut s);
    let approval = deliver_simple(
        &mut s,
        ids[3],
        &[&revision, &challenge],
        json!({"summary":"Approved", "verdict":"approved"}),
    );
    let implementation = deliver_simple(
        &mut s,
        ids[4],
        &[&revision, &approval],
        json!({"summary":"Implementation", "commit":COMMIT}),
    );
    let integration = deliver_simple(
        &mut s,
        ids[5],
        &[&implementation, &approval],
        json!({"summary":"Integrated", "commit":COMMIT}),
    );
    let failed = deliver_simple(
        &mut s,
        ids[6],
        &[&integration, &revision, &approval],
        json!({"summary":"Failed tests", "verdict":"failed", "commit":COMMIT}),
    );
    assert_eq!(failed["name"], "failed-verification");
    let reply = ask(&mut s, ids[4], "Did the integrated revision pass?");
    let payload = &reply["answer"]["payload"];
    assert!(
        payload["answer"]
            .as_str()
            .unwrap()
            .contains("Verification failed")
    );
    cited(
        &payload["trace"]["verifications"][0]["verification"],
        &failed,
    );
    assert!(s.claim(ids[7]).is_null());
}

#[test]
fn sessions_are_scoped_paused_fenced_and_absent_from_history() {
    let mut s = Server::new();
    let (_, plan) = bootstrap(&mut s);
    let assignment = s.claim(plan);
    let token = session(&assignment).to_owned();
    let sibling = s.value(Request::Add {
        parent: 1,
        title: "Independent work".into(),
        actor: "Sera".into(),
        column: "backlog".into(),
    })["id"]
        .as_i64()
        .unwrap();
    let scope = s.agent(json!({"op":"call_tool", "session":token, "name":"card", "card":sibling, "worker":"impostor", "args":{}}));
    assert_eq!(scope["id"], plan);
    let pinned = s.agent(
        json!({"op":"call_tool", "session":token, "name":"assignment", "card":1, "args":{}}),
    );
    assert_eq!(pinned["card"]["id"], plan);
    assert!(
        s.error(Request::Agent(
            json!({"op":"call_tool", "session":token, "name":"card", "args":{"card":1}})
        ))
        .contains("no parameters")
    );
    assert!(
        s.error(Request::Agent(
            json!({"op":"call_tool", "session":token, "name":"bootstrap", "args":{}})
        ))
        .contains("unavailable")
    );
    s.update(1, None, Some("paused"));
    assert!(
        s.claim(sibling).is_null(),
        "paused ancestor allowed a new claim"
    );
    assert!(
        s.error(Request::Agent(json!({"op":"heartbeat", "session":token})))
            .contains("paused")
    );
    assert!(
        s.error(Request::Agent(
            json!({"op":"deliver", "session":token, "result":{"summary":"not while paused"}})
        ))
        .contains("paused")
    );
    s.update(1, None, Some("normal"));
    s.agent(json!({"op":"heartbeat", "session":token}));
    let sibling_assignment = s.claim(sibling);
    let sibling_token = session(&sibling_assignment).to_owned();
    assert_ne!(token, sibling_token);
    let sibling_scope = s.agent(
        json!({"op":"call_tool", "session":sibling_token, "name":"card", "card":plan, "args":{}}),
    );
    assert_eq!(sibling_scope["id"], sibling);
    let sibling_history = s.value(Request::History { id: sibling }).to_string();
    assert!(!sibling_history.contains(&sibling_token));
    let history = s.value(Request::History { id: plan }).to_string();
    assert!(!history.contains(&token));
    s.restart();
    assert!(
        s.error(Request::Agent(json!({"op":"heartbeat", "session":token})))
            .contains("fenced")
    );
    assert!(
        s.error(Request::Agent(
            json!({"op":"heartbeat", "session":sibling_token})
        ))
        .contains("fenced")
    );
    assert!(
        !s.value(Request::History { id: plan })
            .to_string()
            .contains(&token)
    );
}

#[test]
fn native_feature_claim_pins_model_and_attributes_each_attempt() {
    let mut s = Server::new();
    bootstrap(&mut s);
    let seed = s.agent(json!({"op":GUARDED_FEATURE_OP,"id":"model-selection","title":"Model selection fixture","actor":"fixture"}));
    let other = s.agent(json!({"op":GUARDED_FEATURE_OP,"id":"other-feature","title":"Second fixture","actor":"fixture"}));
    let plan = seed["planning"].as_i64().unwrap();
    let request = json!({"op":"claim-native-feature-v1","model":"gpt-6.3-astra","card":plan,"feature":seed["feature"]});
    for (field, bad) in [
        ("model", json!("deepseek-flash")),
        ("model", Value::Null),
        ("card", Value::Null),
        ("feature", json!(1)),
        ("session", json!("forged")),
    ] {
        let mut invalid = request.clone();
        invalid[field] = bad;
        s.error(Request::Agent(invalid));
    }
    s.error(Request::Agent(
        json!({"op":"claim","model":"gpt-6.3-astra","worker":"legacy","card":plan}),
    ));
    let mut wrong_parent = request.clone();
    wrong_parent["feature"] = other["feature"].clone();
    assert!(s.agent(wrong_parent).is_null());
    assert_eq!(
        s.value(Request::History { id: plan })["attempts"],
        json!([])
    );

    let astra = s.agent(request);
    assert_eq!(astra["model"], "gpt-6.3-astra");
    assert_eq!(astra["effort"], "xhigh");
    let pinned = s.agent(json!({"op":"call_tool","session":session(&astra),"name":"assignment","model":"gpt-6.1-terra"}));
    assert_eq!(pinned["model"], astra["model"]);
    assert_eq!(pinned["effort"], astra["effort"]);
    assert_eq!(pinned["generation"], astra["generation"]);
    s.agent(json!({"op":"release","session":session(&astra),"reason":"fixture retry"}));
    let terra = s.claim(plan);
    assert_eq!(terra["model"], "gpt-6.1-terra");
    assert_eq!(terra["effort"], "xhigh");
    assert_ne!(astra["generation"], terra["generation"]);
    let history = s.value(Request::History { id: plan });
    for (i, (assignment, worker)) in [(&astra, "astra-local"), (&terra, "local-test-worker")]
        .into_iter()
        .enumerate()
    {
        assert_eq!(history["attempts"][i]["worker"], worker);
        assert_eq!(
            history["attempts"][i]["generation"],
            assignment["generation"]
        );
        let attempt_id = json!(format!("{plan}:{}", assignment["generation"]));
        let event = history["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|event| event["kind"] == "assignment" && event["attempt_id"] == attempt_id)
            .unwrap();
        assert_eq!(event["actor"], worker);
        assert_eq!(event["payload"]["model"], assignment["model"]);
        assert_eq!(event["payload"]["effort"], assignment["effort"]);
        assert!(!history.to_string().contains(session(assignment)));
    }
}

#[test]
fn edited_requirements_fence_active_delivery_and_detect_revision_conflicts() {
    let mut s = Server::new();
    let (_, plan) = bootstrap(&mut s);
    let assignment = s.claim(plan);
    let token = session(&assignment);
    let old = s.card(plan);
    s.update(plan, Some("Changed written requirements"), None);
    let conflict = s.error(Request::Update {
        id: plan,
        expected_revision: old["revision"].as_i64().unwrap(),
        title: Some("stale".into()),
        pause: None,
        column: None,
        actor: "Sera".into(),
    });
    assert!(conflict.contains("revision"));
    let error = s.error(Request::Agent(
        json!({"op":"deliver", "session":token, "result":{"summary":"old requirements"}}),
    ));
    assert!(
        error.contains("revision") || error.contains("changed"),
        "{error}"
    );
}

fn created(product: &Value) -> Vec<i64> {
    let result: Value = serde_json::from_str(product["payload"].as_str().unwrap()).unwrap();
    serde_json::from_value(result["created_cards"].clone()).unwrap()
}

#[test]
#[ignore = "requires an actual pre-guard server via PANDA_LEGACY_SERVER"]
fn old_server_rejects_guarded_creation_without_board_mutation() {
    let binary = std::env::var_os("PANDA_LEGACY_SERVER")
        .expect("set PANDA_LEGACY_SERVER to the old panda-server path");
    let mut s = Server::with_binary(std::path::Path::new(&binary));
    let before = s.value(Request::Board);
    let mut payload = json!({"op":GUARDED_FEATURE_OP,"id":"compat","title":"Requested behavior","actor":"Sera","acceptance_checks":["Observe the behavior"]});
    assert!(
        s.error(Request::Agent(payload.clone()))
            .contains("session required")
    );
    assert_eq!(s.value(Request::Board), before);
    payload["op"] = json!("feature");
    assert!(
        s.agent(payload)["feature"].is_number(),
        "old server actually supports feature creation"
    );
}

#[test]
fn new_server_rejects_unguarded_creation_without_board_mutation() {
    let mut s = Server::new();
    let before = s.value(Request::Board);
    let request = json!({"op":"feature","id":"compat","title":"Requested behavior","actor":"Sera"});
    assert!(s.error(Request::Agent(request)).contains("updated client"));
    assert_eq!(s.value(Request::Board), before);
}

fn scope_checks(ids: &[&str], gap: Option<&str>) -> Value {
    json!(ids.iter().map(|id| json!({"id":id,
        "status":if Some(*id) == gap {"gap"} else {"covered"},
        "evidence": if Some(*id) == gap {"Only a prerequisite is provided"} else {"Direct behavior and a targeted check"}
    })).collect::<Vec<_>>())
}

fn audited_checks() -> Value {
    let mut audited = scope_checks(&["goal", "plan-1"], None);
    for row in audited.as_array_mut().unwrap() {
        row["behavior"] = json!({"path":"src/lib.rs","line":1,"excerpt":"result"});
        row["verification"] = json!({"path":"tests/feature.rs","line":1,"excerpt":"assert"});
    }
    audited
}

#[test]
fn reduced_feature_cannot_unlock_implementation_or_verification() {
    let mut s = Server::new();
    bootstrap(&mut s);
    let seed = s.agent(
        json!({"op":GUARDED_FEATURE_OP,"id":"intent","title":"Show the board snapshot total in the Mac app",
        "actor":"Sera","acceptance_checks":["Observe the total when the list is truncated"]}),
    );
    let plan = s.claim(seed["planning"].as_i64().unwrap());
    let reject = |s: &mut Server, assignment: &Value, result: Value| {
        s.error(Request::Agent(
            json!({"op":"deliver","session":session(assignment),"result":result}),
        ))
    };
    assert!(reject(&mut s, &plan, json!({"summary":"no checks"})).contains("acceptance_checks"));
    let planned = s.deliver(
        session(&plan),
        json!({"summary":"plan",
        "acceptance_checks":["Compare on-screen total to complete snapshot"]}),
    );
    let initial = created(&planned);
    let keys = ["goal", "user-1", "plan-1"];
    let draft = deliver_simple(
        &mut s,
        initial[0],
        &[&planned],
        json!({"summary":"Decode total and test decoder",
        "scope_checks":scope_checks(&keys, Some("goal"))}),
    );
    let review = s.claim(initial[1]);
    assert_inputs(&review, &[&planned, &draft]);
    assert_eq!(
        review["feature_criteria"],
        json!([
            {"id":"goal","requirement":"Show the board snapshot total in the Mac app"},
            {"id":"user-1","requirement":"Observe the total when the list is truncated"},
            {"id":"plan-1","requirement":"Compare on-screen total to complete snapshot"}
        ])
    );
    let covered = scope_checks(&keys, None);
    for (checks, expected) in [
        (Value::Null, "missing or invalid scope_checks"),
        (
            scope_checks(&["user-1", "plan-1"], None),
            "every original criterion",
        ),
        (
            scope_checks(&["goal", "goal", "plan-1"], None),
            "repeated scope check",
        ),
        (covered.clone(), "unresolved scope gaps"),
    ] {
        assert!(
            reject(
                &mut s,
                &review,
                json!({"summary":"decoder alone","verdict":"approved","scope_checks":checks})
            )
            .contains(expected)
        );
    }
    let rejected = s.deliver(
        session(&review),
        json!({"summary":"Must expose the total to the user","verdict":"changes_requested",
        "scope_checks":scope_checks(&keys, Some("goal"))}),
    );
    let next = created(&rejected);
    let revised = s.claim(next[0]);
    assert_eq!(revised["feature_criteria"], review["feature_criteria"]);
    let revised = s.deliver(
        session(&revised),
        json!({"summary":"Show total and verify when truncated","scope_checks":covered}),
    );
    let approval = deliver_simple(
        &mut s,
        next[1],
        &[&planned, &rejected, &revised],
        json!({"summary":"approved",
        "verdict":"approved","scope_checks":covered}),
    );
    let execution = created(&approval);
    let _implementation = deliver_simple(
        &mut s,
        execution[0],
        &[&revised, &approval, &planned],
        json!({"summary":"decoder only","commit":COMMIT}),
    );
    let integration = s.claim(execution[1]);
    assert!(
        reject(
            &mut s,
            &integration,
            json!({"summary":"Decoder test passed, but total is not visible","commit":COMMIT,
        "scope_checks":scope_checks(&keys, Some("goal"))})
        )
        .contains("reported unresolved coverage (criteria: goal)")
    );
    assert!(s.claim(execution[2]).is_null());
}

#[test]
fn reusable_feature_expands_at_review_and_keeps_exact_inputs() {
    let mut s = Server::new();
    bootstrap(&mut s);
    let request = json!({"op":GUARDED_FEATURE_OP,"id":"reconcile","title":"Explain waiting operations","actor":"Sera","release":true});
    let seed = s.agent(request.clone());
    let plan = seed["planning"].as_i64().unwrap();
    let other = s
        .agent(json!({"op":GUARDED_FEATURE_OP,"id":"alerts","title":"Surface lease expiry","actor":"Sera"}));
    assert_ne!(seed["feature"], other["feature"]);
    let mut conflict = request.clone();
    conflict["release"] = false.into();
    assert!(s.error(Request::Agent(conflict)).contains("already used"));
    s.restart();
    assert_eq!(s.agent(request.clone()), seed);
    let assignment = s.claim(plan);
    assert_eq!(assignment["job"]["feature"]["title"], request["title"]);
    let mut forged = request.clone();
    forged["session"] = assignment["session"].clone();
    assert!(s.error(Request::Agent(forged)).contains("worker cannot"));
    let checks = scope_checks(&["goal", "plan-1"], None);
    let planned = s.deliver(
        session(&assignment),
        json!({"summary":"testable plan","acceptance_checks":["Check behavior with fixtures"]}),
    );
    let initial = created(&planned);
    assert_eq!(initial.len(), 2);
    assert!(s.claim(initial[1]).is_null());
    let draft = deliver_simple(
        &mut s,
        initial[0],
        &[&planned],
        json!({"summary":"draft","scope_checks":checks}),
    );
    let review = deliver_simple(
        &mut s,
        initial[1],
        &[&planned, &draft],
        json!({"summary":"missing case","verdict":"changes_requested","scope_checks":scope_checks(&["goal", "plan-1"], Some("plan-1"))}),
    );
    assert_eq!(review["name"], "review");
    let followup = created(&review);
    assert_eq!(followup.len(), 2);
    assert_eq!(s.card(followup[0])["kind"], "revision");
    assert!(s.claim(followup[1]).is_null());
    let revision = deliver_simple(
        &mut s,
        followup[0],
        &[&review, &draft, &planned],
        json!({"summary":"complete replacement","scope_checks":checks}),
    );
    s.restart();
    let yes = deliver_simple(
        &mut s,
        followup[1],
        &[&review, &revision, &planned],
        json!({"summary":"accepted","verdict":"approved","scope_checks":checks}),
    );
    let steps = created(&yes);
    assert_eq!(steps.len(), 4);
    for &id in &steps {
        assert_eq!(s.card(id)["parent_id"], seed["feature"]);
    }
    assert!(s.claim(steps[3]).is_null());
    let implementation = deliver_simple(
        &mut s,
        steps[0],
        &[&revision, &yes, &planned],
        json!({"summary":"changed","commit":COMMIT}),
    );
    let hosted =
        json!([{"criterion_id":"plan-1","required_check":"pandaemon_macos_rust_swift_v1"}]);
    assert!(s.claim(steps[2]).is_null());
    let integration = deliver_simple(
        &mut s,
        steps[1],
        &[&implementation, &yes, &planned, &revision],
        json!({"summary":"combined; hosted execution pending","commit":COMMIT,"scope_checks":audited_checks(),"hosted_ci_dependencies":hosted}),
    );
    let payload: Value = serde_json::from_str(integration["payload"].as_str().unwrap()).unwrap();
    assert_eq!(payload["hosted_ci_dependencies"], hosted);
    assert_eq!(payload["feature_scope_audit"]["version"], 1);
    assert_eq!(payload["feature_scope_audit"]["commit"], COMMIT);
    assert_eq!(payload["scope_checks"], audited_checks());
    let verification = deliver_simple(
        &mut s,
        steps[2],
        &[&integration, &revision, &yes, &planned],
        json!({"summary":"checked","verdict":"passed","commit":COMMIT}),
    );
    assert_inputs(&s.claim(steps[3]), &[&integration, &verification, &planned]);
    assert_eq!(s.card(steps[2])["verification_outcome"], "passed");
    assert_eq!(s.card(steps[3])["column"], "InProgress");
    let release_feature = s.card(seed["feature"].as_i64().unwrap());
    assert_eq!(release_feature["column"], "Backlog");
    assert_eq!(release_feature["completed_children"], 8);
    assert_eq!(release_feature["total_children"], 9);
    assert_eq!(s.agent(request), seed);

    // A separate feature may pass the first review and stop after verification.
    let plan = deliver_simple(
        &mut s,
        other["planning"].as_i64().unwrap(),
        &[],
        json!({"summary":"second plan","acceptance_checks":["Check notifications"]}),
    );
    let ids = created(&plan);
    let spec = deliver_simple(
        &mut s,
        ids[0],
        &[&plan],
        json!({"summary":"second specification","scope_checks":checks}),
    );
    let yes = deliver_simple(
        &mut s,
        ids[1],
        &[&spec, &plan],
        json!({"summary":"approved directly","verdict":"approved","scope_checks":checks}),
    );
    let steps = created(&yes);
    assert_eq!(steps.len(), 3);
    let implementation = deliver_simple(
        &mut s,
        steps[0],
        &[&spec, &yes, &plan],
        json!({"summary":"changed","commit":COMMIT}),
    );
    let integration = deliver_simple(
        &mut s,
        steps[1],
        &[&implementation, &yes, &plan, &spec],
        json!({"summary":"combined","commit":COMMIT,"scope_checks":audited_checks()}),
    );
    let check = steps[2];
    assert!(s.card(check).get("verification_outcome").is_none());
    deliver_simple(
        &mut s,
        check,
        &[&integration, &yes, &plan, &spec],
        json!({"summary":"checks passed","verdict":"passed","commit":COMMIT}),
    );
    assert_eq!(s.card(check)["verification_outcome"], "passed");
    let feature = s.card(other["feature"].as_i64().unwrap());
    assert_eq!(feature["column"], "Backlog");
    assert_eq!(feature["completed_children"], 6);
    assert_eq!(feature["total_children"], 6);

    let reopen = |s: &mut Server, id| {
        let old = s.card(id);
        s.value(Request::Update {
            id,
            expected_revision: old["revision"].as_i64().unwrap(),
            title: None,
            pause: None,
            column: Some("backlog".into()),
            actor: "Sera".into(),
        });
    };
    reopen(&mut s, steps[1]);
    assert!(s.card(check).get("verification_outcome").is_none());
    let revised_build = deliver_simple(
        &mut s,
        steps[1],
        &[&implementation, &yes, &plan, &spec],
        json!({"summary":"reissued build","commit":COMMIT,"scope_checks":audited_checks()}),
    );
    assert_ne!(pair(&integration), pair(&revised_build));
    // A new product at the same SHA cannot inherit the prior verdict.
    assert_eq!(s.card(check)["column"], "Done");
    assert!(s.card(check).get("verification_outcome").is_none());
    reopen(&mut s, check);
    assert!(s.card(check).get("verification_outcome").is_none());
    deliver_simple(
        &mut s,
        check,
        &[&revised_build, &yes, &plan, &spec],
        json!({"summary":"checks failed","verdict":"failed","commit":COMMIT}),
    );
    assert_eq!(s.card(check)["column"], "Done");
    assert_eq!(s.card(check)["verification_outcome"], "failed");
}

fn ask(s: &mut Server, id: i64, message: &str) -> Value {
    s.value(Request::Ask {
        id,
        message: message.into(),
    })
}

fn cited(citation: &Value, product: &Value) {
    assert_eq!(citation["card_id"], product["card_id"]);
    assert_eq!(citation["product_id"], product["id"]);
    assert_eq!(citation["revision"], product["revision"]);
    assert_eq!(citation["inputs"], product["inputs"]);
    assert_eq!(
        citation["result"],
        serde_json::from_str::<Value>(product["payload"].as_str().unwrap()).unwrap()
    );
}

#[test]
fn closed_card_ask_uses_pinned_review_and_exact_downstream_check() {
    let mut s = Server::new();
    let (plan, ids) = planned(&mut s);
    let draft = deliver_simple(
        &mut s,
        ids[0],
        &[&plan],
        json!({"summary":"Unapproved draft: count all descendants"}),
    );
    let rejection = deliver_simple(
        &mut s,
        ids[1],
        &[&draft],
        json!({"summary":"Correct the treatment of Ideas and grandchildren", "verdict":"changes_requested"}),
    );
    let rule = "Only direct non-Ideas children enter the denominator. Done children count as complete even with an adverse review; grandchildren never count.";
    let spec = deliver_simple(
        &mut s,
        ids[2],
        &[&draft, &rejection],
        json!({"summary":rule, "criteria":["Done adverse review: 1 of 1", "Ideas grandchild: excluded"]}),
    );
    let review = deliver_simple(
        &mut s,
        ids[3],
        &[&spec, &rejection],
        json!({"summary":"Approved after checking the truth table", "verdict":"approved"}),
    );
    let question = "Why did descendant #123 count?";
    let open = ask(&mut s, ids[4], question);
    assert_eq!(open["answer"]["payload"]["status"], "pending");
    let implementation = deliver_simple(
        &mut s,
        ids[4],
        &[&spec, &review],
        json!({"summary":"Compute progress from direct children", "commit":COMMIT}),
    );
    let incomplete = ask(&mut s, ids[4], question);
    assert!(
        incomplete["answer"]["payload"]["answer"]
            .as_str()
            .unwrap()
            .contains("No exact downstream verification")
    );
    // Use a different commit for the integrated build; checking the implementation
    // SHA alone does not demonstrate what was checked downstream.
    let integration = deliver_simple(
        &mut s,
        ids[5],
        &[&implementation, &review],
        json!({"summary":"Combined with the designated base", "commit":WRONG_COMMIT}),
    );
    let verification = deliver_simple(
        &mut s,
        ids[6],
        &[&integration, &spec, &review],
        json!({
            "summary":"Direct-child and adverse verdict fixtures passed on the combined build.",
            "verdict":"passed", "commit":WRONG_COMMIT,
            "evidence":{"command":"cargo test --workspace", "report":"local fixture details\n".repeat(2300)}
        }),
    );
    let release = s.claim(ids[7]);
    let token = session(&release);
    assert!(
        s.error(Request::Agent(
            json!({"op":"call_tool","session":token,"name":"ask","card":ids[4]})
        ))
        .contains("unavailable to this session")
    );

    // Publish a successor on the very same definition card *after* the reviewed
    // implementation and check closed. Using today's output binding is wrong.
    let old = s.card(ids[2]);
    s.value(Request::Update {
        id: ids[2],
        expected_revision: old["revision"].as_i64().unwrap(),
        title: None,
        pause: None,
        column: Some("backlog".into()),
        actor: "Sera".into(),
    });
    let successor = deliver_simple(
        &mut s,
        ids[2],
        &[&draft, &rejection],
        json!({"summary":"Later unreviewed replacement"}),
    );
    assert_ne!(spec["id"], successor["id"]);
    assert!(successor["revision"].as_i64() > spec["revision"].as_i64());

    // A different feature has a valid verification and the same combined SHA.
    let other = s.agent(
        json!({"op":GUARDED_FEATURE_OP,"id":"unrelated","title":"Unrelated work","actor":"Sera"}),
    );
    let plan = deliver_simple(
        &mut s,
        other["planning"].as_i64().unwrap(),
        &[],
        json!({"summary":"Other plan","acceptance_checks":["Check the unrelated outcome"]}),
    );
    let steps = created(&plan);
    let other_spec = deliver_simple(
        &mut s,
        steps[0],
        &[&plan],
        json!({"summary":"Other definition","scope_checks":scope_checks(&["goal","plan-1"], None)}),
    );
    let other_review = deliver_simple(
        &mut s,
        steps[1],
        &[&other_spec, &plan],
        json!({"summary":"Other approval","verdict":"approved","scope_checks":scope_checks(&["goal","plan-1"], None)}),
    );
    let steps = created(&other_review);
    let other_impl = deliver_simple(
        &mut s,
        steps[0],
        &[&other_spec, &other_review, &plan],
        json!({"summary":"Other implementation","commit":COMMIT}),
    );
    let other_build = deliver_simple(
        &mut s,
        steps[1],
        &[&other_impl, &other_spec, &other_review, &plan],
        json!({"summary":"Other integration","commit":WRONG_COMMIT,"scope_checks":audited_checks()}),
    );
    deliver_simple(
        &mut s,
        steps[2],
        &[&other_build, &other_spec, &other_review, &plan],
        json!({"summary":"Unrelated verification","commit":WRONG_COMMIT,"verdict":"passed"}),
    );

    let before = s.value(Request::History { id: ids[4] });
    let reply = ask(&mut s, ids[4], question);
    let payload = &reply["answer"]["payload"];
    let trace = &payload["trace"];
    let body = payload["answer"].as_str().unwrap();
    assert!(body.contains(rule) && body.contains(WRONG_COMMIT));
    assert!(body.contains("cannot establish why a particular descendant counted"));
    assert_eq!(trace["reviewed_definitions"].as_array().unwrap().len(), 1);
    assert_eq!(trace["verifications"].as_array().unwrap().len(), 1);
    cited(&trace["implementation"], &implementation);
    cited(&trace["reviewed_definitions"][0]["definition"], &spec);
    cited(&trace["reviewed_definitions"][0]["review"], &review);
    cited(&trace["verifications"][0]["integration"], &integration);
    cited(&trace["verifications"][0]["verification"], &verification);
    let encoded = reply.to_string();
    for unpublished in [
        token,
        "Later unreviewed replacement",
        "Unapproved draft",
        "Unrelated verification",
        "runtime_sessions",
        "eligibility",
    ] {
        assert!(
            !encoded.contains(unpublished),
            "unexpected scope: {unpublished}"
        );
    }
    let execution = |history: &Value| {
        history["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["conversation_id"] == "execution")
            .cloned()
            .collect::<Vec<_>>()
    };
    let after = s.value(Request::History { id: ids[4] });
    assert_eq!(execution(&before), execution(&after));
    assert_eq!(after["attempts"], before["attempts"]);
    assert_eq!(
        reply["question"]["parent_event_id"],
        execution(&before).last().unwrap()["event_id"]
    );
    assert_eq!(
        reply["answer"]["parent_event_id"],
        reply["question"]["event_id"]
    );

    // The snapshot and its IDs survive restart. Large histories do not get
    // copied recursively into new answers, and History keeps the latest fork.
    s.restart();
    let history = s.value(Request::History { id: ids[4] });
    assert!(
        history["events"]
            .as_array()
            .unwrap()
            .contains(&reply["answer"])
    );
    let mut last = reply.clone();
    for n in 0..12 {
        last = ask(&mut s, ids[4], &format!("{question} (followup {n})"));
        assert_eq!(last["answer"]["payload"], *payload);
        assert!(last.to_string().len() < 300_000);
    }
    let history = s.value(Request::History { id: ids[4] });
    assert!(history["truncated"]["events"].as_u64().unwrap() > 0);
    assert!(
        history["events"]
            .as_array()
            .unwrap()
            .contains(&last["answer"])
    );
    assert!(history.to_string().len() < 385_000);
}
