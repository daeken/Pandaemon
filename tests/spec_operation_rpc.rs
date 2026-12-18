//! Exercise the production request loop and durable local board in a disposable directory.
use pandaemon::protocol::{Reply, Request};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

const PREPARE: &str = "spec-operation-prepare-v1";
const READ: &str = "spec-operation-read-v1";
const APPROVE: &str = "spec-operation-approve-v1";
const SUPPLIED: &str = "supplied_unverified";

struct Server {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Server {
    fn start(path: &Path, generation: &str) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_panda-server"))
            .current_dir(path)
            .env_clear()
            .env("HOME", path)
            .env("TMPDIR", path)
            .args(["--generation", generation])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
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

    fn reply(&mut self) -> Reply {
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        assert!(!line.is_empty() && line.len() < 900_010);
        serde_json::from_str(&line).unwrap()
    }

    fn request(&mut self, request: Request) -> Reply {
        serde_json::to_writer(&mut self.input, &request).unwrap();
        writeln!(self.input).unwrap();
        self.reply()
    }

    fn value(&mut self, request: Request) -> Value {
        match self.request(request) {
            Reply::Card(value) => value,
            reply => panic!("expected a card reply, got {reply:?}"),
        }
    }

    fn agent(&mut self, payload: Value) -> Value {
        self.value(Request::Agent(payload))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn proposal(kind: &str, digest: &str, title: &str) -> Value {
    let spec = json!({"source":"sample/spec.md","digest":digest});
    json!({
        "op":PREPARE,"actor":"Reviewer","project_id":1,"kind":kind,
        "spec":{"reference":spec,"requirements":[
            ["scope",{"kind":"Scope","parent":null,"title":"Scope","content":{"description":"", "acceptance_checks":[]}}],
            ["req",{"kind":"Leaf","parent":"scope","title":title,"content":{"description":"Description","acceptance_checks":["Check"]}}]
        ]},
        "observations":{"spec":spec,"repo":{"repository":"not-a-real-repo","commit":"not-a-real-commit"},
            "requirements":{"req":{"coverage":"Present","evidence":[{"link":{"File":{"path":"not-present.txt","lines":[1,2]}},"note":"Caller claim only"}]}}
        }
    })
}

fn operation_id(reply: &Value) -> i64 {
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["repository_evidence"], SUPPLIED);
    reply["operation"]["card"]["id"].as_i64().unwrap()
}

fn assert_summary(server: &mut Server, id: i64, kind: &str, approved: bool) {
    let board = server.value(Request::Board);
    let listed = board["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["id"] == id)
        .unwrap();
    let history = server.value(Request::History { id });
    for card in [listed, &history["card"]] {
        assert_eq!(
            card["spec_operation"],
            json!({"kind":kind,"approved":approved,"repository_evidence":SUPPLIED})
        );
        assert_eq!(card["column"], "Ideas");
        assert_eq!(card["paused"], true);
    }
}

#[test]
fn prepare_review_apply_reopen_and_update_using_actual_protocol() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = Server::start(dir.path(), "1");
    let prepare = proposal("InitialBoard", "v1", "Old title");
    assert_eq!(
        server.agent(prepare.clone())["error"]["code"],
        "not_admitted"
    );
    assert!(matches!(server.request(Request::Admit), Reply::Ok));
    let initial = server.agent(prepare);
    let id = operation_id(&initial);
    assert_eq!(server.value(Request::Board)["total_cards"], 2);
    assert_summary(&mut server, id, "InitialBoard", false);

    let mut approval = json!({"op":APPROVE,"operation_id":id,"review_token":initial["review_token"],"actor":"Human"});
    let mut forged = approval.clone();
    forged["review_token"]["repo"]["commit"] = json!("different");
    assert_eq!(server.agent(forged)["error"]["code"], "review_mismatch");
    let mut capability = approval.clone();
    capability["session"] = Value::Null;
    assert_eq!(server.agent(capability)["error"]["code"], "invalid_request");
    assert_eq!(server.value(Request::Board)["total_cards"], 2);

    drop(server);
    let mut server = Server::start(dir.path(), "2");
    assert!(matches!(server.request(Request::Admit), Reply::Ok));
    assert_eq!(server.agent(json!({"op":READ,"operation_id":id})), initial);
    let receipt = server.agent(approval.clone());
    assert_eq!(receipt["ok"], true, "{receipt}");
    assert_eq!(receipt["repository_evidence"], SUPPLIED);
    assert_eq!(receipt["approval"]["attribution"]["actor"], "Human");
    let leaf_id = receipt["approval"]["created"]["req"].as_i64().unwrap();
    let scope_id = receipt["approval"]["created"]["scope"].as_i64().unwrap();
    let leaf = server.value(Request::History { id: leaf_id });
    assert_eq!(leaf["card"]["parent_id"], scope_id);
    assert!(leaf["card"].get("spec_operation").is_none());
    assert_eq!(leaf["card"]["column"], "Ideas");
    assert_summary(&mut server, id, "InitialBoard", true);
    approval["actor"] = json!("Second reviewer");
    assert_eq!(server.agent(approval), receipt);

    let update = server.agent(proposal("UpdateFromSpec", "v2", "New title"));
    let update_id = operation_id(&update);
    assert_summary(&mut server, update_id, "UpdateFromSpec", false);
    assert_eq!(
        server.value(Request::History { id: leaf_id })["card"]["title"],
        "Old title"
    );
    let other = server.agent(proposal("UpdateFromSpec", "v3", "Other title"));
    let other_id = operation_id(&other);
    let receipt = server.agent(json!({"op":APPROVE,"operation_id":update_id,"review_token":update["review_token"],"actor":"Human"}));
    assert_eq!(receipt["approval"]["updated"]["req"], leaf_id, "{receipt}");
    assert_summary(&mut server, update_id, "UpdateFromSpec", true);
    let stale = server.agent(json!({"op":APPROVE,"operation_id":other_id,"review_token":other["review_token"],"actor":"Human"}));
    assert_eq!(stale["error"]["code"], "stale_review");
    assert_eq!(
        server.value(Request::History { id: leaf_id })["card"]["title"],
        "New title"
    );
}

#[test]
fn project_create_rpc_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = Server::start(dir.path(), "1");
    let create =
        json!({"op":"project-create-v1","title":"Fixture root","actor":"Fixture operator"});
    let before = server.value(Request::Show);
    let request = |v: &Value| Request::Agent(v.clone());
    let rejected = |server: &mut Server, v: &Value| match server.request(request(v)) {
        Reply::Error(error) => error,
        other => panic!("expected rejection: {other:?}"),
    };
    assert!(rejected(&mut server, &create).contains("not admitting"));
    assert!(matches!(server.request(Request::Admit), Reply::Ok));
    for token in [Value::Null, json!("fixture-session"), json!(false)] {
        let mut payload = create.clone();
        payload["session"] = token;
        assert!(rejected(&mut server, &payload).contains("operator request"));
    }
    for (field, value) in [
        ("title", json!(" ")),
        ("actor", json!("")),
        ("parent_id", json!(1)),
        ("pause", json!("Normal")),
        ("op", json!("project-create-v2")),
    ] {
        let mut payload = create.clone();
        payload[field] = value;
        rejected(&mut server, &payload);
    }
    assert_eq!(server.value(Request::Show), before);
    assert_eq!(server.value(Request::Board)["total_cards"], 1);
}

#[test]
fn invalid_or_oversized_requests_fail_closed_and_preserve_legacy_reads() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = Server::start(dir.path(), "1");
    assert!(matches!(server.request(Request::Admit), Reply::Ok));
    for key in ["session", "verified", "path"] {
        let mut request = proposal("InitialBoard", "v1", "Untouched");
        request[key] = json!(true);
        assert_eq!(server.agent(request)["error"]["code"], "invalid_request");
    }
    assert_eq!(
        server.agent(json!({"op":READ,"operation_id":1}))["error"]["code"],
        "not_found"
    );
    let large = proposal("InitialBoard", "v1", &"X".repeat(128_000));
    assert_eq!(server.agent(large)["error"]["code"], "request_too_large");
    server.input.write_all(&vec![b'x'; 1_048_577]).unwrap();
    writeln!(server.input).unwrap();
    assert!(matches!(server.reply(), Reply::Error(error) if error.contains("size limit")));
    let board = server.value(Request::Board);
    assert_eq!(board["total_cards"], 1);
    assert!(board["cards"][0].get("spec_operation").is_none());
    assert!(matches!(server.request(Request::Show), Reply::Card(_)));
}
