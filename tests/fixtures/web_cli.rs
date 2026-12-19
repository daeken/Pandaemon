use super::*;
use serde_json::json;
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpStream},
};

struct Web {
    child: Child,
    _stdout: BufReader<std::process::ChildStdout>,
    address: SocketAddrV4,
    token: String,
}

impl Drop for Web {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Web {
    fn launch(h: &Harness) -> Self {
        let mut child = h
            .cli(Path::new(PANDA))
            .arg("web")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut web = Self {
            child,
            _stdout: stdout,
            address: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
            token: String::new(),
        };
        let mut url = String::new();
        web._stdout.read_line(&mut url).unwrap();
        let (host, token) = url
            .trim_end()
            .strip_prefix("http://")
            .unwrap()
            .split_once("/#token=")
            .unwrap();
        web.address = host.parse().unwrap();
        assert_eq!(*web.address.ip(), Ipv4Addr::LOCALHOST);
        assert_ne!(web.address.port(), 0);
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
        web.token = token.into();
        web
    }

    fn raw(&self, request: &str) -> HttpResponse {
        let mut stream =
            TcpStream::connect_timeout(&self.address.into(), Duration::from_secs(3)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(17)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut stream = BufReader::new(stream);
        let mut line = String::new();
        stream.read_line(&mut line).unwrap();
        assert!(line.starts_with("HTTP/1.1 "), "{line:?}");
        let status: u16 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
        let mut headers = HashMap::new();
        loop {
            line.clear();
            assert_ne!(stream.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            let (key, value) = line.trim_end().split_once(": ").unwrap();
            assert!(
                headers
                    .insert(key.to_ascii_lowercase(), value.to_owned())
                    .is_none()
            );
        }
        let mut body = vec![0; headers["content-length"].parse().unwrap()];
        stream.read_exact(&mut body).unwrap();
        assert_eq!(headers["connection"], "close");
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(headers["x-content-type-options"], "nosniff");
        assert_eq!(headers["referrer-policy"], "no-referrer");
        assert!(!headers.keys().any(|k| k.starts_with("access-control-")));
        assert!(!headers.contains_key("set-cookie"));
        let csp = &headers["content-security-policy"];
        for directive in [
            "default-src 'none'",
            "script-src 'self'",
            "style-src 'self'",
            "connect-src 'self'",
            "frame-ancestors 'none'",
        ] {
            assert!(csp.split("; ").any(|d| d == directive), "{csp}");
        }
        assert!(!csp.contains("unsafe-"));
        assert!(!String::from_utf8_lossy(&body).contains(&self.token));
        HttpResponse {
            status,
            headers,
            body,
        }
    }

    fn host(&self) -> String {
        format!("Host: {}\r\n", self.address)
    }

    fn origin(&self) -> String {
        format!("Origin: http://{}\r\n", self.address)
    }

    fn auth(&self) -> String {
        format!("Authorization: Bearer {}\r\n", self.token)
    }

    fn req(&self, method: &str, uri: &str, headers: &str, body: &str) -> HttpResponse {
        self.raw(&format!("{method} {uri} HTTP/1.1\r\n{headers}\r\n{body}"))
    }

    fn get(&self, uri: &str) -> HttpResponse {
        self.req("GET", uri, &format!("{}{}", self.host(), self.auth()), "")
    }

    fn write(&self, method: &str, uri: &str, body: &str) -> HttpResponse {
        let headers = format!(
            "{}{}{}Content-Type: application/json\r\nContent-Length: {}\r\n",
            self.host(),
            self.origin(),
            self.auth(),
            body.len()
        );
        self.req(method, uri, &headers, body)
    }
}

struct HttpResponse {
    status: u16,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn json(self, status: u16) -> Value {
        assert_eq!(
            self.status,
            status,
            "{}",
            String::from_utf8_lossy(&self.body)
        );
        assert_eq!(self.headers["content-type"], "application/json");
        serde_json::from_slice(&self.body).unwrap()
    }

    fn error(self, status: u16) {
        let value = self.json(status);
        assert!(value["error"].is_string());
        assert_eq!(value.as_object().unwrap().len(), 1);
    }
}

#[test]
fn web_card_actions_are_versioned_and_never_dispatch_on_move() {
    let h = Harness::new(350);
    h.confirmed(&h.server, "web-action-fixture");
    let project = h.ok(&[
        "project",
        "create",
        "--title",
        "Stationery",
        "--actor",
        "Fixture",
    ]);
    let web = Web::launch(&h);
    let add = json!({"parent":project["id"],"title":"Design a calendar","actor":"Fixture","column":"ideas"});
    let id = web.write("POST", "/api/cards", &add.to_string()).json(201)["id"]
        .as_i64()
        .unwrap();
    let work = format!("/api/cards/{id}/work");
    let path = format!("/api/cards/{id}/move");
    let movement = json!({"revision":1,"actor":"Fixture","column":"backlog"}).to_string();
    let moved = web.write("POST", &path, &movement).json(200);
    assert_eq!(moved["card"]["revision"], 2);
    assert_eq!(moved["attempt"], Value::Null);
    web.write("POST", &path, &movement).error(409);
    for payload in [
        json!({"revision":2,"actor":"Fixture"}),
        json!({"revision":2,"actor":"Fixture","allow_paused":true,"action":"finish"}),
    ] {
        web.write("POST", &work, &payload.to_string()).error(400);
    }
    let denied = json!({"revision":2,"actor":"Fixture","allow_paused":false});
    web.write("POST", &work, &denied.to_string()).error(409);
    assert_eq!(web.get(&work).json(200), moved);
}

#[test]
fn web_real_board_and_history_match_cli_with_revision_safe_mutations() {
    let h = Harness::new(350);
    h.confirmed(&h.server, "web-isolated-fixture");
    h.edit("Isolated board", true, "Fixture");
    let web = Web::launch(&h);
    assert_eq!(web.get("/api/board").json(200), h.ok(&["board"]));
    let add = json!({"parent":1,"title":"New 🐼","actor":"Web writer","column":"ideas","description":"draft\n<title>","acceptance_checks":["second"," first ","second"]});
    let receipt = web.write("POST", "/api/cards", &add.to_string()).json(201);
    let id = receipt["id"].as_i64().unwrap();
    assert_eq!(receipt, json!({"id":id,"revision":1}));
    let path = format!("/api/cards/{id}");
    let history_path = format!("/api/history/{id}");
    let history = || web.get(&history_path).json(200);
    let content = |s: &str, checks: &[&str]| json!({"description":s,"acceptance_checks":checks});
    assert_eq!(
        history()["card"]["ordinary_content"],
        content("draft\n<title>", &["second", " first ", "second"])
    );
    let patch = json!({"expected_revision":1,"actor":"Editor","title":"Updated","description":""});
    assert_eq!(
        web.write("PATCH", &path, &patch.to_string()).json(200),
        json!({"id":id,"revision":2})
    );
    assert_eq!(
        history()["card"]["ordinary_content"],
        content("", &["second", " first ", "second"])
    );
    let before = history();
    assert_eq!(before["card"]["title"], "Updated");
    let stale = json!({"expected_revision":1,"actor":"Stale","title":"Must not persist","acceptance_checks":[]});
    web.write("PATCH", &path, &stale.to_string()).error(409);
    assert_eq!(before, history());
    let patch = json!({"expected_revision":2,"actor":"Editor","description":"preserve me"});
    web.write("PATCH", &path, &patch.to_string()).json(200);
    let patch = json!({"expected_revision":3,"actor":"Editor","acceptance_checks":[]});
    web.write("PATCH", &path, &patch.to_string()).json(200);
    assert_eq!(
        history()["card"]["ordinary_content"],
        content("preserve me", &[])
    );
    assert_eq!(history(), h.ok(&["history", &id.to_string()]));
    assert_eq!(web.get("/api/board").json(200), h.ok(&["board"]));
    web.get("/api/history/9999999").error(404);
}

#[test]
fn web_chat_scope_and_review_round_trip_without_provider() {
    use pandaemon::{local, protocol::Request};
    let h = Harness::new(350);
    h.confirmed(&h.server, "web-chat-fixture");
    let web = Web::launch(&h);
    let workspace = "/api/chat/0";
    let confirm = "/api/chat/0/confirm";
    web.req("GET", workspace, &web.host(), "").error(401);
    web.get("/api/chat/00").error(404);
    web.get("/api/chat/-1").error(404);
    web.get(confirm).error(405);
    let first = web.get(workspace).json(200);
    assert_eq!(first["scope"], 0);
    assert_eq!(first["version"], 0);
    assert_eq!(first["messages"], json!([]));
    for malformed in [
        json!({"version":0,"message":" "}),
        json!({"version":0,"message":"x","scope":1}),
        json!({"version":0,"message":"x","op":"append"}),
    ] {
        web.write("POST", workspace, &malformed.to_string())
            .error(400);
    }
    // Seed a provider result on the local single writer, not via HTTP.
    let stored = local::board(h.home(), Request::Agent(json!({
        "op":"board-chat-v1", "scope":0, "action":"append", "version":0,
        "user":"Start a project", "assistant":"Please review this suggestion.",
        "proposal":{"kind":"project", "title":"Synthetic garden", "description":"", "acceptance_checks":[]}
    }))).unwrap();
    assert_eq!(web.get(workspace).json(200), stored);
    assert_eq!(web.get("/api/chat/1").json(200)["messages"], json!([]));
    web.write("POST", workspace, r#"{"version":0,"message":"stale"}"#)
        .error(409);
    web.write(
        "POST",
        confirm,
        r#"{"version":1,"actor":"Fixture","title":"different"}"#,
    )
    .error(400);
    let approved = web
        .write("POST", confirm, r#"{"version":1,"actor":"Fixture"}"#)
        .json(200);
    assert_eq!(approved["created_id"], 2);
    assert_eq!(web.get(workspace).json(200), approved);
    let board = web.get("/api/board").json(200);
    assert_eq!(board["cards"][1]["title"], "Synthetic garden");
    assert_eq!(board["cards"][1]["paused"], true);
    assert_eq!(board["cards"][1]["parent_id"], Value::Null);
}

#[test]
fn web_bearer_is_listener_scoped_and_history_is_not_public() {
    let h = Harness::new(350);
    h.confirmed(&h.server, "web-session-fixture");
    h.edit("Disposable boundary board", true, "Fixture");
    let first = Web::launch(&h);
    let second = Web::launch(&h);
    assert_ne!(first.address, second.address);
    assert!(first.token != second.token, "web listeners reused a bearer");
    let deployments = h.status()["deployments"].clone();

    let added = first
        .write(
            "POST",
            "/api/cards",
            &json!({"parent":1,"column":"backlog","title":"Synthetic past title","actor":"Fixture"})
                .to_string(),
        )
        .json(201);
    let id = added["id"].as_i64().unwrap().to_string();
    let history_path = format!("/api/history/{id}");
    let patch_path = format!("/api/cards/{id}");
    let patch =
        json!({"expected_revision":1,"title":"Synthetic current title","actor":"Second tab"});
    let body = patch.to_string();
    let snapshot = first.get("/api/board").json(200);
    let original_history = first.get(&history_path).json(200);

    for (listener, foreign) in [(&first, &second), (&second, &first)] {
        let host = listener.host();
        let origin = listener.origin();
        for auth in [String::new(), foreign.auth()] {
            for path in ["/api/board", &history_path] {
                let rejected = listener.req("GET", path, &format!("{host}{auth}"), "");
                assert_eq!(rejected.headers["www-authenticate"], "Bearer");
                rejected.error(401);
            }
            listener
                .req(
                    "PATCH",
                    &patch_path,
                    &format!("{host}{origin}{auth}Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()),
                    &body,
                )
                .error(401);
        }
        let permit = format!("{host}{origin}{}", listener.auth());
        for (wrong_method, path, allowed) in [
            ("HEAD", "/", "GET"),
            ("POST", "/api/board", "GET"),
            ("PATCH", &history_path, "GET"),
            ("GET", "/api/cards", "POST"),
            ("DELETE", &patch_path, "PATCH"),
        ] {
            let rejected = listener.req(wrong_method, path, &permit, "");
            assert_eq!(rejected.headers["allow"], allowed);
            rejected.error(405);
        }
        assert_eq!(listener.get("/api/board").json(200), snapshot);
        assert_eq!(listener.get(&history_path).json(200), original_history);
    }

    assert_eq!(
        second.write("PATCH", &patch_path, &body).json(200)["revision"],
        2
    );
    drop(second);
    let history = first.get(&history_path).json(200);
    assert_eq!(history, h.ok(&["history", &id]));
    assert_eq!(history["card"]["title"], "Synthetic current title");
    assert_eq!(history["card"]["column"], "Backlog");
    assert_eq!(history["card"]["pause"], original_history["card"]["pause"]);
    assert!(
        history["revisions"]
            .to_string()
            .contains("Synthetic past title")
    );
    for key in ["events", "attempts", "products"] {
        assert_eq!(
            history[key],
            json!([]),
            "unexpected {key} in the disposable card history"
        );
    }
    assert_eq!(h.status()["deployments"], deployments);
}

const SPEC_OPERATIONS: &str = "/api/spec-operations";

fn supplied_spec() -> Value {
    let reference = json!({"source":"fixture-spec", "digest":"a".repeat(64)});
    json!({
        "actor":"Fixture author", "project_id":1, "kind":"InitialBoard",
        "spec":{
            "reference":reference,
            "requirements":[["example",{
                "kind":"Leaf", "parent":null, "title":"Synthetic spec requirement",
                "content":{"description":"fixture only", "acceptance_checks":["reviewed"]},
            }]],
        },
        "observations":{
            "spec":reference,
            "repo":{"repository":"synthetic-repository-not-on-disk", "commit":"b".repeat(40)},
            "requirements":{"example":{"coverage":"Partial", "evidence":[{
                "link":{"File":{"path":"missing-fixture.rs","lines":[1,2]}}, "note":"supplied only",
            }]}},
        },
    })
}

#[test]
fn web_spec_review_round_trip_requires_explicit_approval() {
    let h = Harness::new(350);
    h.confirmed(&h.server, "web-spec-isolated-fixture");
    h.edit("Isolated spec project", true, "Fixture");
    let web = Web::launch(&h);
    let mut input = supplied_spec();
    let prepared = web
        .write("POST", SPEC_OPERATIONS, &input.to_string())
        .json(201);
    let id = prepared["operation"]["card"]["id"].as_i64().unwrap();
    let token = &prepared["review_token"];
    assert_eq!(prepared["ok"], true);
    assert_eq!(prepared.as_object().unwrap().len(), 4);
    assert_eq!(prepared["repository_evidence"], "supplied_unverified");
    assert_eq!(prepared["operation"]["card"]["column"], "Ideas");
    assert_eq!(prepared["operation"]["card"]["pause"], "Paused");
    assert_eq!(prepared["operation"]["kind"], "InitialBoard");
    assert!(prepared["operation"]["approval"].is_null());
    let path = format!("{SPEC_OPERATIONS}/{id}");
    let approve_path = format!("{path}/approve");
    assert_eq!(web.get(&path).json(200), prepared);
    let mut incorrect = token.clone();
    incorrect["repo"]["commit"] = json!("c".repeat(40));
    let rejected = web.write(
        "POST",
        &approve_path,
        &json!({"actor":"Fixture reviewer", "review_token":incorrect}).to_string(),
    );
    rejected.error(409);
    assert_eq!(web.get(&path).json(200), prepared);
    assert!(
        !h.ok(&["board"])["cards"]
            .as_array()
            .unwrap()
            .iter()
            .any(|card| { card["title"] == "Synthetic spec requirement" })
    );

    let approval_body = json!({"actor":"Fixture reviewer", "review_token":token}).to_string();
    let receipt = web.write("POST", &approve_path, &approval_body).json(200);
    let applied_id = receipt["approval"]["created"]["example"].as_i64().unwrap();
    assert_eq!(receipt["ok"], true);
    assert_eq!(receipt.as_object().unwrap().len(), 3);
    assert_eq!(receipt["repository_evidence"], "supplied_unverified");
    assert_eq!(receipt["approval"]["review"], *token);
    assert_eq!(
        receipt["approval"]["attribution"]["actor"],
        "Fixture reviewer"
    );
    let history = web.get(&format!("/api/history/{applied_id}")).json(200);
    assert_eq!(history["card"]["title"], "Synthetic spec requirement");
    assert_eq!(history["card"]["column"], "Ideas");
    let read = web.get(&path).json(200);
    assert_eq!(read["operation"]["approval"], receipt["approval"]);
    assert_eq!(read["review_token"], *token);
    assert_eq!(
        web.write("POST", &approve_path, &approval_body).json(200),
        receipt
    );

    input["kind"] = json!("UpdateFromSpec");
    input["spec"]["reference"]["digest"] = json!("d".repeat(64));
    input["observations"]["spec"] = input["spec"]["reference"].clone();
    input["spec"]["requirements"][0][1]["title"] = json!("Updated synthetic requirement");
    let updated = web
        .write("POST", SPEC_OPERATIONS, &input.to_string())
        .json(201);
    assert_eq!(updated["operation"]["kind"], "UpdateFromSpec");
    assert!(updated["operation"]["approval"].is_null());
    let history_after_update = web.get(&format!("/api/history/{applied_id}")).json(200);
    assert_eq!(history_after_update, history);

    let update_id = updated["operation"]["card"]["id"].as_i64().unwrap();
    h.edit("Project changed after review", true, "Fixture");
    let rejected = web.write(
        "POST",
        &format!("{SPEC_OPERATIONS}/{update_id}/approve"),
        &json!({"actor":"Fixture reviewer", "review_token":updated["review_token"]}).to_string(),
    );
    rejected.error(409);
    assert_eq!(
        web.get(&format!("{SPEC_OPERATIONS}/{update_id}")).json(200),
        updated
    );
    assert_eq!(
        web.get(&format!("/api/history/{applied_id}")).json(200),
        history
    );
}

#[test]
fn web_spec_routes_reject_untrusted_methods_credentials_and_payloads() {
    let h = Harness::new(350);
    let web = Web::launch(&h);
    let read_path = "/api/spec-operations/1";
    let approve_path = "/api/spec-operations/1/approve";
    let host = web.host();
    let auth = web.auth();
    let permit = format!("{host}{auth}{}", web.origin());
    for (method, path, wrong_method) in [
        ("POST", SPEC_OPERATIONS, "GET"),
        ("GET", read_path, "POST"),
        ("POST", approve_path, "PATCH"),
    ] {
        web.req(method, path, &host, "").error(401);
        web.req(method, path, &auth, "").error(403);
        web.req(
            method,
            path,
            &format!("{host}{auth}Origin: https://wrong.invalid\r\n"),
            "",
        )
        .error(403);
        let wrong = web.req(wrong_method, path, &permit, "");
        assert_eq!(wrong.headers["allow"], method);
        wrong.error(405);
    }
    for path in [
        "/api/spec-operations/0",
        "/api/spec-operations/01/approve",
        "/api/spec-operations/1/approve/",
        "/api/spec-operations/1/execute",
        "/api/spec-operations/9223372036854775808",
        "/api/spec-operations/../approve",
    ] {
        web.get(path).error(404);
    }
    for path in [SPEC_OPERATIONS, approve_path] {
        web.req("POST", path, &format!("{host}{auth}"), "")
            .error(403);
        web.req("POST", path, &permit, "").error(415);
        web.req(
            "POST",
            path,
            &format!("{permit}Content-Type: application/json\r\n"),
            "",
        )
        .error(411);
    }
    web.req(
        "GET",
        read_path,
        &format!("{permit}Content-Length: 2\r\n"),
        "{}",
    )
    .error(400);
    let input = supplied_spec();
    for field in ["op", "session", "operation_id", "path", "approve"] {
        let mut bad = input.clone();
        bad[field] = json!("not allowed");
        web.write("POST", SPEC_OPERATIONS, &bad.to_string())
            .error(400);
    }
    for (field, value) in [
        ("kind", json!("Execute")),
        ("actor", json!("  ")),
        ("project_id", json!(0)),
        ("spec", json!("some/file")),
        ("observations", Value::Null),
    ] {
        let mut bad = input.clone();
        bad[field] = value;
        web.write("POST", SPEC_OPERATIONS, &bad.to_string())
            .error(400);
    }
    let duplicate = format!(r#"{{"actor":"duplicate",{}"#, &input.to_string()[1..]);
    web.write("POST", SPEC_OPERATIONS, &duplicate).error(400);
    let mut large = input;
    large["spec"]["requirements"][0][1]["content"]["description"] = json!("x".repeat(128_000));
    web.write("POST", SPEC_OPERATIONS, &large.to_string())
        .error(413);
    for body in [
        r#"{"actor":"Fixture"}"#,
        r#"{"review_token":null,"actor":"Fixture"}"#,
        r#"{"review_token":"wrong-type","actor":"Fixture"}"#,
        r#"{"review_token":{"operation_id":1,"operation_revision":1,"spec":{"source":"s","digest":"d","path":"not allowed"},"repo":{"repository":"r","commit":"c"}},"actor":"Fixture"}"#,
        r#"{"review_token":{"operation_id":2,"operation_revision":1,"spec":{"source":"s","digest":"d"},"repo":{"repository":"r","commit":"c"}},"actor":"Fixture"}"#,
        r#"{"review_token":{"operation_id":1,"operation_revision":1,"spec":{"source":"s","digest":"d"},"repo":{"repository":"r","commit":"c"}},"actor":"Fixture","session":"untrusted"}"#,
    ] {
        web.write("POST", approve_path, body).error(400);
    }
}

#[test]
fn web_http_safeguards_and_route_allowlist() {
    // No admitted server needed for negative probes or static assets.
    let h = Harness::new(350);
    let web = Web::launch(&h);
    let other = Web::launch(&h);
    assert_ne!(web.token, other.token);
    assert_ne!(web.address, other.address);
    let host = web.host();
    let auth = web.auth();
    let origin = web.origin();
    let permit = format!("{host}{auth}{origin}");
    for (path, mime) in [
        ("/", "text/html"),
        ("/app.js", "text/javascript"),
        ("/style.css", "text/css"),
    ] {
        let r = web.req("GET", path, &host, "");
        assert_eq!(r.status, 200);
        assert_eq!(r.headers["content-type"], format!("{mime}; charset=utf-8"));
        assert!(!r.body.is_empty());
    }
    web.req("GET", "/", "", "").error(403);
    web.req("GET", "/", "Host: localhost\r\n", "").error(403);
    web.req(
        "GET",
        "/",
        &format!("Host: localhost:{}\r\n", web.address.port()),
        "",
    )
    .error(403);
    web.req("GET", "/", &format!("{host}hOSt: {}\r\n", web.address), "")
        .error(400);
    web.req("GET", "/api/board", &host, "").error(401);
    web.req("GET", "/api/board", &format!("{host}{}", other.auth()), "")
        .error(401);
    web.req("GET", "/api/board", &format!("{permit}{auth}"), "")
        .error(400);
    for wrong in [
        "null".to_owned(),
        "https://example.invalid".to_owned(),
        format!("http://{}/", web.address),
        format!("http://localhost:{}", web.address.port()),
    ] {
        web.req(
            "GET",
            "/api/board",
            &format!("{host}{auth}Origin: {wrong}\r\n"),
            "",
        )
        .error(403);
    }
    web.req("POST", "/api/cards", &format!("{host}{auth}"), "")
        .error(403);
    web.req("GET", "/api/board", &format!("{permit}{origin}"), "")
        .error(400);
    let options = web.req("OPTIONS", "/api/cards", &permit, "");
    assert_eq!(options.headers["allow"], "POST");
    options.error(405);
    for path in [
        "/api/exec",
        "/api/deploy",
        "/api/agent",
        "/api/providers",
        "/api/history/1/x",
        "/api/cards/00",
        "/web/index.html",
    ] {
        web.get(path).error(404);
    }
    for path in [
        "/api/board?token=no",
        "/%61pi/board",
        "//test/api/board",
        "http://localhost/api/board",
    ] {
        web.get(path).error(400);
    }
    for extra in [
        "Transfer-Encoding: chunked\r\n",
        "Expect: 100-continue\r\n",
        "Upgrade: websocket\r\n",
        "Content-Length: 0\r\ncontent-length: 0\r\n",
        "Content-Length: +0\r\n",
        "Content-Length: 0,0\r\n",
        " Content-Length: 0\r\n",
        "Content-Length : 0\r\n",
        "X-Mixed: value\nX-New: value\r\n",
    ] {
        web.req("GET", "/api/board", &format!("{permit}{extra}"), "")
            .error(400);
    }
    web.req(
        "GET",
        "/api/board",
        &format!("{permit}Content-Length: 1\r\n"),
        "x",
    )
    .error(400);
    // Fill the entire header budget without a terminator. No extra bytes
    // remain unread in the TCP receive queue while the error is sent.
    let prefix = format!("GET /api/board HTTP/1.1\r\n{permit}X-Large: ");
    web.raw(&format!("{prefix}{}", "a".repeat(16 * 1024 - prefix.len())))
        .error(431);
    web.req(
        "POST",
        "/api/cards",
        &format!("{permit}Content-Type: text/plain\r\nContent-Length: 2\r\n"),
        "{}",
    )
    .error(415);
    web.req(
        "POST",
        "/api/cards",
        &format!("{permit}Content-Type: application/json\r\n"),
        "",
    )
    .error(411);
    web.req(
        "POST",
        "/api/cards",
        &format!("{permit}Content-Type: application/json\r\nContent-Length: 300000\r\n"),
        "",
    )
    .error(413);
    for body in [
        r#"{"parent":1,"title":"t","actor":"a","column":"done"}"#,
        r#"{"parent":1,"title":"t","actor":"a","column":"ideas","op":"execute"}"#,
        r#"{"parent":1,"title":"t","actor":"a","column":"ideas","description":null}"#,
        r#"{"parent":1,"title":"t","title":"other","actor":"a","column":"ideas"}"#,
        r#"[1,"t","ideas","a"]"#,
        r#"{"parent":1,"title":"t","actor":"a","column":"ideas"}{}"#,
    ] {
        web.write("POST", "/api/cards", body).error(400);
    }
    for body in [
        r#"{"expected_revision":1,"actor":"a","pause":"active"}"#,
        r#"{"expected_revision":1,"actor":"a","column":"done"}"#,
        r#"{"expected_revision":1,"actor":"a","acceptance_checks":[true]}"#,
    ] {
        web.write("PATCH", "/api/cards/1", body).error(400);
    }
    let too_large = json!({"expected_revision":1,"actor":"a","description":"x".repeat(128_000)});
    web.write("PATCH", "/api/cards/1", &too_large.to_string())
        .error(413);
    web.get("/api/board").error(503);
    web.req(
        "POST",
        "/api/cards",
        &format!("{permit}Content-Type: application/json\r\nContent-Length: 2\r\n"),
        "{",
    )
    .error(408);
}
