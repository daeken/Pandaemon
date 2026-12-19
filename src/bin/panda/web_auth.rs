//! Authentication for the bookmarkable, fixed-origin local web listener.
use anyhow::{Context, Result, anyhow, ensure};
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
    signature,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

pub(super) const PORT: u16 = 17451;
pub(super) const START: &str = "/api/auth/start";
pub(super) const FINISH: &str = "/api/auth/finish";
const DOMAIN: &str = "pandaemon.web.proof.v1:";
const MAX_DEVICES: usize = 16;
const MAX_PENDING: usize = 16;
const MAX_SESSIONS: usize = 64;
const MAX_FILE: u64 = 16 * 1024;
const PROOF_TTL: Duration = Duration::from_secs(120);
const SESSION_TTL: Duration = Duration::from_secs(8 * 60 * 60);
const DIALOG_COOLDOWN: Duration = Duration::from_secs(5);

fn random<const N: usize>() -> Result<String> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow!("web authentication entropy unavailable"))?;
    Ok(hex::encode(bytes))
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(digest::digest(&digest::SHA256, bytes))
}

fn hex_bytes<const N: usize>(value: &str) -> Option<[u8; N]> {
    if value.len() != 2 * N
        || !value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let mut bytes = [0; N];
    hex::decode_to_slice(value, &mut bytes).ok()?;
    Some(bytes)
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Device {
    key: String,
    generation: String,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Devices {
    devices: BTreeMap<String, Device>,
}

struct Store(PathBuf);

impl Store {
    fn open(home: &Path) -> Result<Self> {
        let path = home.join("web-devices-v1");
        match DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e).context("create private web device directory"),
        }
        let meta = fs::symlink_metadata(&path)?;
        ensure!(
            meta.is_dir() && owned_mode(&meta, 0o700),
            "web device directory must be owned by this user and mode 0700"
        );
        Ok(Self(path))
    }

    fn read(&self) -> Result<Devices> {
        // Writers atomically replace the database, so readers see a complete old or new version.
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.0.join("devices.json"))
        {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Devices::default()),
            result => result.context("open web device records")?,
        };
        private_file(&file)?;
        let mut bytes = Vec::new();
        file.take(MAX_FILE + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= MAX_FILE,
            "web device file exceeds size limit"
        );
        let records: Devices =
            serde_json::from_slice(&bytes).context("decode web device records")?;
        ensure!(
            records.devices.len() <= MAX_DEVICES,
            "too many web device records"
        );
        for (id, device) in &records.devices {
            ensure!(
                public_key(&device.key).is_some_and(|key| sha256(&key) == *id)
                    && hex_bytes::<16>(&device.generation).is_some(),
                "invalid web device record"
            );
        }
        Ok(records)
    }

    fn update<T>(&self, mutate: impl FnOnce(&mut Devices) -> Result<T>) -> Result<T> {
        // Separate, never-renamed lock inode serializes the CLI and listener's writers.
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.0.join("lock"))?;
        private_file(&lock)?;
        lock.try_lock()
            .context("web device records are busy; retry")?;
        let mut records = self.read()?;
        let result = mutate(&mut records)?;
        let mut file = tempfile::NamedTempFile::new_in(&self.0)?;
        serde_json::to_writer(file.as_file_mut(), &records)?;
        file.as_file().sync_all()?;
        file.persist(self.0.join("devices.json"))?;
        Ok(result)
    }
}

fn owned_mode(meta: &fs::Metadata, mode: u32) -> bool {
    meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o7777 == mode
}

fn private_file(file: &File) -> Result<()> {
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && owned_mode(&meta, 0o600) && meta.nlink() == 1,
        "web device file must be a private mode 0600 regular file"
    );
    Ok(())
}

pub(super) fn list_devices(home: &Path) -> Result<Value> {
    Ok(json!({"devices": Store::open(home)?.read()?.devices.keys().collect::<Vec<_>>()}))
}

pub(super) fn revoke_device(home: &Path, id: &str) -> Result<Value> {
    ensure!(
        hex_bytes::<32>(id).is_some(),
        "expected a device ID from panda web --list-devices"
    );
    Store::open(home)?.update(|records| {
        ensure!(records.devices.remove(id).is_some(), "no such web device");
        Ok(json!({"revoked": id}))
    })
}

fn public_key(text: &str) -> Option<[u8; 65]> {
    hex_bytes(text).filter(|key: &[u8; 65]| key[0] == 4)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    device: String,
    /// Supplied only for a new, explicitly requested enrollment.
    public_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Finish {
    challenge: String,
    signature: String,
}

struct Pending {
    expires: Instant,
    id: String,
    key: String,
    mode: Mode,
}

enum Mode {
    Resume { generation: String },
    Enroll { code: String },
}

struct Session {
    id: String,
    generation: String,
    expires: Instant,
}

#[derive(Default)]
struct State {
    pending: BTreeMap<String, Pending>,
    sessions: BTreeMap<String, Session>,
    dialog: bool,
    next_dialog: Option<Instant>,
}

pub(super) struct Hosted {
    store: Store,
    state: Mutex<State>,
}

#[derive(Debug)]
pub(super) struct AuthError(pub(super) u16, pub(super) &'static str);
type Auth<T> = std::result::Result<T, AuthError>;
const BAD: AuthError = AuthError(400, "invalid authentication request");
const NOT_PAIRED: AuthError = AuthError(401, "browser is not enrolled");
const INVALID_PROOF: AuthError = AuthError(401, "invalid or expired browser proof");
const UNAVAILABLE: AuthError = AuthError(503, "browser authentication unavailable; try again");

impl Hosted {
    pub(super) fn open(home: &Path) -> Result<Self> {
        let store = Store::open(home)?;
        store.read()?;
        Ok(Self {
            store,
            state: Mutex::default(),
        })
    }

    pub(super) fn authorized(&self, header: &str) -> bool {
        let Some(token) = header.strip_prefix("Bearer ").and_then(hex_bytes::<32>) else {
            return false;
        };
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        state
            .sessions
            .retain(|_, entry| Instant::now() < entry.expires);
        let Some(session) = state.sessions.get(&sha256(&token)) else {
            return false;
        };
        self.store.read().is_ok_and(|records| {
            records
                .devices
                .get(&session.id)
                .is_some_and(|device| device.generation == session.generation)
        })
    }

    pub(super) fn handle(&self, route: &str, bytes: &[u8]) -> Auth<Value> {
        self.handle_with(route, bytes, native_approval)
    }

    fn handle_with(
        &self,
        route: &str,
        bytes: &[u8],
        approve: impl FnOnce(&str) -> bool,
    ) -> Auth<Value> {
        match route {
            START => self.start(serde_json::from_slice(bytes).map_err(|_| BAD)?),
            FINISH => self.finish(serde_json::from_slice(bytes).map_err(|_| BAD)?, approve),
            _ => unreachable!(),
        }
    }

    fn start(&self, request: Start) -> Auth<Value> {
        if hex_bytes::<32>(&request.device).is_none() {
            return Err(BAD);
        }
        let records = self.store.read().map_err(|_| UNAVAILABLE)?;
        let (key, mode, code) = match request.public_key {
            Some(key) => {
                if !public_key(&key).is_some_and(|raw| sha256(&raw) == request.device) {
                    return Err(BAD);
                }
                if records.devices.contains_key(&request.device) {
                    return Err(AuthError(
                        409,
                        "browser is already enrolled; reload to connect",
                    ));
                }
                if records.devices.len() >= MAX_DEVICES {
                    return Err(AuthError(
                        409,
                        "browser limit reached; revoke a device in the local CLI",
                    ));
                }
                let code = random::<5>().map_err(|_| UNAVAILABLE)?.to_ascii_uppercase();
                let code = format!("{}-{}", &code[..5], &code[5..]);
                (key, Mode::Enroll { code: code.clone() }, Some(code))
            }
            None => {
                let device = records.devices.get(&request.device).ok_or(NOT_PAIRED)?;
                (
                    device.key.clone(),
                    Mode::Resume {
                        generation: device.generation.clone(),
                    },
                    None,
                )
            }
        };
        let challenge = random::<32>().map_err(|_| UNAVAILABLE)?;
        let mut state = self.state.lock().map_err(|_| UNAVAILABLE)?;
        let now = Instant::now();
        state.pending.retain(|_, entry| now < entry.expires);
        // No eviction: an unrelated client cannot push a valid displayed code out of the queue.
        if state.pending.len() >= MAX_PENDING {
            return Err(AuthError(
                503,
                "too many outstanding browser proofs; wait and retry",
            ));
        }
        state.pending.insert(
            challenge.clone(),
            Pending {
                expires: now + PROOF_TTL,
                id: request.device,
                key,
                mode,
            },
        );
        Ok(json!({"challenge": challenge, "code": code}))
    }

    fn finish(&self, request: Finish, approve: impl FnOnce(&str) -> bool) -> Auth<Value> {
        if hex_bytes::<32>(&request.challenge).is_none() {
            return Err(BAD);
        }
        let sig = hex_bytes::<64>(&request.signature).ok_or(BAD)?;
        let pending = self
            .state
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .pending
            .remove(&request.challenge)
            .ok_or(INVALID_PROOF)?;
        if Instant::now() >= pending.expires {
            return Err(INVALID_PROOF);
        }
        let key = public_key(&pending.key).ok_or(INVALID_PROOF)?;
        signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, key)
            .verify(format!("{DOMAIN}{}", request.challenge).as_bytes(), &sig)
            .map_err(|_| INVALID_PROOF)?;
        let generation = match pending.mode {
            Mode::Resume { generation } => {
                let records = self.store.read().map_err(|_| UNAVAILABLE)?;
                if !records
                    .devices
                    .get(&pending.id)
                    .is_some_and(|device| device.generation == generation)
                {
                    return Err(NOT_PAIRED);
                }
                generation
            }
            Mode::Enroll { code } => {
                let mut state = self.state.lock().map_err(|_| UNAVAILABLE)?;
                if state.dialog
                    || state
                        .next_dialog
                        .is_some_and(|after| Instant::now() < after)
                {
                    return Err(AuthError(
                        503,
                        "another approval is open or just ended; start again in a moment",
                    ));
                }
                state.dialog = true;
                drop(state);
                let approved = approve(&code);
                let mut state = self.state.lock().map_err(|_| UNAVAILABLE)?;
                state.dialog = false;
                state.next_dialog = Some(Instant::now() + DIALOG_COOLDOWN);
                drop(state);
                if !approved {
                    return Err(AuthError(403, "native approval denied or unavailable"));
                }
                if Instant::now() >= pending.expires {
                    return Err(INVALID_PROOF);
                }
                let generation = random::<16>().map_err(|_| UNAVAILABLE)?;
                self.store
                    .update(|records| {
                        ensure!(records.devices.len() < MAX_DEVICES, "browser limit reached");
                        ensure!(
                            !records.devices.contains_key(&pending.id),
                            "browser is already enrolled"
                        );
                        records.devices.insert(
                            pending.id.clone(),
                            Device {
                                key: pending.key,
                                generation: generation.clone(),
                            },
                        );
                        Ok(())
                    })
                    .map_err(|_| UNAVAILABLE)?;
                generation
            }
        };
        let token = random::<32>().map_err(|_| UNAVAILABLE)?;
        let raw = hex_bytes::<32>(&token).ok_or(UNAVAILABLE)?;
        let mut state = self.state.lock().map_err(|_| UNAVAILABLE)?;
        let now = Instant::now();
        state.sessions.retain(|_, session| now < session.expires);
        // A caller without proof cannot fill this table or evict authenticated sessions.
        if state.sessions.len() >= MAX_SESSIONS {
            // Rotate out the oldest valid session; its tab can prove again if needed.
            if let Some(oldest) = state
                .sessions
                .iter()
                .min_by_key(|(_, s)| s.expires)
                .map(|(key, _)| key.clone())
            {
                state.sessions.remove(&oldest);
            }
        }
        state.sessions.insert(
            sha256(&raw),
            Session {
                id: pending.id,
                generation,
                expires: now + SESSION_TTL,
            },
        );
        Ok(json!({"token": token}))
    }
}

#[cfg(target_os = "macos")]
fn native_approval(code: &str) -> bool {
    use std::{
        process::{Command, Stdio},
        thread,
    };
    // Only our internally formatted, fixed-alphabet code is included in the script.
    // No Terminal or System Events. Default and Escape are both Deny, not Approve.
    let script = format!(
        concat!(
            "set reply to display dialog \"Compare this code with the Pandaemon browser tab you just asked to pair: {0}. Approve only if it matches exactly.\" ",
            "with title \"Pandaemon browser pairing\" buttons {{\"Deny\", \"Approve\"}} default button \"Deny\" cancel button \"Deny\" giving up after 45\n",
            "if gave up of reply or button returned of reply is not \"Approve\" then error number -128"
        ),
        code
    );
    let Ok(mut child) = Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + Duration::from_secs(50);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn native_approval(_: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};

    fn key() -> EcdsaKeyPair {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap()
    }

    fn start(auth: &Hosted, key: &EcdsaKeyPair, enroll: bool) -> Auth<Value> {
        let raw = key.public_key().as_ref();
        let payload =
            json!({"device": sha256(raw), "public_key": enroll.then(|| hex::encode(raw))});
        auth.handle_with(START, payload.to_string().as_bytes(), |_| {
            panic!("start must not prompt")
        })
    }

    fn finish(
        auth: &Hosted,
        key: &EcdsaKeyPair,
        start: &Value,
        allow: impl FnOnce(&str) -> bool,
    ) -> Auth<Value> {
        let challenge = start["challenge"].as_str().unwrap();
        let signature = key
            .sign(
                &SystemRandom::new(),
                format!("{DOMAIN}{challenge}").as_bytes(),
            )
            .unwrap();
        let payload = json!({"challenge": challenge, "signature": hex::encode(signature)});
        auth.handle_with(FINISH, payload.to_string().as_bytes(), allow)
    }

    fn no_prompt(_: &str) -> bool {
        panic!("did not expect a GUI approval")
    }
    fn bearer(value: &Value) -> String {
        format!("Bearer {}", value["token"].as_str().unwrap())
    }

    #[test]
    fn verifies_webcrypto_p256_raw_key_and_signature() {
        // Fixture generated with Node WebCrypto from a disposable, nonextractable
        // key; only the standardized public key and signature encodings remain.
        let key = public_key("0432d555a37f3606b1d830fb634df316ce60017ea07dac939b18f5e6552804fbed6cbf4f42aede90baf4b6ec8d46d7a1ac3ef77240d39620c1bda9b684fbf81451").unwrap();
        let sig = hex_bytes::<64>("681b4bd3b034911e00e26e17833a731c65852321f3ef4621e67eb007a22d4d170ac9205675324b85cbcf7d8f50cbb7906e2e9b6894e602f11dea3b80245767ab").unwrap();
        signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, key)
            .verify(format!("{DOMAIN}{}", "ab".repeat(32)).as_bytes(), &sig)
            .unwrap();
    }

    #[test]
    fn device_restart_revocation_and_fresh_enrollment() -> Result<()> {
        let home = tempfile::tempdir()?;
        let other_home = tempfile::tempdir()?;
        let first = Hosted::open(home.path())?;
        let key = key();
        let id = sha256(key.public_key().as_ref());
        assert_eq!(start(&first, &key, false).unwrap_err().0, 401);
        let pending = start(&first, &key, true).unwrap();
        assert_eq!(pending["code"].as_str().unwrap().len(), 11);
        assert_eq!(list_devices(home.path())?, json!({"devices": []}));
        let first_token = bearer(
            &finish(&first, &key, &pending, |code| {
                assert_eq!(pending["code"], code);
                true
            })
            .unwrap(),
        );
        assert!(first.authorized(&first_token));
        assert_eq!(
            finish(&first, &key, &pending, no_prompt).unwrap_err().0,
            401
        );
        assert_eq!(list_devices(home.path())?, json!({"devices": [&id]}));
        assert_eq!(list_devices(other_home.path())?, json!({"devices": []}));
        let disk = fs::read_to_string(first.store.0.join("devices.json"))?;
        assert!(!disk.contains(first_token.strip_prefix("Bearer ").unwrap()));
        assert!(!disk.contains(pending["code"].as_str().unwrap()));
        assert!(!disk.contains(pending["challenge"].as_str().unwrap()));

        let restarted = Hosted::open(home.path())?;
        assert!(!restarted.authorized(&first_token));
        let proof = start(&restarted, &key, false).unwrap();
        let new_token = bearer(&finish(&restarted, &key, &proof, no_prompt).unwrap());
        assert!(restarted.authorized(&new_token));
        let pending = start(&restarted, &key, false).unwrap();
        revoke_device(home.path(), &id)?;
        assert!(!first.authorized(&first_token));
        assert!(!restarted.authorized(&new_token));
        assert_eq!(
            finish(&restarted, &key, &pending, no_prompt).unwrap_err().0,
            401
        );
        let pending = start(&restarted, &key, true).unwrap();
        let reapproved = bearer(&finish(&restarted, &key, &pending, |_| true).unwrap());
        assert!(restarted.authorized(&reapproved));
        assert!(!restarted.authorized(&new_token));
        assert!(!first.authorized(&first_token));
        restarted
            .state
            .lock()
            .unwrap()
            .sessions
            .values_mut()
            .for_each(|s| s.expires = Instant::now());
        assert!(!restarted.authorized(&reapproved));
        Ok(())
    }

    #[test]
    fn denial_wrong_key_expiry_and_bounds_do_not_enroll() -> Result<()> {
        let home = tempfile::tempdir()?;
        let auth = Hosted::open(home.path())?;
        let browser = key();
        let other = key();
        let p = start(&auth, &browser, true).unwrap();
        assert_eq!(finish(&auth, &other, &p, no_prompt).unwrap_err().0, 401);
        assert_eq!(finish(&auth, &browser, &p, no_prompt).unwrap_err().0, 401);
        let p = start(&auth, &browser, true).unwrap();
        assert_eq!(finish(&auth, &browser, &p, |_| false).unwrap_err().0, 403);
        let p = start(&auth, &browser, true).unwrap();
        assert_eq!(finish(&auth, &browser, &p, no_prompt).unwrap_err().0, 503);
        let p = start(&auth, &browser, true).unwrap();
        auth.state
            .lock()
            .unwrap()
            .pending
            .values_mut()
            .for_each(|p| p.expires = Instant::now());
        assert_eq!(finish(&auth, &browser, &p, no_prompt).unwrap_err().0, 401);
        for _ in 0..MAX_PENDING {
            start(&auth, &browser, true).unwrap();
        }
        assert_eq!(start(&auth, &browser, true).unwrap_err().0, 503);
        assert_eq!(list_devices(home.path())?, json!({"devices": []}));
        Ok(())
    }

    #[test]
    fn store_fails_closed_on_public_permissions_and_symlinks() -> Result<()> {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let home = tempfile::tempdir()?;
        let auth = Hosted::open(home.path())?;
        let key = key();
        let p = start(&auth, &key, true).unwrap();
        let token = bearer(&finish(&auth, &key, &p, |_| true).unwrap());
        let database = auth.store.0.join("devices.json");
        assert!(owned_mode(&fs::metadata(&database)?, 0o600));
        assert!(owned_mode(&fs::metadata(&auth.store.0)?, 0o700));
        fs::set_permissions(&database, fs::Permissions::from_mode(0o644))?;
        assert!(Hosted::open(home.path()).is_err());
        assert!(!auth.authorized(&token));
        let moved = auth.store.0.join("moved");
        fs::rename(&database, &moved)?;
        fs::set_permissions(&moved, fs::Permissions::from_mode(0o600))?;
        symlink(&moved, &database)?;
        assert!(Hosted::open(home.path()).is_err());
        assert!(!auth.authorized(&token));
        Ok(())
    }
}
