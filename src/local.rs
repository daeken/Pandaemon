//! Temporary local transport for the two board operations used in the recovery
//! exercise. Each client owns a private reply directory. Renaming the request
//! claims it once, and a generation change invalidates undelivered work.
//! The deployment journal is independent of this transport.
use crate::{
    child::Server,
    protocol::{Reply, Request},
    releases,
};
use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::Path,
    thread::sleep,
    time::{Duration, Instant, SystemTime},
};

#[derive(Serialize, Deserialize)]
struct Envelope {
    generation: u64,
    expires: SystemTime,
    request: Request,
}

fn send(dir: &Path, filename: &str, value: &impl Serialize) -> Result<()> {
    let file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(file.as_file(), value)?;
    file.persist(dir.join(filename))?;
    Ok(())
}

pub fn board(home: &Path, request: Request) -> Result<serde_json::Value> {
    ensure!(releases::supervisor_running(home)?, "supervisor is offline");
    let generation = releases::read(home)?.generation;
    let dir = tempfile::tempdir_in(home.join("clients"))?;
    let timeout = Duration::from_secs(10);
    let deadline = Instant::now() + timeout;
    let envelope = Envelope {
        generation,
        expires: SystemTime::now() + timeout,
        request,
    };
    send(dir.path(), "request", &envelope)?;
    while Instant::now() < deadline {
        match fs::read(dir.path().join("reply")) {
            Ok(bytes) => match serde_json::from_slice(&bytes)? {
                Reply::Card(value) => return Ok(value),
                Reply::Error(e) => bail!("{e}"),
                _ => bail!("invalid board reply"),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => sleep(Duration::from_millis(10)),
            Err(e) => return Err(e.into()),
        }
    }
    bail!("board response timed out; check the current revision before retrying")
}

pub(crate) fn serve(
    home: &Path,
    mut server: Option<&mut Server>,
    generation: u64,
    timeout: Duration,
) -> Result<()> {
    for client in fs::read_dir(home.join("clients"))? {
        let client = client?;
        if !client.file_type()?.is_dir() {
            continue;
        }
        let path = client.path();
        let claimed = path.join("claimed");
        if fs::rename(path.join("request"), &claimed).is_err() {
            continue;
        }
        let Ok(bytes) = fs::read(&claimed) else {
            continue;
        };
        let Ok(msg) = serde_json::from_slice::<Envelope>(&bytes) else {
            continue;
        };
        let reply = match server.as_deref_mut() {
            None => Reply::Error("no active server".into()),
            _ if msg.generation != generation || msg.expires < SystemTime::now() => {
                Reply::Error("stale board request, refresh and try again".into())
            }
            Some(s)
                if matches!(
                    msg.request,
                    Request::Show
                        | Request::Edit { .. }
                        | Request::Board
                        | Request::Add { .. }
                        | Request::Update { .. }
                        | Request::History { .. }
                        | Request::Ask { .. }
                        | Request::Bootstrap
                        | Request::Agent(_)
                ) =>
            {
                s.exchange(msg.request, timeout)?
            }
            _ => Reply::Error("unsupported board operation".into()),
        };
        // A disconnected client must not make an acknowledged edit run twice.
        if let Err(e) = send(&path, "reply", &reply) {
            eprintln!("client disconnected: {e}");
        }
    }
    Ok(())
}
