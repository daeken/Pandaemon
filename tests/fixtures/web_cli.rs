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
