//! Pandaemon-owned provider authorization. Never reads Marten's credential store.
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use ring::{
    rand::{SecureRandom, SystemRandom},
    signature,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;

const ISSUER: &str = "https://auth.openai.com";
const AUTHORIZE: &str = "https://auth.openai.com/api/accounts/authorize";
const TOKEN: &str = "https://auth.openai.com/api/accounts/oauth/token";
const JWKS: &str = "https://auth.openai.com/.well-known/jwks.json";
const RESOURCE: &str = "https://api.openai.com/v1";
const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const DYNAMIC_CLIENT: &str = "dynamic_agent_client";
const CALLBACK: &str = "/auth/callback";
const LOGIN_TIMEOUT: Duration = Duration::from_secs(600);
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const RECORD_BOUND: u64 = 16 * 1024;
const RESPONSE_BOUND: u64 = 128 * 1024;
const OPENAI: &str = "openai.json";
const JEV: &str = "jev-settings.json";
const DEEPSEEK: &str = "deepseek-api-key";
const PENDING: &str = ".openai-login";

/// Resolve the same private directory for CLI and worker. Callers that need to
/// validate its permissions should use `status` or `refresh` first.
pub fn secrets(home: &Path) -> PathBuf {
    let user_home = std::env::var_os("HOME").map(PathBuf::from);
    home.canonicalize()
        .map_err(Into::into)
        .and_then(|home| location(&home, user_home.as_deref()))
        .map(|(path, _)| path)
        // Fail closed for the path-only API. In particular, never fall back to a checkout.
        .unwrap_or_else(|_| PathBuf::from("/dev/null/provider-secrets"))
}

fn in_checkout(path: &Path) -> Result<bool> {
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor.join(".git")) {
            Ok(_) => return Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => bail!("could not determine if authorization storage is in a Git checkout"),
        }
    }
    Ok(false)
}

fn location(home: &Path, user_home: Option<&Path>) -> Result<(PathBuf, Option<PathBuf>)> {
    if !in_checkout(home)? {
        return Ok((home.join("provider-secrets"), None));
    }
    let user_home = user_home
        .filter(|path| path.is_absolute())
        .context("HOME must be absolute for authorization with a checkout home")?
        .canonicalize()
        .context("cannot resolve user home for authorization storage")?;
    let id = hex::encode(Sha256::digest(home.as_os_str().as_bytes()));
    let path = user_home
        .join("Library/Application Support/Pandaemon/Profiles")
        .join(id)
        .join("provider-secrets");
    ensure!(
        !in_checkout(&path)?,
        "external authorization profile cannot be inside a Git checkout"
    );
    Ok((path, Some(user_home)))
}

fn ensure_directory(path: &Path, create: bool, private: bool) -> Result<()> {
    if create {
        match DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => {
                File::open(path.parent().context("invalid authorization directory")?)?.sync_all()?
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(_) => bail!("could not create private authorization storage"),
        }
    }
    match fs::symlink_metadata(path) {
        Ok(meta) => ensure!(
            meta.is_dir()
                && user_owned(&meta)
                && if private {
                    meta.mode() & 0o777 == 0o700
                } else {
                    meta.mode() & 0o022 == 0
                },
            "authorization directory must be owned by this user, secure, and not a symlink"
        ),
        Err(e) if !create && e.kind() == io::ErrorKind::NotFound => {}
        Err(_) => bail!("authorization storage is unavailable"),
    }
    Ok(())
}

fn user_owned(meta: &fs::Metadata) -> bool {
    // The effective UID is the owner with which files are created on our target platforms.
    meta.uid() == unsafe { libc::geteuid() }
}

struct Store(PathBuf);
impl Store {
    fn checked(home: &Path, create: bool) -> Result<Self> {
        let user_home = std::env::var_os("HOME").map(PathBuf::from);
        Self::checked_at(home, user_home.as_deref(), create)
    }

    fn checked_at(home: &Path, user_home: Option<&Path>, create: bool) -> Result<Self> {
        let home = home
            .canonicalize()
            .context("resolve Pandaemon home for authorization")?;
        ensure_directory(&home, false, false)?;
        let (path, external) = location(&home, user_home)?;
        if let Some(user_home) = external {
            ensure_directory(&user_home, false, false)?;
            let mut dir = user_home.clone();
            for part in path.strip_prefix(&user_home)?.components() {
                dir.push(part);
                ensure_directory(&dir, create, dir == path)?;
            }
        } else {
            ensure_directory(&path, create, true)?;
        }
        Ok(Self(path))
    }

    fn file(&self, name: &str, lock: bool) -> Result<Option<File>> {
        let mut options = OpenOptions::new();
        options
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        if lock {
            options.write(true).create(true).mode(0o600);
        }
        let file = match options.open(self.0.join(name)) {
            Ok(file) => file,
            Err(e) if !lock && e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => bail!("private authorization record is unavailable"),
        };
        let meta = file.metadata()?;
        ensure!(
            meta.is_file()
                && user_owned(&meta)
                && meta.mode() & 0o777 == 0o600
                && meta.nlink() == 1,
            "authorization record must be a private regular file (mode 0600)"
        );
        Ok(Some(file))
    }

    fn lock(&self) -> Result<File> {
        let file = self
            .file(".lock", true)?
            .context("authorization lock is unavailable")?;
        file.lock()
            .context("could not lock authorization storage")?;
        Ok(file)
    }

    fn read(&self, name: &str) -> Result<Option<Vec<u8>>> {
        self.file(name, false)?
            .map(|file| bounded(file, RECORD_BOUND))
            .transpose()
    }

    fn sync(&self) -> Result<()> {
        File::open(&self.0)?.sync_all()?;
        Ok(())
    }

    // Callers serialize changes across processes using the stable lock file.
    fn write(&self, name: &str, bytes: &[u8]) -> Result<()> {
        ensure!(
            bytes.len() as u64 <= RECORD_BOUND,
            "authorization record exceeds the size limit"
        );
        let mut temp = tempfile::NamedTempFile::new_in(&self.0)?;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        temp.write_all(bytes)?;
        temp.as_file().sync_all()?;
        temp.persist(self.0.join(name))
            .map_err(|_| anyhow::anyhow!("could not replace authorization record"))?;
        self.sync()
    }

    fn remove(&self, name: &str) -> Result<()> {
        match fs::remove_file(self.0.join(name)) {
            Ok(()) => self.sync(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(_) => bail!("could not remove authorization record"),
        }
    }
}

fn bounded(r: impl Read, max: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    r.take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow::anyhow!("could not read authorization data"))?;
    ensure!(
        bytes.len() as u64 <= max,
        "authorization data exceeds the size limit"
    );
    Ok(bytes)
}

fn parse<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    // serde errors can quote arbitrary strings from token responses and credential records.
    serde_json::from_slice(bytes).map_err(|_| anyhow::anyhow!("authorization data is invalid"))
}

fn encode<T: Serialize>(record: &T) -> Result<Vec<u8>> {
    serde_json::to_vec(record).map_err(|_| anyhow::anyhow!("could not encode authorization data"))
}

pub fn status(home: &Path) -> Result<Value> {
    let store = Store::checked(home, false)?;
    // Use exactly the worker's readiness rules. Refuse to pass unsafe files to its reader.
    for name in [OPENAI, JEV, DEEPSEEK] {
        store.file(name, false)?;
    }
    crate::marten::status(&store.0)
}

pub fn set_key(home: &Path, provider: &str, input: impl Read) -> Result<()> {
    let input = bounded(input, RECORD_BOUND)?;
    let key = std::str::from_utf8(&input)
        .map_err(|_| anyhow::anyhow!("key must be UTF-8"))?
        .trim_end_matches(['\r', '\n']);
    let (name, bytes) = match provider {
        "jev" => {
            let prefix = key.trim_end_matches('=');
            ensure!(
                !prefix.is_empty()
                    && key.len() <= 512
                    && prefix
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._~+/-".contains(&b)),
                "invalid Jev key format"
            );
            (
                JEV,
                encode(
                    &serde_json::json!({ "version": 1, "key": key, "enabled": true, "imagePreviewEnabled": false }),
                )?,
            )
        }
        "deepseek" => {
            ensure!(valid_header(key), "invalid DeepSeek key format");
            (DEEPSEEK, key.as_bytes().to_vec())
        }
        _ => bail!("provider does not accept a key"),
    };
    let store = Store::checked(home, true)?;
    let _guard = store.lock()?;
    store.write(name, &bytes)
}

pub fn logout(home: &Path, provider: &str) -> Result<()> {
    let name = match provider {
        "openai" => OPENAI,
        "jev" => JEV,
        "deepseek" => DEEPSEEK,
        _ => bail!("unknown provider"),
    };
    let store = Store::checked(home, false)?;
    if !store.0.exists() {
        return Ok(());
    }
    let _guard = store.lock()?;
    if name == OPENAI {
        // Cancel any callback in flight so logout cannot be undone by a late exchange.
        store.remove(PENDING)?;
    }
    store.remove(name)
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut value = [0; N];
    SystemRandom::new()
        .fill(&mut value)
        .map_err(|_| anyhow::anyhow!("secure randomness is unavailable"))?;
    Ok(value)
}

fn host_id() -> Result<String> {
    let mut bytes = random::<16>()?;
    bytes[6] = (bytes[6] & 15) | 64;
    bytes[8] = (bytes[8] & 63) | 128;
    let hex = hex::encode(bytes);
    Ok(format!(
        "urn:uuid:{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

fn now_ms() -> Result<i64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .try_into()?)
}

fn valid_header(value: &str) -> bool {
    !value.is_empty() && value.len() <= 16_384 && value.bytes().all(|b| (33..=126).contains(&b))
}

fn plan_scope(scope: &str) -> bool {
    scope.split_whitespace().any(|s| s == PLAN_SCOPE)
}

fn valid_client(id: &str) -> bool {
    valid_header(id) && id.len() <= 256 && id != DYNAMIC_CLIENT
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Credential {
    host_id: String,
    client_id: String,
    subject: String,
    access_token: String,
    refresh_token: String,
    expires_at: i64,
    earliest_refresh_at: Option<i64>,
    scope: String,
}

impl Credential {
    fn read(store: &Store) -> Result<Option<Self>> {
        store.read(OPENAI)?.as_deref().map(parse).transpose()
    }

    fn current(&self, now: i64) -> bool {
        self.expires_at > now.saturating_add(60_000)
            && valid_header(&self.access_token)
            && plan_scope(&self.scope)
    }

    fn apply(&mut self, reply: TokenReply, now: i64) -> Result<()> {
        ensure!(
            reply.token_type.eq_ignore_ascii_case("bearer") && valid_header(&reply.access_token),
            "OpenAI returned an invalid access token"
        );
        let scope = reply.scope.unwrap_or_else(|| self.scope.clone());
        ensure!(
            plan_scope(&scope),
            "OpenAI did not grant ChatGPT subscription access"
        );
        let refresh_token = reply
            .refresh_token
            .unwrap_or_else(|| self.refresh_token.clone());
        ensure!(
            valid_header(&refresh_token),
            "OpenAI did not return a valid renewal token"
        );
        let expiry = reply
            .expires_in
            .checked_mul(1000)
            .and_then(|delta| now.checked_add(delta))
            .filter(|expiry| *expiry > now.saturating_add(60_000))
            .context("OpenAI returned an invalid token expiry")?;
        self.scope = scope;
        self.refresh_token = refresh_token;
        self.access_token = reply.access_token;
        self.expires_at = expiry;
        self.earliest_refresh_at = reply.earliest_refresh_at;
        Ok(())
    }
}

#[derive(Deserialize)]
struct TokenReply {
    access_token: String,
    token_type: String,
    refresh_token: Option<String>,
    expires_in: i64,
    earliest_refresh_at: Option<i64>,
    scope: Option<String>,
    id_token: Option<String>,
}

/// Renew Pandaemon's subscription credential if it is within a minute of expiry.
/// Already-ready credentials do not acquire the write lock or make a network request.
pub fn refresh(home: &Path) -> Result<()> {
    refresh_with(home, exchange)
}

fn refresh_with(
    home: &Path,
    exchange: impl FnOnce(&[(&str, &str)], Instant) -> Result<TokenReply>,
) -> Result<()> {
    let store = Store::checked(home, false)?;
    let load = || {
        Credential::read(&store)?.context("OpenAI is not connected; run panda auth login openai")
    };
    if load()?.current(now_ms()?) {
        return Ok(());
    }
    // Serialize refresh-token rotation with all writers, including other worker processes and logout.
    let _guard = store.lock()?;
    let mut current = load()?;
    let now = now_ms()?;
    if current.current(now) {
        return Ok(());
    }
    ensure!(
        valid_client(&current.client_id) && valid_header(&current.refresh_token),
        "OpenAI renewal is unavailable; sign in again"
    );
    ensure!(
        current
            .earliest_refresh_at
            .is_none_or(|at| now / 1000 >= at),
        "OpenAI renewal is not available yet"
    );
    let token = exchange(
        &[
            ("grant_type", "refresh_token"),
            ("client_id", &current.client_id),
            ("refresh_token", &current.refresh_token),
            ("resource", RESOURCE),
        ],
        Instant::now() + HTTP_TIMEOUT,
    )?;
    current.apply(token, now_ms()?)?;
    store.write(OPENAI, &encode(&current)?)
}

fn form(fields: &[(&str, &str)]) -> String {
    form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields.iter().copied())
        .finish()
}

fn remaining(deadline: Instant) -> Result<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    ensure!(!left.is_zero(), "OpenAI authorization timed out");
    Ok(left)
}

fn exchange(fields: &[(&str, &str)], deadline: Instant) -> Result<TokenReply> {
    parse(&http(TOKEN, Some(&form(fields)), deadline)?)
}

fn http(endpoint: &'static str, body: Option<&str>, deadline: Instant) -> Result<Vec<u8>> {
    // Fixed HTTPS endpoints, no redirects, curl config, proxy, environment, or response logging.
    // The OAuth form contains secrets and travels only over the child's stdin.
    let timeout = remaining(deadline)?.min(HTTP_TIMEOUT);
    let mut cmd = Command::new("/usr/bin/curl");
    cmd.args([
        "-q",
        "--silent",
        "--fail",
        "--noproxy",
        "*",
        "--proto",
        "=https",
        "--connect-timeout",
        "10",
        "--max-filesize",
        "131072",
        "--max-time",
    ])
    .arg(format!("{:.3}", timeout.as_secs_f64().max(0.001)))
    .args(["--write-out", "%{http_code}"])
    .arg(endpoint)
    .env_clear()
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    if body.is_some() {
        cmd.args([
            "--header",
            "Content-Type: application/x-www-form-urlencoded",
            "--data-binary",
            "@-",
        ])
        .stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    let mut child = cmd
        .spawn()
        .map_err(|_| anyhow::anyhow!("OpenAI authorization transport unavailable"))?;
    let output = (|| {
        if let Some(body) = body {
            child
                .stdin
                .take()
                .context("OpenAI authorization transport failed")?
                .write_all(body.as_bytes())?;
        }
        bounded(
            child
                .stdout
                .take()
                .context("OpenAI authorization transport failed")?,
            RESPONSE_BOUND + 3,
        )
    })();
    if output.is_err() {
        let _ = child.kill();
    }
    let exit = child
        .wait()
        .context("OpenAI authorization transport failed")?;
    let mut output =
        output.map_err(|_| anyhow::anyhow!("OpenAI authorization transport failed"))?;
    ensure!(
        exit.success() && output.len() >= 3,
        "OpenAI authorization request failed"
    );
    let code = output.split_off(output.len() - 3);
    ensure!(
        matches!(code.as_slice(), [b'2', b'0'..=b'9', b'0'..=b'9']),
        "OpenAI authorization request returned an unsuccessful status"
    );
    Ok(output)
}

#[derive(Deserialize)]
struct JwtHeader {
    alg: String,
    kid: String,
}
#[derive(Deserialize)]
struct Jwks {
    keys: Vec<Jwk>,
}
#[derive(Deserialize)]
struct Jwk {
    kid: Option<String>,
    kty: String,
    n: Option<String>,
    e: Option<String>,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}
#[derive(Deserialize)]
struct Claims {
    iss: String,
    sub: String,
    aud: Audience,
    azp: Option<String>,
    nonce: String,
    exp: i64,
    nbf: Option<i64>,
}

fn decode(value: &str) -> Result<Vec<u8>> {
    B64.decode(value)
        .map_err(|_| anyhow::anyhow!("OpenAI identity token is invalid"))
}

fn verify_id(token: &str, jwks: Jwks, client: &str, nonce: &str, now: i64) -> Result<String> {
    ensure!(
        token.len() <= 32 * 1024,
        "OpenAI identity token exceeds the size limit"
    );
    let (message, sig) = token
        .rsplit_once('.')
        .context("OpenAI identity token is invalid")?;
    let (header, claims) = message
        .split_once('.')
        .context("OpenAI identity token is invalid")?;
    let header: JwtHeader = parse(&decode(header)?)?;
    ensure!(
        header.alg == "RS256",
        "OpenAI identity signature algorithm is invalid"
    );
    let mut keys = jwks
        .keys
        .into_iter()
        .filter(|k| k.kty == "RSA" && k.kid.as_ref() == Some(&header.kid));
    let key = keys
        .next()
        .context("OpenAI identity signing key was not found")?;
    ensure!(
        keys.next().is_none(),
        "OpenAI identity signing key is ambiguous"
    );
    signature::RsaPublicKeyComponents {
        n: decode(
            key.n
                .as_deref()
                .context("OpenAI identity signing key is invalid")?,
        )?,
        e: decode(
            key.e
                .as_deref()
                .context("OpenAI identity signing key is invalid")?,
        )?,
    }
    .verify(
        &signature::RSA_PKCS1_2048_8192_SHA256,
        message.as_bytes(),
        &decode(sig)?,
    )
    .map_err(|_| anyhow::anyhow!("OpenAI identity signature did not verify"))?;
    let claims: Claims = parse(&decode(claims)?)?;
    let audience = match claims.aud {
        Audience::One(aud) => aud == client,
        Audience::Many(aud) => {
            aud.iter().any(|a| a == client)
                && (aud.len() == 1 || claims.azp.as_deref() == Some(client))
        }
    };
    ensure!(
        claims.iss == ISSUER
            && !claims.sub.is_empty()
            && audience
            && claims.azp.as_deref().is_none_or(|p| p == client)
            && claims.nonce.as_bytes().ct_eq(nonce.as_bytes()).into()
            && claims.exp > now
            && claims.nbf.is_none_or(|nbf| nbf <= now),
        "OpenAI identity claims did not verify"
    );
    Ok(claims.sub)
}

struct Callback {
    code: Option<String>,
    client: Option<String>,
    declined: bool,
}

fn read_callback(stream: &mut TcpStream, state: &str, deadline: Instant) -> Result<Callback> {
    let deadline = deadline.min(Instant::now() + Duration::from_secs(2));
    let mut bytes = Vec::new();
    let headers = loop {
        stream.set_read_timeout(Some(remaining(deadline)?.max(Duration::from_millis(1))))?;
        let mut chunk = [0; 1024];
        let n = stream.read(&mut chunk)?;
        ensure!(n > 0, "incomplete OAuth callback");
        bytes.extend_from_slice(&chunk[..n]);
        ensure!(
            bytes.len() <= 16 * 1024,
            "OAuth callback exceeds the size limit"
        );
        if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            break std::str::from_utf8(&bytes[..end]).context("invalid OAuth callback")?;
        }
    };
    let request = headers
        .split("\r\n")
        .next()
        .context("invalid OAuth callback")?;
    let mut parts = request.split(' ');
    ensure!(parts.next() == Some("GET"), "invalid OAuth callback method");
    let (path, query) = parts
        .next()
        .and_then(|target| target.split_once('?'))
        .context("invalid OAuth callback URL")?;
    ensure!(
        path == CALLBACK
            && matches!(parts.next(), Some("HTTP/1.1" | "HTTP/1.0"))
            && parts.next().is_none(),
        "invalid OAuth callback target"
    );
    let (mut returned_state, mut code, mut client, mut error) = (None, None, None, None);
    for (name, value) in form_urlencoded::parse(query.as_bytes()) {
        let field = match name.as_ref() {
            "state" => &mut returned_state,
            "code" => &mut code,
            "client_id" => &mut client,
            "error" => &mut error,
            _ => continue,
        };
        ensure!(
            field.replace(value.into_owned()).is_none(),
            "duplicate OAuth callback field"
        );
    }
    ensure!(
        returned_state.is_some_and(|s| s.as_bytes().ct_eq(state.as_bytes()).into()),
        "invalid OAuth callback state"
    );
    Ok(Callback {
        code,
        client,
        declined: error.is_some(),
    })
}

fn respond(stream: &mut TcpStream, status: &str, message: &str) {
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'\r\n\r\n{message}",
        message.len()
    );
}

fn wait_callback(
    listener: &TcpListener,
    state: &str,
    deadline: Instant,
) -> Result<(TcpStream, Callback)> {
    listener.set_nonblocking(true)?;
    loop {
        let left = remaining(deadline)?;
        match listener.accept() {
            Ok((mut stream, _)) => {
                stream.set_nonblocking(false)?;
                match read_callback(&mut stream, state, deadline) {
                    Ok(callback) => return Ok((stream, callback)),
                    Err(_) => respond(
                        &mut stream,
                        "400 Bad Request",
                        "Invalid Pandaemon authorization callback.",
                    ),
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(left.min(Duration::from_millis(50)))
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => bail!("OpenAI authorization callback is unavailable"),
        }
    }
}

/// Start browser authorization and flush exactly one JSON line before waiting for the local callback.
pub fn login_openai(home: &Path, stdout: impl Write) -> Result<()> {
    login_with_timeout(home, stdout, LOGIN_TIMEOUT)
}

fn login_with_timeout(home: &Path, mut stdout: impl Write, timeout: Duration) -> Result<()> {
    let store = Store::checked(home, true)?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .context("could not start OpenAI authorization callback")?;
    let redirect = format!(
        "http://127.0.0.1:{}{CALLBACK}",
        listener.local_addr()?.port()
    );
    let state = B64.encode(random::<32>()?);
    let generation = random::<32>()?;
    let nonce = B64.encode(random::<32>()?);
    let verifier = B64.encode(random::<32>()?);
    let challenge = B64.encode(Sha256::digest(verifier.as_bytes()));
    // Resume this installation's OAuth registration without disclosing an ID-token hint.
    let (prior, host) = {
        let _guard = store.lock()?;
        let prior = Credential::read(&store)?;
        let host = match &prior {
            Some(record) => record.host_id.clone(),
            None => host_id()?,
        };
        store.write(PENDING, &generation)?;
        (prior, host)
    };
    let known_client = prior.as_ref().map(|c| c.client_id.as_str());
    let mut fields = vec![
        ("client_id", known_client.unwrap_or(DYNAMIC_CLIENT)),
        ("ext_agent_host_id", &host),
        ("response_type", "code"),
        ("redirect_uri", &redirect),
        ("scope", SCOPES),
        ("resource", RESOURCE),
        ("state", &state),
        ("nonce", &nonce),
        ("code_challenge_method", "S256"),
        ("code_challenge", &challenge),
    ];
    if known_client.is_none() {
        fields.push(("agent_name_hint", "Pandaemon"));
    }
    let url = format!("{AUTHORIZE}?{}", form(&fields));
    let result = (|| {
        // The PKCE browser flow does not use a user-entry code. Never print the callback code.
        writeln!(stdout, "{}", serde_json::json!({"url": url, "code": null}))?;
        stdout.flush()?;
        let deadline = Instant::now() + timeout;
        let (mut browser, callback) = wait_callback(&listener, &state, deadline)?;
        let done = (|| {
            ensure!(
                store.read(PENDING)?.as_deref() == Some(generation.as_slice()),
                "OpenAI authorization was canceled or superseded"
            );
            ensure!(!callback.declined, "OpenAI authorization was declined");
            let client = match (known_client, callback.client.as_deref()) {
                (Some(known), Some(returned)) if known != returned => {
                    bail!("OpenAI OAuth registration did not match")
                }
                (Some(known), _) => known,
                (None, Some(returned)) => returned,
                _ => bail!("OpenAI did not return an OAuth client ID"),
            };
            ensure!(
                valid_client(client),
                "OpenAI returned an invalid OAuth client ID"
            );
            let code = callback
                .code
                .as_deref()
                .filter(|code| valid_header(code))
                .context("OpenAI did not return a valid authorization code")?;
            let reply = exchange(
                &[
                    ("grant_type", "authorization_code"),
                    ("client_id", client),
                    ("code", code),
                    ("code_verifier", &verifier),
                    ("redirect_uri", &redirect),
                    ("resource", RESOURCE),
                ],
                deadline,
            )?;
            let id = reply
                .id_token
                .as_deref()
                .context("OpenAI did not return an identity token")?;
            let keys = parse(&http(JWKS, None, deadline)?)?;
            let now = now_ms()?;
            let subject = verify_id(id, keys, client, &nonce, now / 1000)?;
            ensure!(
                prior.as_ref().is_none_or(|p| p.subject == subject),
                "sign out before connecting a different OpenAI account"
            );
            let mut record = Credential {
                host_id: host,
                client_id: client.into(),
                subject,
                access_token: String::new(),
                refresh_token: String::new(),
                expires_at: 0,
                earliest_refresh_at: None,
                scope: String::new(),
            };
            record.apply(reply, now)?;
            let _guard = store.lock()?;
            ensure!(
                store.read(PENDING)?.as_deref() == Some(generation.as_slice()),
                "OpenAI authorization was canceled or superseded"
            );
            remaining(deadline)?;
            store.write(OPENAI, &encode(&record)?)
        })();
        if done.is_ok() {
            respond(
                &mut browser,
                "200 OK",
                "Pandaemon is connected to ChatGPT. You may close this tab.",
            );
        } else {
            respond(
                &mut browser,
                "400 Bad Request",
                "Pandaemon could not finish authorization. Return to Pandaemon for details.",
            );
        }
        done
    })();
    // Best-effort cleanup of our generation, never that of a newer login.
    if let Ok(_guard) = store.lock()
        && store.read(PENDING).ok().flatten().as_deref() == Some(generation.as_slice())
    {
        let _ = store.remove(PENDING);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_private_and_status_does_not_expose_them() -> Result<()> {
        let home = tempfile::tempdir()?;
        let home = home.path();
        let key = "example-key-not-real";
        assert!(!secrets(home).exists());
        assert_eq!(status(home)?["jev"]["ready"], false);
        assert!(!secrets(home).exists());
        for provider in ["jev", "deepseek"] {
            set_key(home, provider, format!("{key}\r\n").as_bytes())?;
            assert_eq!(status(home)?[provider]["ready"], true);
            assert!(!status(home)?.to_string().contains(key));
            assert!(set_key(home, provider, b"invalid\nkey".as_slice()).is_err());
            assert_eq!(status(home)?[provider]["ready"], true);
        }
        let dir = secrets(home);
        assert_eq!(fs::metadata(&dir)?.mode() & 0o777, 0o700);
        for name in [JEV, DEEPSEEK, ".lock"] {
            assert_eq!(fs::metadata(dir.join(name))?.mode() & 0o777, 0o600);
        }
        for provider in ["jev", "deepseek"] {
            logout(home, provider)?;
            logout(home, provider)?;
            assert_eq!(status(home)?[provider]["ready"], false);
        }
        Ok(())
    }

    #[test]
    fn checkout_home_gets_a_separate_external_profile() -> Result<()> {
        let root = tempfile::tempdir()?;
        let repo = root.path().join("repo");
        let home = repo.join(".pandaemon/host");
        let user = root.path().join("user");
        fs::create_dir_all(&home)?;
        fs::write(repo.join(".git"), "gitdir: fake-worktree")?;
        fs::create_dir(&user)?;
        let first = Store::checked_at(&home, Some(&user), false)?;
        assert!(!first.0.exists());
        let second = Store::checked_at(&home, Some(&user), true)?;
        assert_eq!(first.0, second.0);
        assert!(
            second.0.starts_with(
                user.canonicalize()?
                    .join("Library/Application Support/Pandaemon/Profiles")
            )
        );
        assert_eq!(fs::metadata(&second.0)?.mode() & 0o777, 0o700);
        assert!(!home.join("provider-secrets").exists());
        assert!(Store::checked_at(&home, Some(&repo), true).is_err());
        Ok(())
    }

    #[test]
    fn storage_rejects_symlinks_and_unsafe_modes() -> Result<()> {
        use std::os::unix::fs::symlink;
        let home = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        let path = secrets(home.path());
        symlink(outside.path(), &path)?;
        assert!(set_key(home.path(), "jev", b"local-fixture".as_slice()).is_err());
        assert!(status(home.path()).is_err());
        assert!(!outside.path().join(JEV).exists());
        fs::remove_file(path)?;
        let store = Store::checked(home.path(), true)?;
        let outside_file = outside.path().join("fixture");
        fs::write(&outside_file, "unchanged")?;
        symlink(&outside_file, store.0.join(DEEPSEEK))?;
        assert!(status(home.path()).is_err());
        set_key(home.path(), "deepseek", b"replacement".as_slice())?;
        assert_eq!(fs::read_to_string(&outside_file)?, "unchanged");
        fs::set_permissions(store.0.join(DEEPSEEK), fs::Permissions::from_mode(0o644))?;
        assert!(status(home.path()).is_err());
        Ok(())
    }

    #[test]
    fn renewal_is_lazy_serialized_and_preserves_prior_on_failure() -> Result<()> {
        let home = tempfile::tempdir()?;
        let home = home.path();
        let forbidden = |_: &[(&str, &str)], _: Instant| -> Result<TokenReply> {
            panic!("unexpected token exchange")
        };
        assert!(refresh_with(home, forbidden).is_err());
        let store = Store::checked(home, true)?;
        let mut record = Credential {
            host_id: host_id()?,
            client_id: "client-fixture".into(),
            subject: "subject-fixture".into(),
            access_token: "access-fixture".into(),
            refresh_token: "refresh-fixture".into(),
            expires_at: now_ms()? + 240_000,
            earliest_refresh_at: None,
            scope: PLAN_SCOPE.into(),
        };
        {
            let _lock = store.lock()?;
            store.write(OPENAI, &encode(&record)?)?;
            // Check the fast path even while another writer holds the lock.
            refresh_with(home, forbidden)?;
        }
        assert_eq!(status(home)?["openai"]["ready"], true);
        record.expires_at = 0;
        let expired = encode(&record)?;
        store.write(OPENAI, &expired)?;
        assert!(refresh_with(home, |_, _| bail!("simulated transport failure")).is_err());
        assert_eq!(store.read(OPENAI)?.as_deref(), Some(expired.as_slice()));
        refresh_with(home, |fields, _| {
            assert!(fields.contains(&("refresh_token", "refresh-fixture")));
            assert!(fields.contains(&("client_id", "client-fixture")));
            parse(br#"{"expires_in":7200,"token_type":"Bearer","access_token":"new-fixture","refresh_token":"rotated-fixture"}"#)
        })?;
        let renewed = Credential::read(&store)?.context("missing renewed fixture")?;
        assert_eq!(renewed.refresh_token, "rotated-fixture");
        assert_eq!(renewed.scope, PLAN_SCOPE);
        assert_eq!(status(home)?["openai"]["ready"], true);
        assert!(!status(home)?.to_string().contains("fixture"));
        refresh_with(home, forbidden)?;
        logout(home, "openai")?;
        assert!(refresh_with(home, forbidden).is_err());
        Ok(())
    }

    #[test]
    fn login_prints_a_flushed_challenge_and_checks_callback_state() -> Result<()> {
        struct Capture {
            bytes: Vec<u8>,
            sender: std::sync::mpsc::Sender<Vec<u8>>,
        }
        impl Write for Capture {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.bytes.write(bytes)
            }
            fn flush(&mut self) -> io::Result<()> {
                self.sender
                    .send(self.bytes.clone())
                    .map_err(io::Error::other)
            }
        }
        fn callback(addr: &str, path: &str, query: &str) -> Result<String> {
            let mut stream = TcpStream::connect(addr)?;
            stream.set_read_timeout(Some(Duration::from_secs(3)))?;
            write!(
                stream,
                "GET {path}?{query} HTTP/1.1\r\nHost: {addr}\r\n\r\n"
            )?;
            let mut reply = String::new();
            stream.read_to_string(&mut reply)?;
            Ok(reply)
        }
        let home = tempfile::tempdir()?;
        let (sender, receiver) = std::sync::mpsc::channel::<Vec<u8>>();
        let browser = thread::spawn(move || -> Result<()> {
            let line = receiver.recv_timeout(Duration::from_secs(5))?;
            assert_eq!(line.iter().filter(|&&b| b == b'\n').count(), 1);
            let payload: Value = parse(&line)?;
            assert!(payload["code"].is_null());
            let url = payload["url"].as_str().context("missing URL")?;
            let params = url
                .strip_prefix(AUTHORIZE)
                .and_then(|u| u.strip_prefix('?'))
                .context("wrong authorize endpoint")?;
            let params: std::collections::HashMap<_, _> =
                form_urlencoded::parse(params.as_bytes()).collect();
            assert_eq!(params["client_id"], DYNAMIC_CLIENT);
            assert_eq!(params["agent_name_hint"], "Pandaemon");
            assert_eq!(params["code_challenge_method"], "S256");
            assert_eq!(params["code_challenge"].len(), 43);
            assert!(!params.contains_key("code_verifier"));
            assert!(!params.contains_key("id_token_hint"));
            let (addr, _) = params["redirect_uri"]
                .strip_prefix("http://")
                .and_then(|s| s.split_once('/'))
                .context("invalid loopback URL")?;
            assert!(addr.starts_with("127.0.0.1:"));
            assert!(
                callback(addr, CALLBACK, "state=wrong&code=ignored")?.starts_with("HTTP/1.1 400")
            );
            let query = format!("state={}&error=untrusted-details", params["state"]);
            let reply = callback(addr, CALLBACK, &query)?;
            assert!(reply.starts_with("HTTP/1.1 400"));
            assert!(!reply.contains("untrusted-details"));
            Ok(())
        });
        let err = login_with_timeout(
            home.path(),
            Capture {
                bytes: Vec::new(),
                sender,
            },
            Duration::from_secs(5),
        )
        .unwrap_err();
        browser.join().expect("mock browser panicked")?;
        assert_eq!(err.to_string(), "OpenAI authorization was declined");
        assert!(!secrets(home.path()).join(PENDING).exists());
        assert!(!secrets(home.path()).join(OPENAI).exists());
        Ok(())
    }

    #[test]
    fn callback_wait_has_a_deadline() -> Result<()> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let result = wait_callback(
            &listener,
            "fixture",
            Instant::now() + Duration::from_millis(10),
        );
        assert_eq!(
            result.err().context("unexpected success")?.to_string(),
            "OpenAI authorization timed out"
        );
        Ok(())
    }
}
