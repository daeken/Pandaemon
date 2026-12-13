//! Process-level bootstrap and attempt-fencing exercises with no provider calls.
#![cfg(unix)]
use pandaemon::protocol::{Reply, Request};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};
use tempfile::TempDir;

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
    fn spawn(dir: &TempDir, generation: u64) -> (Child, ChildStdin, BufReader<ChildStdout>) {
        let mut child = Command::new(SERVER)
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
        let dir = tempfile::tempdir().unwrap();
        let (child, input, output) = Self::spawn(&dir, 1);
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
        let (child, input, output) = Self::spawn(&self.dir, 2);
        self.child = child;
        self.input = input;
        self.output = output;
        assert!(matches!(self.exchange(Request::Admit), Reply::Ok));
    }
    fn exchange(&mut self, request: Request) -> Reply {
        serde_json::to_writer(&mut self.input, &request).unwrap();
        self.input.write_all(b"\n").unwrap();
        self.input.flush().unwrap();
        let mut line = String::new();
        assert_ne!(
            self.output.read_line(&mut line).unwrap(),
            0,
            "server exited unexpectedly"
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
fn reusable_feature_expands_at_review_and_keeps_exact_inputs() {
    let mut s = Server::new();
    bootstrap(&mut s);
    let request = json!({"op":"feature","id":"reconcile","title":"Explain waiting operations","actor":"Sera","release":true});
    let seed = s.agent(request.clone());
    let plan = seed["planning"].as_i64().unwrap();
    let other = s
        .agent(json!({"op":"feature","id":"alerts","title":"Surface lease expiry","actor":"Sera"}));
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
    let planned = s.deliver(session(&assignment), json!({"summary":"testable plan"}));
    let initial = created(&planned);
    assert_eq!(initial.len(), 2);
    assert!(s.claim(initial[1]).is_null());
    let draft = deliver_simple(&mut s, initial[0], &[&planned], json!({"summary":"draft"}));
    let review = deliver_simple(
        &mut s,
        initial[1],
        &[&draft],
        json!({"summary":"missing case","verdict":"changes_requested"}),
    );
    assert_eq!(review["name"], "review");
    let followup = created(&review);
    assert_eq!(followup.len(), 2);
    assert_eq!(s.card(followup[0])["kind"], "revision");
    assert!(s.claim(followup[1]).is_null());
    let revision = deliver_simple(
        &mut s,
        followup[0],
        &[&review, &draft],
        json!({"summary":"complete replacement"}),
    );
    s.restart();
    let yes = deliver_simple(
        &mut s,
        followup[1],
        &[&review, &revision],
        json!({"summary":"accepted","verdict":"approved"}),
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
        &[&revision, &yes],
        json!({"summary":"changed","commit":COMMIT}),
    );
    let integration = deliver_simple(
        &mut s,
        steps[1],
        &[&implementation, &yes],
        json!({"summary":"combined","commit":COMMIT}),
    );
    let verification = deliver_simple(
        &mut s,
        steps[2],
        &[&integration, &revision, &yes],
        json!({"summary":"checked","verdict":"passed","commit":COMMIT}),
    );
    assert_inputs(&s.claim(steps[3]), &[&integration, &verification]);
    assert_eq!(s.agent(request), seed);

    // A separate feature may pass the first review and stop after verification.
    let plan = deliver_simple(
        &mut s,
        other["planning"].as_i64().unwrap(),
        &[],
        json!({"summary":"second plan"}),
    );
    let ids = created(&plan);
    let spec = deliver_simple(
        &mut s,
        ids[0],
        &[&plan],
        json!({"summary":"second specification"}),
    );
    let yes = deliver_simple(
        &mut s,
        ids[1],
        &[&spec],
        json!({"summary":"approved directly","verdict":"approved"}),
    );
    let steps = created(&yes);
    assert_eq!(steps.len(), 3);
    assert_inputs(&s.claim(steps[0]), &[&spec, &yes]);
}
