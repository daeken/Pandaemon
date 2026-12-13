//! The release journal is the local control plane. Both the recovery CLI and the
//! supervisor take the same short lock for read-modify-write. No lock is held
//! across a server operation, including a drain or a readiness probe.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Release {
    pub sha256: String,
    pub source: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Idle,
    Starting,
    Running,
    Rehearsing,
    Draining,
    Preparing,
    StartingTrial,
    Trial,
    Recovery,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Queued,
    Pending,
    Confirmed,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Receipt {
    pub id: String,
    pub release: Release,
    pub card: Option<String>,
    pub outcome: Outcome,
    pub reason: Option<String>,
    pub log: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Journal {
    pub phase: Phase,
    pub generation: u64,
    pub pid: Option<u32>,
    pub confirmed: Option<Release>,
    pub fallback: Option<Release>,
    pub pending: Option<String>,
    pub rejected: BTreeSet<String>,
    pub deployments: BTreeMap<String, Receipt>,
    pub last_error: Option<String>,
    // Block ordinary deploys after an unproven pre-admission restore. Only
    // operator reconciliation can make this data eligible for live use again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) restore_blocked: bool,
    pub crashes: Vec<u64>,
    #[serde(default)]
    pub imported: BTreeSet<String>,
}

impl Journal {
    pub fn pending(&self) -> Option<&Receipt> {
        self.pending
            .as_ref()
            .and_then(|id| self.deployments.get(id))
    }

    pub(crate) fn reject(&mut self, reason: String, quarantine: bool) {
        let id = self.pending.take().expect("a deployment is in progress");
        let receipt = self.deployments.get_mut(&id).unwrap();
        receipt.outcome = Outcome::Failed;
        receipt.reason = Some(reason.clone());
        self.last_error = Some(reason);
        if quarantine {
            self.rejected.insert(receipt.release.sha256.clone());
            if self.fallback.as_ref() == Some(&receipt.release) {
                self.fallback = None;
            }
        }
    }
}

pub fn open_home(home: Option<PathBuf>) -> Result<PathBuf> {
    let path = home
        .or_else(|| std::env::var_os("PANDAEMON_HOME").map(PathBuf::from))
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|h| PathBuf::from(h).join("Library/Application Support/Pandaemon"))
        })
        .context("supply --home or set HOME")?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&path)?;
    path.canonicalize().context("resolve Pandaemon home")
}

pub(crate) fn lock_file(path: &Path) -> Result<File> {
    Ok(OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?)
}

pub fn read(home: &Path) -> Result<Journal> {
    let bytes = match fs::read(home.join("journal.json")) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Journal::default()),
        r => r?,
    };
    let j: Journal = serde_json::from_slice(&bytes)
        .context("invalid release journal; preserving it for repair")?;
    ensure!(
        j.pending.is_none() || j.pending().is_some(),
        "journal references a missing deployment"
    );
    Ok(j)
}

pub(crate) fn change<T>(home: &Path, edit: impl FnOnce(&mut Journal) -> Result<T>) -> Result<T> {
    let lock = lock_file(&home.join("journal.lock"))?;
    lock.lock()?;
    let mut j = read(home)?;
    let value = edit(&mut j)?;
    let mut file = tempfile::NamedTempFile::new_in(home)?;
    serde_json::to_writer_pretty(&mut file, &j)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    file.persist(home.join("journal.json"))?;
    File::open(home)?.sync_all()?;
    Ok(value)
}

pub fn supervisor_running(home: &Path) -> Result<bool> {
    match lock_file(&home.join("supervisor.lock"))?.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(fs::TryLockError::WouldBlock) => Ok(true),
        Err(e) => Err(e.into()),
    }
}

fn valid_digest(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

pub(crate) fn verified(home: &Path, release: &Release) -> Result<PathBuf> {
    ensure!(valid_digest(&release.sha256), "invalid release digest");
    let exe = home
        .join("releases")
        .join(&release.sha256)
        .join("panda-server");
    ensure!(
        exe.symlink_metadata()?.is_file() && crate::digest(&exe)? == release.sha256,
        "staged executable digest mismatch"
    );
    Ok(exe)
}

/// Copy to a private directory, hash the copy, then atomically publish once.
pub fn stage(
    home: &Path,
    binary: &Path,
    source: String,
    expected: Option<&str>,
) -> Result<Release> {
    ensure!(!source.trim().is_empty(), "source revision is required");
    let info = binary.metadata()?;
    ensure!(
        info.is_file() && info.permissions().mode() & 0o111 != 0,
        "expected an executable file"
    );
    let releases = home.join("releases");
    fs::create_dir_all(&releases)?;
    let tmp = tempfile::tempdir_in(&releases)?;
    let copy = tmp.path().join("panda-server");
    fs::copy(binary, &copy)?;
    fs::set_permissions(&copy, Permissions::from_mode(0o500))?;
    File::open(&copy)?.sync_all()?;
    File::open(tmp.path())?.sync_all()?;
    let sha256 = crate::digest(&copy)?;
    if let Some(expected) = expected {
        ensure!(expected == sha256, "build digest does not match --sha256");
    }
    let dest = releases.join(&sha256);
    if let Err(err) = fs::rename(tmp.path(), &dest)
        && !dest.is_dir()
    {
        return Err(err.into());
    }
    File::open(&releases)?.sync_all()?;
    let release = Release { sha256, source };
    verified(home, &release)?;
    Ok(release)
}

/// A rollback takes the same path through rehearsal and admission as a new
/// deploy. Recording a receipt never requires a response from the live server.
pub fn submit(
    home: &Path,
    id: String,
    release: Option<Release>,
    card: Option<String>,
    retry: bool,
) -> Result<Receipt> {
    ensure!(
        !id.is_empty()
            && id.len() <= 100
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
        "use 1-100 letters, digits, - or _ for the deployment ID"
    );
    change(home, |j| {
        if let Some(existing) = j.deployments.get(&id) {
            return Ok(existing.clone());
        }
        ensure!(j.pending.is_none(), "another deployment is in progress");
        let release = release
            .or_else(|| j.fallback.clone())
            .context("no retained fallback")?;
        if j.rejected.contains(&release.sha256) && !retry {
            bail!("quarantined build; use --retry with a new deployment ID to retry explicitly");
        }
        ensure!(
            j.confirmed
                .as_ref()
                .is_none_or(|r| r.sha256 != release.sha256)
                || j.phase == Phase::Recovery,
            "build is already confirmed"
        );
        let receipt = Receipt {
            log: format!("logs/deploy-{id}.log"),
            id: id.clone(),
            release,
            card,
            outcome: Outcome::Queued,
            reason: None,
        };
        j.pending = Some(id.clone());
        j.deployments.insert(id, receipt.clone());
        Ok(receipt)
    })
}
