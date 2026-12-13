//! Trusted local workspaces. This is not a sandbox: shell code can access the
//! user's filesystem, environment and credentials. Never use for untrusted code.
//! A session binding is only transport; the server must authenticate every tool
//! call and derive its card and permissions from the server-issued session.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
};

const OUTPUT_LIMIT: usize = 256 * 1024;

#[derive(Clone, Debug)]
pub struct SessionBinding {
    /// Absolute path to the server's `panda` executable.
    pub panda: PathBuf,
    /// Local dispatcher endpoint, interpreted by that executable.
    pub socket: PathBuf,
    /// Server-issued, revocable session credential. Never persisted here.
    pub session: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct BashResult {
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

/// The worker never retries a pending operation automatically.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OperationStatus {
    Pending,
    Completed(BashResult),
}

#[derive(Serialize, Deserialize)]
struct Registration {
    repo: PathBuf,
    common_dir: PathBuf,
    card: i64,
    base: String,
    base_commit: String,
    git_ref: String,
    active: bool,
}

#[derive(Serialize, Deserialize)]
struct Operation {
    id: String,
    request_hash: String,
    result: Option<BashResult>,
}

pub struct Workspace {
    base_commit: String,
    path: PathBuf,
    dir: PathBuf,
    repo: PathBuf,
    git_ref: String,
}

fn hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn sync_dir(path: &Path) -> Result<()> {
    File::open(path)?.sync_all()?;
    Ok(())
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let parent = path.parent().context("record has no parent")?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut temp, value)?;
    temp.write_all(b"\n")?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    sync_dir(parent)
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    Ok(serde_json::from_reader(File::open(path)?)?)
}

fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()?;
    ensure!(
        output.status.success(),
        "git {} failed: {}",
        args.first().unwrap_or(&""),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim_end().to_owned())
}

fn common_dir(repo: &Path) -> Result<PathBuf> {
    let output = git(repo, &["rev-parse", "--git-common-dir"])?;
    Ok(repo.join(output).canonicalize()?)
}

fn lock(dir: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("lock"))?;
    file.lock()?;
    Ok(file)
}

impl Workspace {
    /// Each checked revision gets a distinct registration. This lets a failed
    /// verification be retried on corrected input without losing the old tree.
    pub fn open_pinned(root: &Path, repo: &Path, card: i64, sha: &str) -> Result<Self> {
        ensure!(
            matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit()),
            "expected a full commit ID"
        );
        let sha = sha.to_ascii_lowercase();
        Self::open(&root.join("revisions").join(&sha), repo, card, &sha)
    }

    /// Open or create a registered worktree. A given card's repo and base are
    /// immutable. Dirty work remains in place when this object is dropped.
    pub fn open(root: &Path, repo: &Path, card: i64, base: &str) -> Result<Self> {
        ensure!(card > 0 && !base.is_empty(), "invalid card or base");
        fs::create_dir_all(root)?;
        let root = root.canonicalize()?;
        let repo = repo.canonicalize()?;
        let common = common_dir(&repo).context("not a Git repository")?;
        let dir = root.join(format!("card-{card}"));
        fs::create_dir_all(&dir)?;
        sync_dir(&root)?;
        let guard = lock(&dir)?;
        let ops = dir.join("operations");
        fs::create_dir_all(&ops)?;
        let path = dir.join("worktree");
        let registration_path = dir.join("registration.json");
        let registration: Registration = if registration_path.exists() {
            let reg: Registration = read_json(&registration_path)?;
            ensure!(reg.active, "workspace was cleaned up");
            ensure!(
                reg.repo == repo
                    && reg.common_dir == common
                    && reg.card == card
                    && reg.base == base,
                "workspace registration does not match repo, card, or base"
            );
            reg
        } else {
            ensure!(!path.exists(), "unregistered worktree path already exists");
            let base_commit = git(
                &repo,
                &[
                    "rev-parse",
                    "--verify",
                    "--end-of-options",
                    &format!("{base}^{{commit}}"),
                ],
            )?;
            let git_ref = format!(
                "refs/pandaemon/workspaces/{}/{card}",
                hash(root.as_os_str().as_encoded_bytes())
            );
            let reg = Registration {
                repo: repo.clone(),
                common_dir: common.clone(),
                card,
                base: base.to_owned(),
                base_commit,
                git_ref,
                active: true,
            };
            write_json(&registration_path, &reg)?;
            reg
        };
        // The persistent ref protects both the base and later commits from GC.
        if !path.exists() {
            git(
                &repo,
                &[
                    "update-ref",
                    &registration.git_ref,
                    &registration.base_commit,
                ],
            )?;
            let path_arg = path.to_str().context("worktree path is not UTF-8")?;
            git(
                &repo,
                &[
                    "worktree",
                    "add",
                    "--detach",
                    "--",
                    path_arg,
                    &registration.base_commit,
                ],
            )?;
        }
        ensure!(path.is_dir(), "worktree path is not a directory");
        ensure!(
            common_dir(&path)? == common,
            "worktree belongs to another repository"
        );
        let top = git(&path, &["rev-parse", "--show-toplevel"])?;
        ensure!(
            Path::new(&top).canonicalize()? == path.canonicalize()?,
            "invalid worktree root"
        );
        let workspace = Self {
            base_commit: registration.base_commit,
            path,
            dir,
            repo,
            git_ref: registration.git_ref,
        };
        // If interrupted after `git commit` and before update-ref, restore the ref.
        // No Git mutation is safe while an operation's outcome remains unknown.
        if !workspace.has_pending()? {
            workspace.update_ref()?;
        }
        guard.unlock()?;
        Ok(workspace)
    }

    /// Borrow an existing, active workspace under its operation lock, without
    /// creating a worktree, repairing a ref, or reconciling pending operations.
    pub fn with_retained<T>(
        root: &Path,
        repo: &Path,
        card: i64,
        base: &str,
        use_workspace: impl FnOnce(&Path, &str) -> Result<T>,
    ) -> Result<T> {
        let dir = root.join(format!("card-{card}"));
        let path = dir.join("worktree");
        for path in [root, &dir, &path, &dir.join("operations")] {
            ensure!(
                fs::symlink_metadata(path)?.is_dir() && path.canonicalize()? == path,
                "retained workspace directory is not canonical"
            );
        }
        let lock_path = dir.join("lock");
        ensure!(
            fs::symlink_metadata(&lock_path)?.is_file(),
            "invalid workspace lock"
        );
        let guard = OpenOptions::new().read(true).write(true).open(lock_path)?;
        guard
            .try_lock()
            .context("retained workspace operation lock unavailable")?;
        let result = (|| {
            let registration = dir.join("registration.json");
            ensure!(
                fs::symlink_metadata(&registration)?.is_file(),
                "invalid workspace registration"
            );
            let reg: Registration = read_json(&registration)?;
            let expected_ref = format!(
                "refs/pandaemon/workspaces/{}/{card}",
                hash(root.as_os_str().as_encoded_bytes())
            );
            ensure!(
                reg.active
                    && reg.repo == repo
                    && reg.common_dir == common_dir(repo)?
                    && reg.card == card
                    && reg.base == base
                    && reg.base_commit == base
                    && reg.git_ref == expected_ref
                    && common_dir(&path)? == reg.common_dir,
                "retained workspace registration does not match repository, card, or base"
            );
            let workspace = Self {
                base_commit: reg.base_commit,
                path,
                dir,
                repo: repo.to_owned(),
                git_ref: reg.git_ref,
            };
            workspace.ready()?;
            use_workspace(&workspace.path, &workspace.git_ref)
        })();
        guard.unlock()?;
        result
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The exact commit resolved when the worktree was registered, not the
    /// current value of a possibly moving branch supplied to `open`.
    pub fn base_commit(&self) -> &str {
        &self.base_commit
    }

    fn update_ref(&self) -> Result<()> {
        let head = git(&self.path, &["rev-parse", "--verify", "HEAD^{commit}"])?;
        git(&self.repo, &["update-ref", &self.git_ref, &head])?;
        Ok(())
    }

    fn has_pending(&self) -> Result<bool> {
        for entry in fs::read_dir(self.dir.join("operations"))? {
            let entry = entry?;
            if entry.path().extension().is_some_and(|s| s == "json") {
                let record: Operation = read_json(&entry.path())?;
                if record.result.is_none() {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn ensure_active(&self) -> Result<()> {
        let reg: Registration = read_json(&self.dir.join("registration.json"))?;
        ensure!(reg.active, "workspace was cleaned up");
        Ok(())
    }

    fn ready(&self) -> Result<()> {
        self.ensure_active()?;
        ensure!(
            !self.has_pending()?,
            "an operation has an ambiguous outcome and requires reconciliation"
        );
        Ok(())
    }

    pub fn bash(&self, operation: &str, script: &str) -> Result<BashResult> {
        self.run(operation, script, None)
    }

    pub fn bash_with_session(
        &self,
        operation: &str,
        script: &str,
        session: &SessionBinding,
    ) -> Result<BashResult> {
        self.run(operation, script, Some(session))
    }

    fn run(
        &self,
        operation: &str,
        script: &str,
        session: Option<&SessionBinding>,
    ) -> Result<BashResult> {
        ensure!(!operation.trim().is_empty(), "operation ID is empty");
        let _guard = lock(&self.dir)?;
        self.ensure_active()?;
        let mut request = Sha256::new();
        for part in [
            script.as_bytes(),
            session.map_or(&[][..], |s| s.panda.as_os_str().as_encoded_bytes()),
            session.map_or(&[][..], |s| s.socket.as_os_str().as_encoded_bytes()),
            session.map_or(&[][..], |s| s.session.as_bytes()),
        ] {
            request.update((part.len() as u64).to_be_bytes());
            request.update(part);
        }
        let request_hash = hex::encode(request.finalize());
        let record_path = self
            .dir
            .join("operations")
            .join(format!("{}.json", hash(operation.as_bytes())));
        if record_path.exists() {
            let prior: Operation = read_json(&record_path)?;
            ensure!(
                prior.id == operation && prior.request_hash == request_hash,
                "operation ID reused for a different request"
            );
            return prior
                .result
                .context("operation outcome is ambiguous and requires reconciliation");
        }
        self.ready()?;
        if let Some(binding) = session {
            ensure!(
                binding.panda.is_absolute()
                    && binding.panda.file_name().is_some_and(|n| n == "panda")
                    && binding.panda.is_file(),
                "session panda must be an absolute executable path named panda"
            );
            ensure!(
                binding.socket.is_absolute() && !binding.session.is_empty(),
                "invalid session binding"
            );
        }
        let mut record = Operation {
            id: operation.to_owned(),
            request_hash,
            result: None,
        };
        write_json(&record_path, &record)?;
        let mut command = Command::new("bash");
        command
            .arg("-c")
            .arg(script)
            .current_dir(&self.path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(Stdio::null());
        // Do not let an inherited session accidentally authorize an unbound command.
        command
            .env_remove("PANDA_SESSION")
            .env_remove("PANDA_SOCKET");
        if let Some(binding) = session {
            let mut paths = vec![binding.panda.parent().unwrap().to_path_buf()];
            if let Some(path) = std::env::var_os("PATH") {
                paths.extend(std::env::split_paths(&path));
            }
            command
                .env("PATH", std::env::join_paths(paths)?)
                .env("PANDA_SESSION", &binding.session)
                .env("PANDA_SOCKET", &binding.socket);
        }
        let mut child = command
            .spawn()
            .context("starting bash; operation remains ambiguous")?;
        let stdout = child.stdout.take().context("missing stdout pipe")?;
        let stderr = child.stderr.take().context("missing stderr pipe")?;
        let out_thread = thread::spawn(move || read_bounded(stdout));
        let err_thread = thread::spawn(move || read_bounded(stderr));
        let status = child.wait()?;
        let (mut stdout, stdout_truncated) = out_thread
            .join()
            .map_err(|_| anyhow::anyhow!("stdout reader panicked"))??;
        let (mut stderr, stderr_truncated) = err_thread
            .join()
            .map_err(|_| anyhow::anyhow!("stderr reader panicked"))??;
        if let Some(binding) = session {
            redact(&mut stdout, binding.session.as_bytes());
            redact(&mut stderr, binding.session.as_bytes());
        }
        let result = BashResult {
            exit_code: status.code(),
            stdout,
            stderr,
            stdout_truncated,
            stderr_truncated,
        };
        record.result = Some(result.clone());
        write_json(&record_path, &record)?;
        Ok(result)
    }

    /// Inspect a previously recorded operation. Pending means that execution may
    /// still be running or may already have completed without recording its result.
    pub fn operation(&self, operation: &str) -> Result<Option<OperationStatus>> {
        let _guard = lock(&self.dir)?;
        let path = self
            .dir
            .join("operations")
            .join(format!("{}.json", hash(operation.as_bytes())));
        if !path.exists() {
            return Ok(None);
        }
        let record: Operation = read_json(&path)?;
        ensure!(record.id == operation, "operation record ID mismatch");
        Ok(Some(match record.result {
            Some(result) => OperationStatus::Completed(result),
            None => OperationStatus::Pending,
        }))
    }

    /// Record an externally verified outcome for a pending operation. The caller
    /// must first establish that the original process and its children have
    /// stopped, and obtain the result from the owner or explicit reconciliation.
    pub fn reconcile(&self, operation: &str, result: BashResult) -> Result<()> {
        ensure!(
            result.stdout.len() <= OUTPUT_LIMIT && result.stderr.len() <= OUTPUT_LIMIT,
            "reconciled output exceeds the limit"
        );
        let _guard = lock(&self.dir)?;
        self.ensure_active()?;
        let path = self
            .dir
            .join("operations")
            .join(format!("{}.json", hash(operation.as_bytes())));
        let mut record: Operation = read_json(&path)?;
        ensure!(
            record.id == operation && record.result.is_none(),
            "operation is not pending"
        );
        record.result = Some(result);
        write_json(&path, &record)
    }

    /// Explicitly integrate one commit. Conflicts remain in the worktree for
    /// the caller to resolve; this never changes another branch automatically.
    pub fn cherry_pick(&self, revision: &str) -> Result<String> {
        let guard = lock(&self.dir)?;
        self.ready()?;
        let status = git(
            &self.path,
            &[
                "status",
                "--porcelain=v1",
                "--untracked-files=all",
                "--ignore-submodules=none",
            ],
        )?;
        ensure!(status.is_empty(), "workspace is not clean");
        let commit = git(
            &self.repo,
            &[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{revision}^{{commit}}"),
            ],
        )?;
        git(
            &self.path,
            &[
                "-c",
                "user.name=Pandaemon",
                "-c",
                "user.email=pandaemon@localhost",
                "cherry-pick",
                "--",
                &commit,
            ],
        )?;
        let head = git(&self.path, &["rev-parse", "HEAD"])?;
        self.update_ref()?;
        guard.unlock()?;
        Ok(head)
    }

    /// Commit all tracked and untracked changes, retaining a durable Git ref.
    pub fn commit(&self, message: &str) -> Result<String> {
        ensure!(!message.trim().is_empty(), "empty commit message");
        let _guard = lock(&self.dir)?;
        self.ready()?;
        git(&self.path, &["add", "--all"])?;
        git(
            &self.path,
            &[
                "-c",
                "user.name=Pandaemon",
                "-c",
                "user.email=pandaemon@localhost",
                "commit",
                "-m",
                message,
            ],
        )?;
        let head = git(&self.path, &["rev-parse", "HEAD"])?;
        self.update_ref()?;
        Ok(head)
    }

    /// Remove only a completely clean workspace; retain the durable commit ref.
    pub fn cleanup(&self) -> Result<()> {
        let _guard = lock(&self.dir)?;
        self.ready()?;
        let status = git(
            &self.path,
            &[
                "status",
                "--porcelain=v1",
                "--untracked-files=all",
                "--ignored",
                "--ignore-submodules=none",
            ],
        )?;
        ensure!(
            status.is_empty(),
            "workspace has uncommitted, untracked, or ignored files"
        );
        self.update_ref()?;
        let mut reg: Registration = read_json(&self.dir.join("registration.json"))?;
        reg.active = false;
        write_json(&self.dir.join("registration.json"), &reg)?;
        git(
            &self.repo,
            &[
                "worktree",
                "remove",
                "--",
                self.path.to_str().context("worktree path is not UTF-8")?,
            ],
        )?;
        Ok(())
    }
}

// Keep the issued credential out of ordinary captured output. This is not a
// defense against intentionally encoded or transformed secrets in trusted code.
fn redact(output: &mut [u8], secret: &[u8]) {
    if secret.is_empty() {
        return;
    }
    let mut pos = 0;
    while pos + secret.len() <= output.len() {
        if &output[pos..pos + secret.len()] == secret {
            output[pos..pos + secret.len()].fill(b'*');
            pos += secret.len();
        } else {
            pos += 1;
        }
    }
}

fn read_bounded(mut source: impl Read) -> io::Result<(Vec<u8>, bool)> {
    let mut output = Vec::new();
    let mut truncated = false;
    let mut buf = [0u8; 8192];
    loop {
        let n = source.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let keep = n.min(OUTPUT_LIMIT.saturating_sub(output.len()));
        output.extend_from_slice(&buf[..keep]);
        truncated |= keep < n;
    }
    Ok((output, truncated))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn setup() -> Result<(TempDir, PathBuf, PathBuf)> {
        let temp = tempfile::tempdir()?;
        let repo = temp.path().join("repo");
        let root = temp.path().join("workspaces");
        fs::create_dir(&repo)?;
        git(&repo, &["init", "-q"])?;
        git(
            &repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "commit",
                "--allow-empty",
                "-m",
                "initial",
            ],
        )?;
        Ok((temp, repo, root))
    }

    #[test]
    fn reopens_dirty_workspace_and_deduplicates_operations() -> Result<()> {
        let (_temp, repo, root) = setup()?;
        let workspace = Workspace::open(&root, &repo, 12, "HEAD")?;
        let first = workspace.bash("op1", "echo changed >> file; printf result")?;
        assert_eq!(first.stdout, b"result");
        assert!(workspace.cleanup().is_err());
        let path = workspace.path().to_owned();
        drop(workspace);
        let resumed = Workspace::open(&root, &repo, 12, "HEAD")?;
        assert_eq!(resumed.path(), path);
        assert_eq!(
            resumed.bash("op1", "echo changed >> file; printf result")?,
            first
        );
        assert_eq!(fs::read_to_string(path.join("file"))?, "changed\n");
        assert!(resumed.bash("op1", "echo different").is_err());
        let commit = resumed.commit("save")?;
        assert_eq!(commit, git(&repo, &["rev-parse", &resumed.git_ref])?);
        resumed.cleanup()?;
        assert!(!path.exists());
        assert!(Workspace::open(&root, &repo, 12, "HEAD").is_err());
        Ok(())
    }

    #[test]
    fn ambiguous_operation_is_never_reexecuted() -> Result<()> {
        let (_temp, repo, root) = setup()?;
        let workspace = Workspace::open(&root, &repo, 1, "HEAD")?;
        let op = Operation {
            id: "crash".into(),
            request_hash: "unknown".into(),
            result: None,
        };
        write_json(
            &workspace
                .dir
                .join("operations")
                .join(format!("{}.json", hash(b"crash"))),
            &op,
        )?;
        drop(workspace);
        let resumed = Workspace::open(&root, &repo, 1, "HEAD")?;
        assert!(
            resumed
                .bash("new", "touch should-not-exist")
                .unwrap_err()
                .to_string()
                .contains("ambiguous")
        );
        assert!(!resumed.path().join("should-not-exist").exists());
        assert!(resumed.commit("blocked").is_err());
        assert!(resumed.cleanup().is_err());
        assert_eq!(resumed.operation("crash")?, Some(OperationStatus::Pending));
        resumed.reconcile(
            "crash",
            BashResult {
                exit_code: Some(0),
                stdout: Vec::new(),
                stderr: Vec::new(),
                stdout_truncated: false,
                stderr_truncated: false,
            },
        )?;
        assert!(matches!(
            resumed.operation("crash")?,
            Some(OperationStatus::Completed(_))
        ));
        assert_eq!(
            resumed.bash("after", "printf recovered")?.stdout,
            b"recovered"
        );
        Ok(())
    }

    #[test]
    fn cherry_pick_is_explicit_and_retained() -> Result<()> {
        let (_temp, repo, root) = setup()?;
        let author = Workspace::open(&root, &repo, 21, "HEAD")?;
        let integration = Workspace::open(&root, &repo, 22, "HEAD")?;
        author.bash("write", "echo integrated > change")?;
        let source = author.commit("create change")?;
        let result = integration.cherry_pick(&source)?;
        assert_eq!(
            fs::read_to_string(integration.path().join("change"))?,
            "integrated\n"
        );
        assert_eq!(git(&repo, &["rev-parse", &integration.git_ref])?, result);
        Ok(())
    }

    #[test]
    fn bounds_output_and_preserves_exit_status() -> Result<()> {
        let (_temp, repo, root) = setup()?;
        let workspace = Workspace::open(&root, &repo, 4, "HEAD")?;
        let result = workspace.bash("large", "head -c 300000 /dev/zero; printf bad >&2; exit 7")?;
        assert_eq!(result.stdout.len(), OUTPUT_LIMIT);
        assert!(result.stdout_truncated);
        assert_eq!(result.stderr, b"bad");
        assert!(!result.stderr_truncated);
        assert_eq!(result.exit_code, Some(7));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn binds_nested_panda_session_without_persisting_secret() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let (temp, repo, root) = setup()?;
        let bin = temp.path().join("bin");
        fs::create_dir(&bin)?;
        let executable = bin.join("panda");
        fs::write(
            &executable,
            "#!/bin/sh\nprintf '%s %s' \"$PANDA_SESSION\" \"$PANDA_SOCKET\"\n",
        )?;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755))?;
        let workspace = Workspace::open(&root, &repo, 7, "HEAD")?;
        let session = SessionBinding {
            panda: executable,
            socket: temp.path().join("socket"),
            session: "secret-token".into(),
        };
        let result = workspace.bash_with_session("nested", "panda call", &session)?;
        assert!(String::from_utf8(result.stdout)?.starts_with("************ "));
        let record = fs::read_to_string(
            workspace
                .dir
                .join("operations")
                .join(format!("{}.json", hash(b"nested"))),
        )?;
        assert!(!record.contains("secret-token"));
        Ok(())
    }
}
