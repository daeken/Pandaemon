//! Private, one-request-per-connection HTTP/1.1 subset for the embedded board UI.
use super::spec_wire::{APPROVE, MAX_INPUT_BYTES, PREPARE, READ, SUPPLIED, exact_token};
use super::web_auth::{self, Hosted};
use anyhow::{Context, Result, anyhow};
use panda_board::{
    spec_cards::SpecOperationKind,
    spec_proposal::{Observations, SpecSnapshot},
};
use pandaemon::{local, protocol::Request};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Deserializer, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

const INDEX: &[u8] = include_bytes!("../../../web/index.html");
const SCRIPT: &[u8] = include_bytes!("../../../web/app.js");
const STYLE: &[u8] = include_bytes!("../../../web/style.css");
const MAX_HEADER: usize = 16 * 1024;
const MAX_HEADERS: usize = 64;
// Fits both 128,000-byte CLI content fields and escaped title/actor.
const MAX_BODY: usize = 288 * 1024;
const MAX_CLIENTS: usize = 12;
const READ_TIME: Duration = Duration::from_secs(4);
const WRITE_TIME: Duration = Duration::from_secs(5);

struct Server {
    home: PathBuf,
    authority: String,
    origin: String,
    auth: Auth,
    clients: AtomicUsize,
}

enum Auth {
    Ephemeral(String),
    Hosted(Hosted),
}

pub(super) fn serve_hosted(home: &Path) -> Result<()> {
    anyhow::ensure!(
        cfg!(target_os = "macos"),
        "hosted web requires a macOS GUI session"
    );
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, web_auth::PORT))
        .context("bind hosted web listener at 127.0.0.1:17451")?;
    let authority = listener.local_addr()?.to_string();
    let server = Arc::new(Server {
        home: home.to_owned(),
        origin: format!("http://{authority}"),
        authority,
        auth: Auth::Hosted(Hosted::open(home)?),
        clients: AtomicUsize::new(0),
    });
    // Fixed bookmarkable endpoint; never print a credential or open a browser.
    accept(listener, server)
}

pub(super) fn serve(home: &Path) -> Result<()> {
    let listener =
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).context("bind private web listener")?;
    let mut random = [0u8; 32];
    SystemRandom::new()
        .fill(&mut random)
        .map_err(|_| anyhow!("generate web session token"))?;
    let token = hex::encode(random);
    let authority = listener.local_addr()?.to_string();
    let origin = format!("http://{authority}");
    // No browser launch, persisted credential, or request log. Flush for piped output.
    {
        let mut out = io::stdout().lock();
        writeln!(out, "{origin}/#token={token}")?;
        out.flush()?;
    }
    let server = Arc::new(Server {
        home: home.to_owned(),
        authority,
        origin,
        auth: Auth::Ephemeral(format!("Bearer {token}")),
        clients: AtomicUsize::new(0),
    });
    accept(listener, server)
}

fn accept(listener: TcpListener, server: Arc<Server>) -> Result<()> {
    loop {
        let (mut stream, peer) = match listener.accept() {
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if !peer.ip().is_loopback() {
            continue;
        }
        // Only this accept loop reserves slots. Drop the reservation on every exit.
        let active = server.clients.fetch_add(1, Ordering::Relaxed);
        let client = Client(Arc::clone(&server));
        if active >= MAX_CLIENTS {
            continue;
        }
        thread::Builder::new()
            .name("panda-web".into())
            .spawn(move || {
                let response = client.serve(&mut stream).unwrap_or_else(Response::error);
                let _ = response.send(&mut stream);
            })
            .context("spawn local web client thread")?;
    }
}

struct Client(Arc<Server>);

impl Drop for Client {
    fn drop(&mut self) {
        self.0.clients.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy)]
struct Failure(u16, &'static str);

type Http<T> = std::result::Result<T, Failure>;
const BAD: Failure = Failure(400, "invalid HTTP request");
const UNAVAILABLE: Failure = Failure(
    503,
    "board unavailable or operation failed; check state and revision before retrying",
);
const SPEC_UNAVAILABLE: Failure = Failure(
    503,
    "spec operation unavailable or rejected; check board state before retrying",
);

struct Response {
    status: u16,
    content_type: &'static str,
    allow: Option<&'static str>,
    body: std::borrow::Cow<'static, [u8]>,
}

impl Response {
    fn asset(body: &'static [u8], content_type: &'static str) -> Self {
        Self {
            status: 200,
            content_type,
            allow: None,
            body: body.into(),
        }
    }

    fn json(status: u16, value: Value) -> Self {
        Self {
            status,
            content_type: "application/json",
            allow: None,
            body: value.to_string().into_bytes().into(),
        }
    }

    fn error(Failure(status, message): Failure) -> Self {
        Self::json(status, json!({"error":message}))
    }

    fn send(&self, stream: &mut TcpStream) -> io::Result<()> {
        let reason = match self.status {
            200 => "OK",
            201 => "Created",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            408 => "Request Timeout",
            409 => "Conflict",
            411 => "Length Required",
            413 => "Content Too Large",
            415 => "Unsupported Media Type",
            431 => "Request Header Fields Too Large",
            503 => "Service Unavailable",
            _ => unreachable!(),
        };
        let challenge = if self.status == 401 {
            "WWW-Authenticate: Bearer\r\n"
        } else {
            ""
        };
        let allow = self
            .allow
            .map_or_else(String::new, |m| format!("Allow: {m}\r\n"));
        let head = format!(
            "HTTP/1.1 {} {reason}\r\nConnection: close\r\nContent-Type: {}\r\nContent-Length: {}\r\n\
             Cache-Control: no-store\r\nPragma: no-cache\r\nX-Content-Type-Options: nosniff\r\n\
             X-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\nCross-Origin-Resource-Policy: same-origin\r\n\
             Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\n\
             {challenge}{allow}\r\n",
            self.status,
            self.content_type,
            self.body.len(),
        );
        let deadline = Instant::now() + WRITE_TIME;
        for mut part in [head.as_bytes(), &self.body] {
            while !part.is_empty() {
                stream.set_write_timeout(Some(remaining(deadline)?))?;
                let n = stream.write(part)?;
                if n == 0 {
                    return Err(io::ErrorKind::WriteZero.into());
                }
                part = &part[n..];
            }
        }
        Ok(())
    }
}

fn remaining(deadline: Instant) -> io::Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| io::ErrorKind::TimedOut.into())
}

fn read(stream: &mut TcpStream, buf: &mut [u8], deadline: Instant) -> Http<usize> {
    let timed = Failure(408, "request deadline exceeded");
    stream
        .set_read_timeout(Some(remaining(deadline).map_err(|_| timed)?))
        .map_err(|_| BAD)?;
    match stream.read(buf) {
        Ok(0) => Err(BAD),
        Ok(n) => Ok(n),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ) =>
        {
            Err(timed)
        }
        Err(_) => Err(BAD),
    }
}

fn read_head(stream: &mut TcpStream, deadline: Instant) -> Http<(Vec<u8>, usize)> {
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let start = bytes.len().saturating_sub(3);
        let budget = MAX_HEADER - bytes.len();
        let n = read(stream, &mut chunk[..budget.min(4096)], deadline)?;
        bytes.extend_from_slice(&chunk[..n]);
        if let Some(end) = bytes[start..].windows(4).position(|w| w == b"\r\n\r\n") {
            return Ok((bytes, start + end + 4));
        }
        if bytes.len() == MAX_HEADER {
            return Err(Failure(431, "request headers too large"));
        }
    }
}

struct Head<'a> {
    method: &'a str,
    path: &'a str,
    headers: HashMap<String, &'a str>,
}

impl<'a> Head<'a> {
    fn parse(bytes: &'a [u8]) -> Http<Self> {
        let text = std::str::from_utf8(bytes).map_err(|_| BAD)?;
        let mut lines = text.strip_suffix("\r\n\r\n").ok_or(BAD)?.split("\r\n");
        let mut parts = lines.next().ok_or(BAD)?.split(' ');
        let method = parts.next().ok_or(BAD)?;
        let path = parts.next().ok_or(BAD)?;
        if !token(method)
            || !path.starts_with('/')
            || path.starts_with("//")
            || !path
                .bytes()
                .all(|b| b.is_ascii_graphic() && !b"%?#\\".contains(&b))
            || parts.next() != Some("HTTP/1.1")
            || parts.next().is_some()
        {
            return Err(BAD);
        }
        let mut headers = HashMap::new();
        for line in lines {
            if headers.len() == MAX_HEADERS {
                return Err(Failure(431, "too many request headers"));
            }
            let (name, value) = line.split_once(':').ok_or(BAD)?;
            let value = value.trim_matches([' ', '\t']);
            if !token(name)
                || !value.bytes().all(|b| b == b' ' || b.is_ascii_graphic())
                || headers.insert(name.to_ascii_lowercase(), value).is_some()
            {
                return Err(BAD);
            }
        }
        // No chunked framing, compression, switching protocols, or 100-continue.
        if [
            "transfer-encoding",
            "content-encoding",
            "upgrade",
            "expect",
            "trailer",
        ]
        .iter()
        .any(|name| headers.contains_key(*name))
        {
            return Err(BAD);
        }
        Ok(Self {
            method,
            path,
            headers,
        })
    }

    fn get(&self, name: &str) -> Option<&'a str> {
        self.headers.get(name).copied()
    }

    fn length(&self) -> Http<Option<usize>> {
        self.get("content-length")
            .map(|s| {
                if s.is_empty()
                    || !s.bytes().all(|b| b.is_ascii_digit())
                    || (s.starts_with('0') && s.len() > 1)
                {
                    return Err(BAD);
                }
                s.parse::<usize>()
                    .ok()
                    .filter(|&n| n <= MAX_BODY)
                    .ok_or(Failure(413, "request body too large"))
            })
            .transpose()
    }
}

fn token(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

#[derive(Clone, Copy)]
enum Route {
    Index,
    Script,
    Style,
    Board,
    Chat(i64),
    SendChat(i64),
    ConfirmChat(i64),
    HostedAuth(&'static str),
    History(i64),
    Add,
    Move(i64),
    Work(i64),
    StartWork(i64),
    Patch(i64),
    SpecPrepare,
    SpecRead(i64),
    SpecApprove(i64),
}

impl Route {
    fn parse(path: &str) -> Http<Self> {
        Ok(match path {
            "/" => Self::Index,
            "/app.js" => Self::Script,
            "/style.css" => Self::Style,
            "/api/board" => Self::Board,
            "/api/cards" => Self::Add,
            "/api/spec-operations" => Self::SpecPrepare,
            _ => {
                if let Some(id) = path.strip_prefix("/api/history/").and_then(card_id) {
                    Self::History(id)
                } else if let Some(path) = path.strip_prefix("/api/chat/") {
                    let base = path.strip_suffix("/confirm").unwrap_or(path);
                    let scope = if base == "0" {
                        0
                    } else {
                        card_id(base).ok_or(Failure(404, "unknown scope"))?
                    };
                    if base == path {
                        Self::Chat(scope)
                    } else {
                        Self::ConfirmChat(scope)
                    }
                } else if let Some(path) = path.strip_prefix("/api/cards/") {
                    let (id, action) = path
                        .split_once('/')
                        .map_or((path, None), |(id, a)| (id, Some(a)));
                    let missing = Failure(404, "route not found");
                    let id = card_id(id).ok_or(missing)?;
                    match action {
                        None => Self::Patch(id),
                        Some("move") => Self::Move(id),
                        Some("work") => Self::Work(id),
                        _ => return Err(missing),
                    }
                } else if let Some(path) = path.strip_prefix("/api/spec-operations/") {
                    let not_found = Failure(404, "route not found");
                    if let Some(id) = path.strip_suffix("/approve") {
                        Self::SpecApprove(card_id(id).ok_or(not_found)?)
                    } else {
                        Self::SpecRead(card_id(path).ok_or(not_found)?)
                    }
                } else {
                    return Err(Failure(404, "route not found"));
                }
            }
        })
    }

    fn method(self) -> &'static str {
        match self {
            Self::Add | Self::SpecPrepare | Self::SpecApprove(_) => "POST",
            Self::HostedAuth(_) | Self::SendChat(_) | Self::ConfirmChat(_) => "POST",
            Self::Move(_) | Self::StartWork(_) => "POST",
            Self::Patch(_) => "PATCH",
            _ => "GET",
        }
    }
}

fn card_id(text: &str) -> Option<i64> {
    if text.starts_with('0') || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

impl Server {
    fn route(&self, head: &Head<'_>) -> Http<Route> {
        if head.get("host") != Some(self.authority.as_str()) {
            return Err(Failure(403, "invalid Host"));
        }
        if head.get("origin").is_some_and(|o| o != self.origin) {
            return Err(Failure(403, "invalid Origin"));
        }
        if matches!(self.auth, Auth::Hosted(_)) {
            // Only these two exact auth paths may bypass the bearer gate; they never
            // reach the board and still require the exact Origin, POST and JSON.
            let path = match head.path {
                web_auth::START => Some(web_auth::START),
                web_auth::FINISH => Some(web_auth::FINISH),
                _ => None,
            };
            if let Some(path) = path {
                if head.get("origin").is_none() {
                    return Err(Failure(403, "Origin required for authentication"));
                }
                return Ok(Route::HostedAuth(path));
            }
        }
        if head.path == "/api" || head.path.starts_with("/api/") {
            let bearer = head.get("authorization").unwrap_or_default();
            let authorized = match &self.auth {
                Auth::Ephemeral(expected) => {
                    bool::from(bearer.as_bytes().ct_eq(expected.as_bytes()))
                }
                Auth::Hosted(auth) => auth.authorized(bearer),
            };
            if !authorized {
                return Err(Failure(401, "invalid or missing bearer token"));
            }
        }
        Route::parse(head.path)
    }
}

impl Client {
    fn serve(&self, stream: &mut TcpStream) -> Http<Response> {
        let deadline = Instant::now() + READ_TIME;
        let (mut bytes, end) = read_head(stream, deadline)?;
        let head = Head::parse(&bytes[..end])?;
        let origin = head.get("origin");
        let route = match (self.0.route(&head)?, head.method) {
            (Route::Work(id), "POST") => Route::StartWork(id),
            (Route::Chat(scope), "POST") => Route::SendChat(scope),
            (route, _) => route,
        };
        if head.method != route.method() {
            let mut response = Response::error(Failure(405, "method not allowed"));
            response.allow = Some(route.method());
            return Ok(response);
        }
        let length = head.length()?;
        if matches!(route, Route::HostedAuth(_)) && length.is_some_and(|n| n > 1024) {
            return Err(Failure(413, "authentication body too large"));
        }
        if route.method() == "GET" {
            if length.unwrap_or(0) != 0 || bytes.len() != end {
                return Err(BAD);
            }
            return self.get(route);
        }
        // Browsers may omit Origin on a same-origin GET, not on these writes.
        if origin.is_none() {
            return Err(Failure(403, "Origin required for a write"));
        }
        if !head
            .get("content-type")
            .is_some_and(|v| v.eq_ignore_ascii_case("application/json"))
        {
            return Err(Failure(415, "Content-Type must be application/json"));
        }
        let length = length.ok_or(Failure(411, "Content-Length required"))?;
        let mut cursor = bytes.len();
        if cursor > end + length {
            return Err(BAD);
        }
        bytes.resize(end + length, 0);
        while cursor < bytes.len() {
            cursor += read(stream, &mut bytes[cursor..], deadline)?;
        }
        self.write(route, &bytes[end..])
    }

    fn get(&self, route: Route) -> Http<Response> {
        Ok(match route {
            Route::Index if matches!(self.0.auth, Auth::Hosted(_)) => Response {
                status: 200,
                content_type: "text/html; charset=utf-8",
                allow: None,
                body: std::str::from_utf8(INDEX)
                    .expect("embedded UTF-8 HTML")
                    .replacen("<html ", "<html data-panda-hosted ", 1)
                    .into_bytes()
                    .into(),
            },
            Route::Index => Response::asset(INDEX, "text/html; charset=utf-8"),
            Route::Script => Response::asset(SCRIPT, "text/javascript; charset=utf-8"),
            Route::Style => Response::asset(STYLE, "text/css; charset=utf-8"),
            Route::Board => Response::json(
                200,
                local::board(&self.0.home, Request::Board).map_err(|e| board_error(e, None))?,
            ),
            Route::Work(id) => Response::json(200, self.card_action(id, json!({"action":"read"}))?),
            Route::Chat(scope) => Response::json(200, self.chat_read(scope)?),
            Route::History(id) => Response::json(
                200,
                local::board(&self.0.home, Request::History { id })
                    .map_err(|e| board_error(e, Some(id)))?,
            ),
            Route::SpecRead(id) => {
                self.spec_operation(200, false, json!({"op":READ, "operation_id":id}))?
            }
            _ => unreachable!(),
        })
    }

    fn write(&self, route: Route, body: &[u8]) -> Http<Response> {
        if let Route::HostedAuth(path) = route {
            let Auth::Hosted(auth) = &self.0.auth else {
                unreachable!()
            };
            return auth
                .handle(path, body)
                .map(|value| Response::json(200, value))
                .map_err(|web_auth::AuthError(status, message)| Failure(status, message));
        }
        // Construct only allowlisted payloads; never forward caller-controlled
        // operation names, pause/column edits, or session credentials.
        let (code, id, payload) = match route {
            Route::Move(id) => {
                let MoveCard {
                    revision,
                    actor,
                    column,
                } = decode(body)?;
                validate(None, &actor)?;
                return Ok(Response::json(
                    200,
                    self.card_action(
                        id,
                        json!({"action":"move","revision":revision,"actor":actor,"column":column}),
                    )?,
                ));
            }
            Route::StartWork(id) => return self.start_work(id, decode(body)?),
            Route::SendChat(scope) => return self.chat_send(scope, decode(body)?),
            Route::ConfirmChat(scope) => {
                let confirm: ChatConfirmation = decode(body)?;
                validate(None, &confirm.actor)?;
                if confirm.actor.len() > 128 {
                    return Err(Failure(400, "Chat author must be at most 128 bytes."));
                }
                let reply = self.chat(
                    scope,
                    json!({"action":"confirm", "version":confirm.version, "actor":confirm.actor}),
                )?;
                return Ok(Response::json(200, reply));
            }
            Route::Add => {
                let data: Add = decode(body)?;
                if data.parent <= 0 {
                    return Err(Failure(400, "parent must be positive"));
                }
                validate(Some(&data.title), &data.actor)?;
                let content = content(data.description, data.acceptance_checks)?;
                let column = match data.column {
                    Column::Backlog => "backlog",
                    Column::Ideas => "ideas",
                };
                (
                    201,
                    data.parent,
                    json!({"op":"ordinary-card-add-v1", "parent":data.parent, "title":data.title, "actor":data.actor, "column":column, "content":content}),
                )
            }
            Route::Patch(id) => {
                let data: Patch = decode(body)?;
                if data.expected_revision <= 0 {
                    return Err(Failure(400, "expected_revision must be positive"));
                }
                validate(data.title.as_deref(), &data.actor)?;
                let content = content(data.description, data.acceptance_checks)?;
                (
                    200,
                    id,
                    json!({"op":"ordinary-card-update-v1", "id":id, "expected_revision":data.expected_revision, "actor":data.actor, "title":data.title, "content":content}),
                )
            }
            Route::SpecPrepare => {
                let data: SpecPrepare = decode(body)?;
                validate(None, &data.actor)?;
                if data.project_id <= 0 {
                    return Err(Failure(400, "project_id must be positive"));
                }
                let payload = json!({
                    "op":PREPARE, "actor":data.actor,
                    "project_id":data.project_id, "kind":data.kind,
                    "spec":data.spec, "observations":data.observations,
                });
                if payload.to_string().len() > MAX_INPUT_BYTES {
                    return Err(Failure(
                        413,
                        "spec preparation exceeds the encoded size limit",
                    ));
                }
                return self.spec_operation(201, false, payload);
            }
            Route::SpecApprove(id) => {
                let data: SpecApprove = decode(body)?;
                validate(None, &data.actor)?;
                let review = exact_token(&data.review_token)
                    .ok_or(Failure(400, "the exact review_token object is required"))?;
                if review.operation_id != id || review.operation_revision <= 0 {
                    return Err(Failure(400, "review token does not match the operation"));
                }
                return self.spec_operation(
                    200,
                    true,
                    json!({
                        "op":APPROVE, "operation_id":id,
                        "review_token":data.review_token, "actor":data.actor,
                    }),
                );
            }
            _ => unreachable!(),
        };
        let value = super::content_operation(&self.0.home, payload)
            .map_err(|e| board_error(e, Some(id)))?;
        Ok(Response::json(code, value))
    }

    fn spec_operation(&self, code: u16, approval: bool, payload: Value) -> Http<Response> {
        let reply =
            local::board(&self.0.home, Request::Agent(payload)).map_err(|_| SPEC_UNAVAILABLE)?;
        let fields: &[_] = if approval {
            &["approval"]
        } else {
            &["operation", "review_token"]
        };
        // Preserve actionable rejection semantics without forwarding private diagnostics.
        if reply["ok"] == false {
            return Err(match reply["error"]["code"].as_str() {
                Some("stale_review" | "review_mismatch") => Failure(
                    409,
                    "The review is stale or does not match. Prepare and review a fresh proposal.",
                ),
                Some("approval_conflict") => Failure(
                    409,
                    "Approval blocked. Resolve conflicts before preparing a new review.",
                ),
                Some("not_found") => Failure(404, "Spec review not found."),
                _ => SPEC_UNAVAILABLE,
            });
        }
        if reply["ok"] != true || reply["repository_evidence"] != SUPPLIED {
            return Err(SPEC_UNAVAILABLE);
        }
        let mut body = json!({"ok":true, "repository_evidence":SUPPLIED});
        for &field in fields {
            if !reply[field].is_object() {
                return Err(SPEC_UNAVAILABLE);
            }
            body[field] = reply[field].clone();
        }
        Ok(Response::json(code, body))
    }
}

// The existing CLI transport exposes errors as strings. Map only known board
// errors; do not expose diagnostics, local paths, or possibly sensitive data.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChatTurn {
    version: u64,
    message: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChatConfirmation {
    version: u64,
    actor: String,
}

static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MoveCard {
    revision: i64,
    actor: String,
    column: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartWork {
    revision: i64,
    actor: String,
    allow_paused: bool,
}

const CHAT_UNAVAILABLE: Failure = Failure(
    503,
    "Conversation unavailable. Refresh before retrying; the last change may already be saved.",
);
const CHAT_STALE: Failure = Failure(
    409,
    "Conversation changed. Reopen the thread and review the latest reply.",
);

impl Client {
    fn card_action(&self, id: i64, mut payload: Value) -> Http<Value> {
        payload["op"] = json!("card-action-v1");
        payload["id"] = json!(id);
        let reply = local::board(&self.0.home, Request::Agent(payload)).map_err(|_| UNAVAILABLE)?;
        if let Some(code) = reply["error"]["code"].as_str() {
            return Err(match code {
                "invalid_input" => Failure(400, "Check card action details."),
                "not_found" => Failure(404, "Card not found."),
                "forbidden" | "protected_card" => Failure(403, "This card is managed separately."),
                "invalid_column" => Failure(400, "That move isn't available for this card."),
                "active_attempt" | "active_lease" => Failure(
                    409,
                    "Work is already in progress. Refresh to see its status.",
                ),
                "dependencies" => Failure(409, "Resolve this card’s dependencies first."),
                "invalid_attempt" => Failure(
                    409,
                    "The work reservation changed or expired. Refresh before retrying.",
                ),
                "paused" => Failure(409, "Check the project and card pause settings."),
                "stale_revision" | "conflict" => {
                    Failure(409, "Card changed. Refresh before acting.")
                }
                _ => UNAVAILABLE,
            });
        }
        if reply["card"]["id"] != id || reply.get("attempt").is_none() {
            return Err(UNAVAILABLE);
        }
        Ok(reply)
    }

    fn start_work(&self, id: i64, data: StartWork) -> Http<Response> {
        let StartWork {
            revision,
            actor,
            allow_paused,
        } = data;
        validate(None, &actor)?;
        let _guard = TURN
            .try_lock()
            .map_err(|_| Failure(409, "Another agent is working. Wait for it to finish."))?;
        let begin = self.card_action(id, json!({"action":"begin", "revision":revision, "actor":actor, "allow_paused":allow_paused}))?;
        let attempt = &begin["attempt"];
        let reserved = attempt["reserved_revision"].as_i64().ok_or(UNAVAILABLE)?;
        let attempt_id = attempt["id"].as_i64().ok_or(UNAVAILABLE)?;
        if attempt["status"] != "running"
            || attempt["card_id"] != id
            || attempt["base_revision"] != revision
            || begin["card"]["revision"] != reserved
        {
            return Err(UNAVAILABLE);
        }
        // Only the single writer can reserve a card. Never spend a provider turn
        // on an ambiguous reservation or allow the model to supply routing fields.
        let mut completion =
            json!({"id":id,"actor":actor,"revision":reserved,"attempt_id":attempt_id});
        match pandaemon::card_work::run(&self.0.home, &begin["card"]) {
            Ok(output) => {
                completion["action"] = json!("finish");
                for key in ["summary", "children", "blocked"] {
                    completion[key] = output[key].clone();
                }
                Ok(Response::json(200, self.card_action(id, completion)?))
            }
            Err(_) => {
                completion["action"] = json!("interrupt");
                self.card_action(id, completion)?;
                Err(Failure(
                    503,
                    "The agent couldn't produce a usable result. Check OpenAI sign-in and refresh before trying again.",
                ))
            }
        }
    }

    fn chat(&self, scope: i64, mut payload: Value) -> Http<Value> {
        payload["op"] = json!("board-chat-v1");
        payload["scope"] = json!(scope);
        let reply =
            local::board(&self.0.home, Request::Agent(payload)).map_err(|_| CHAT_UNAVAILABLE)?;
        if reply["ok"] == false {
            return Err(match reply["error"]["code"].as_str() {
                Some("stale_version" | "no_proposal") => CHAT_STALE,
                Some("duplicate_project") => {
                    Failure(409, "That project already exists. Choose another name.")
                }
                Some("scope_not_found") => Failure(404, "Board or card not found."),
                Some("forbidden") => Failure(403, "This card cannot accept that proposal."),
                Some("invalid_input") => {
                    Failure(400, "Check the message, proposal and author details.")
                }
                _ => CHAT_UNAVAILABLE,
            });
        }
        if reply["scope"] != scope || !reply["version"].is_u64() || !reply["messages"].is_array() {
            return Err(CHAT_UNAVAILABLE);
        }
        Ok(reply)
    }

    fn chat_read(&self, scope: i64) -> Http<Value> {
        self.chat(scope, json!({"action":"read"}))
    }

    fn chat_send(&self, scope: i64, turn: ChatTurn) -> Http<Response> {
        if turn.message.trim().is_empty()
            || turn.message.len() > 8192
            || turn
                .message
                .bytes()
                .any(|b| b.is_ascii_control() && !matches!(b, b'\t' | b'\r' | b'\n'))
        {
            return Err(Failure(
                400,
                "Message must be nonblank and at most 8192 bytes.",
            ));
        }
        // Keep provider calls off the single writer. Bound concurrent subscription use
        // and leave web capacity for reads even when a model takes a long time.

        let _guard = TURN.try_lock().map_err(|_| {
            Failure(
                409,
                "Another agent is replying. Wait for that turn to finish.",
            )
        })?;
        let history = self.chat_read(scope)?;
        if history["version"] != turn.version {
            return Err(CHAT_STALE);
        }
        let board = local::board(&self.0.home, Request::Board).map_err(|_| CHAT_UNAVAILABLE)?;
        let (assistant, proposal, work_target) = pandaemon::board_chat::answer_with_action(
            &self.0.home,
            scope,
            &board,
            &history,
            &turn.message,
        )
        .map_err(|_| {
            Failure(
                503,
                "No reply saved. Check OpenAI sign-in in Pandaemon Settings and try again.",
            )
        })?;
        let mut reply = self.chat(scope, json!({"action":"append", "version":turn.version, "user":turn.message, "assistant":assistant, "proposal":proposal}))?;
        if let Some(target) = work_target {
            reply["work_target"] = target;
        }
        Ok(Response::json(200, reply))
    }
}

fn board_error(error: anyhow::Error, id: Option<i64>) -> Failure {
    let cause = error.root_cause().to_string();
    if cause == "revision conflict" {
        return Failure(409, "revision conflict");
    }
    if cause == "projects do not have card content" {
        return Failure(400, "projects do not have card content");
    }
    if id.is_some_and(|id| {
        cause == format!("card {id} not found: Query returned no rows")
            || cause == format!("card {id} not found or content unreadable: Query returned no rows")
    }) {
        return Failure(404, "card not found");
    }
    UNAVAILABLE
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Column {
    Backlog,
    Ideas,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Add {
    parent: i64,
    title: String,
    column: Column,
    actor: String,
    #[serde(default, deserialize_with = "present")]
    description: Option<String>,
    #[serde(default, deserialize_with = "present")]
    acceptance_checks: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Patch {
    expected_revision: i64,
    actor: String,
    #[serde(default, deserialize_with = "present")]
    title: Option<String>,
    #[serde(default, deserialize_with = "present")]
    description: Option<String>,
    #[serde(default, deserialize_with = "present")]
    acceptance_checks: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SpecPrepare {
    actor: String,
    project_id: i64,
    kind: SpecOperationKind,
    spec: SpecSnapshot,
    observations: Observations,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SpecApprove {
    actor: String,
    review_token: Value,
}

fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(de: D) -> Result<Option<T>, D::Error> {
    // Missing fields default to None; an explicitly supplied null is not a typed value.
    T::deserialize(de).map(Some)
}

fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Http<T> {
    if bytes.iter().copied().find(|b| !b.is_ascii_whitespace()) != Some(b'{') {
        return Err(Failure(400, "expected a JSON object"));
    }
    serde_json::from_slice(bytes).map_err(|_| Failure(400, "invalid JSON or fields"))
}

fn validate(title: Option<&str>, actor: &str) -> Http<()> {
    if title.is_some_and(|t| t.trim().is_empty() || t.len() > 4096) {
        return Err(Failure(
            400,
            "title must be nonblank and at most 4096 bytes",
        ));
    }
    if actor.trim().is_empty() || actor.len() > 256 {
        return Err(Failure(400, "actor must be nonblank and at most 256 bytes"));
    }
    Ok(())
}

fn content(description: Option<String>, checks: Option<Vec<String>>) -> Http<Map<String, Value>> {
    let mut content = Map::new();
    for (key, field) in [
        (
            "description",
            description.map(|d| if d.is_empty() { Value::Null } else { json!(d) }),
        ),
        (
            "acceptance_checks",
            checks.map(|c| if c.is_empty() { Value::Null } else { json!(c) }),
        ),
    ] {
        if let Some(field) = field {
            if field.to_string().len() > 128_000 {
                return Err(Failure(
                    413,
                    "a content field exceeds 128,000 JSON-encoded bytes",
                ));
            }
            content.insert(key.into(), field);
        }
    }
    Ok(content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosted_requires_exact_boundary_and_bearer_except_static_and_pairing() -> Result<()> {
        let home = tempfile::tempdir()?;
        let mut server = Server {
            home: home.path().to_owned(),
            authority: "127.0.0.1:17451".into(),
            origin: "http://127.0.0.1:17451".into(),
            auth: Auth::Hosted(Hosted::open(home.path())?),
            clients: AtomicUsize::new(0),
        };
        fn route(server: &Server, req: &str) -> std::result::Result<Route, u16> {
            server
                .route(&Head::parse(req.as_bytes()).map_err(|e| e.0)?)
                .map_err(|e| e.0)
        }
        assert!(matches!(
            route(&server, "GET / HTTP/1.1\r\nHost: 127.0.0.1:17451\r\n\r\n"),
            Ok(Route::Index)
        ));
        for path in [
            "/api/board",
            "/api/history/1",
            "/api/cards",
            "/api/spec-operations",
            "/api/auth/other",
        ] {
            let req = format!(
                "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:17451\r\nOrigin: http://127.0.0.1:17451\r\nCookie: token=fake\r\n\r\n"
            );
            assert!(matches!(route(&server, &req), Err(401)));
        }
        for origin in [
            "http://localhost:17451",
            "http://127.0.0.1:7450",
            "http://127.0.0.1:17451/",
            "null",
        ] {
            let req = format!(
                "POST /api/auth/start HTTP/1.1\r\nHost: 127.0.0.1:17451\r\nOrigin: {origin}\r\n\r\n"
            );
            assert!(matches!(route(&server, &req), Err(403)));
        }
        assert!(matches!(
            route(
                &server,
                "POST /api/auth/finish HTTP/1.1\r\nHost: 127.0.0.1:17451\r\n\r\n"
            ),
            Err(403)
        ));
        assert!(matches!(
            route(
                &server,
                "POST /api/auth/start HTTP/1.1\r\nHost: localhost:17451\r\nOrigin: http://127.0.0.1:17451\r\n\r\n"
            ),
            Err(403)
        ));
        let start = "POST /api/auth/start HTTP/1.1\r\nHost: 127.0.0.1:17451\r\nOrigin: http://127.0.0.1:17451\r\n\r\n";
        assert_eq!(route(&server, start).unwrap().method(), "POST");
        server.auth = Auth::Ephemeral("Bearer original".into());
        assert!(matches!(route(&server, start), Err(401)));
        assert!(matches!(
            route(
                &server,
                "GET /api/board HTTP/1.1\r\nHost: 127.0.0.1:17451\r\nAuthorization: Bearer original\r\n\r\n"
            ),
            Ok(Route::Board)
        ));
        Ok(())
    }
}
