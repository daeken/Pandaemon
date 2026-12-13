//! Opt-in publication to the Pandaemon repository. These operations never run
//! candidate code or use URLs supplied by a work item. Use a dedicated primary
//! checkout; do not concurrently edit or switch it during promotion.
//! The controller owns authorization and must persist the exact pair of OIDs
//! before publication, and check trusted hosted evidence before promotion.

use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

const MAIN: &str = "refs/heads/main";
const TARGET: &str = "ssh://git@github.com/daeken/Pandaemon.git";
const SSH: &str = "/usr/bin/ssh -F /dev/null -o BatchMode=yes -o StrictHostKeyChecking=yes -o ForwardAgent=no -o ClearAllForwardings=yes -o ConnectTimeout=15 -o ServerAliveInterval=15 -o ServerAliveCountMax=2";
const MAX_COMMITS: usize = 128;

/// Publish the exact integration OID under its immutable, content-addressed
/// branch. Retrying after a successful but unrecorded push returns the same ref.
pub fn publish_candidate(
    repo: &Path,
    expected_base: &str,
    integration_commit: &str,
) -> Result<String> {
    publish(repo, &Remote::Github, expected_base, integration_commit)
}

/// Promote only after the trusted controller has verified a successful hosted
/// run for this exact candidate. An already-promoted exact OID is success on
/// retry; a later unrelated or descendant remote tip is not.
pub fn promote_verified(repo: &Path, expected_base: &str, integration_commit: &str) -> Result<()> {
    promote(repo, &Remote::Github, expected_base, integration_commit)
}

fn candidate_ref(oid: &str) -> String {
    format!("refs/heads/pandaemon/candidate/{oid}")
}

fn is_oid(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && value.bytes().any(|b| b != b'0')
}

fn check_oids(base: &str, oid: &str) -> Result<()> {
    ensure!(
        is_oid(base) && is_oid(oid) && base != oid,
        "expected distinct full SHA-1 commit IDs"
    );
    Ok(())
}

fn publish(repo: &Path, remote: &Remote, base: &str, oid: &str) -> Result<String> {
    check_oids(base, oid)?;
    let git = Git::open(repo, remote)?;
    git.validate_range(base, oid)?;
    let branch = candidate_ref(oid);
    match git.remote_ref(&branch)? {
        Some(existing) if existing == oid => return Ok(branch),
        Some(_) => bail!("candidate ref already exists at a different commit"),
        None => {}
    }
    ensure!(
        git.remote_ref(MAIN)?.as_deref() == Some(base),
        "remote main differs from expected base"
    );
    git.clean_main(base, oid, false)?;
    git.compare_and_swap(&branch, "", oid)?;
    ensure!(
        git.remote_ref(&branch)?.as_deref() == Some(oid),
        "remote candidate did not remain at the exact commit"
    );
    Ok(branch)
}

fn promote(repo: &Path, remote: &Remote, base: &str, oid: &str) -> Result<()> {
    check_oids(base, oid)?;
    let git = Git::open(repo, remote)?;
    git.validate_range(base, oid)?;
    ensure!(
        git.remote_ref(&candidate_ref(oid))?.as_deref() == Some(oid),
        "published candidate does not match integration"
    );
    let main = git.remote_ref(MAIN)?;
    if main.as_deref() != Some(oid) {
        ensure!(
            main.as_deref() == Some(base),
            "remote main differs from expected base"
        );
        git.clean_main(base, oid, false)?;
        git.compare_and_swap(MAIN, base, oid)?;
    }
    git.sync_local_main(base, oid)
        .context("remote promoted; local main pending (retry the same base and integration commit)")
}

// The local transport is deliberately unavailable outside unit tests.
enum Remote {
    Github,
    #[cfg(test)]
    Fixture(PathBuf),
}

impl Remote {
    fn target(&self) -> &OsStr {
        match self {
            Self::Github => OsStr::new(TARGET),
            #[cfg(test)]
            Self::Fixture(path) => path.as_os_str(),
        }
    }

    fn protocol(&self) -> &'static str {
        match self {
            Self::Github => "ssh",
            #[cfg(test)]
            Self::Fixture(_) => "file",
        }
    }

    fn matches_origin(&self, origin: &[u8]) -> bool {
        match self {
            Self::Github => matches!(
                origin,
                b"git@github.com:daeken/Pandaemon.git"
                    | b"ssh://git@github.com/daeken/Pandaemon.git"
            ),
            #[cfg(test)]
            Self::Fixture(path) => origin == path.as_os_str().as_encoded_bytes(),
        }
    }
}

struct Git<'a> {
    repo: PathBuf,
    dir: PathBuf,
    scratch: tempfile::TempDir,
    remote: &'a Remote,
}

impl<'a> Git<'a> {
    fn open(repo: &Path, remote: &'a Remote) -> Result<Self> {
        let repo = repo
            .canonicalize()
            .map_err(|_| anyhow::anyhow!("cannot resolve canonical checkout"))?;
        let dir = repo.join(".git");
        ensure!(
            fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()),
            "requires the primary checkout, not a linked worktree"
        );
        let git = Self {
            repo,
            dir,
            scratch: tempfile::tempdir().context("cannot isolate Git working directory")?,
            remote,
        };
        git.validate_metadata()?;
        Ok(git)
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new("/usr/bin/git");
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.scratch.path())
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ALLOW_PROTOCOL", self.remote.protocol())
            .current_dir(self.scratch.path())
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .args([
                "--no-pager",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.untrackedCache=false",
                "-c",
                "core.filemode=true",
                "-c",
                "core.quotePath=true",
                "-c",
                "core.protectHFS=true",
                "-c",
                "core.protectNTFS=true",
                "-c",
                "gc.auto=0",
            ]);
        cmd
    }

    fn git(&self) -> Command {
        let mut cmd = self.command();
        cmd.arg("--git-dir")
            .arg(&self.dir)
            .arg("--work-tree")
            .arg(&self.repo);
        cmd
    }

    fn net(&self) -> Command {
        let mut cmd = self.git();
        if matches!(self.remote, Remote::Github) {
            cmd.env("GIT_SSH_COMMAND", SSH)
                .env("GIT_SSH_VARIANT", "ssh");
            // Trusted Git and system SSH may use the operator's agent; no worktree
            // process inherits its socket, and SSH never forwards it.
            if let Some(socket) = std::env::var_os("SSH_AUTH_SOCK") {
                cmd.env("SSH_AUTH_SOCK", socket);
            }
        }
        cmd
    }

    fn validate_metadata(&self) -> Result<()> {
        for name in [
            "commondir",
            "gitdir",
            "shallow",
            "info/grafts",
            "info/attributes",
            "objects/info/alternates",
            "objects/info/http-alternates",
            "config.worktree",
            "info/sparse-checkout",
            "index.lock",
            "MERGE_HEAD",
            "MERGE_AUTOSTASH",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "rebase-apply",
            "rebase-merge",
            "sequencer",
            "BISECT_START",
        ] {
            match fs::symlink_metadata(self.dir.join(name)) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                _ => bail!("unsupported or in-progress Git metadata"),
            }
        }
        let config = self.dir.join("config");
        ensure!(
            fs::symlink_metadata(&config).is_ok_and(|m| m.is_file()),
            "requires a regular repository config"
        );
        // Parse before opening the repository with Git. No includes and a narrow
        // allowlist: no URL rewriting, helpers, filters, aliases or external tools.
        let keys = checked(
            self.command()
                .args(["config", "--no-includes", "--file"])
                .arg(&config)
                .args(["--null", "--name-only", "--list"]),
            "cannot inspect repository config",
        )?;
        for key in nul_records(&keys)? {
            ensure!(
                matches!(
                    key,
                    b"core.repositoryformatversion"
                        | b"core.filemode"
                        | b"core.bare"
                        | b"core.logallrefupdates"
                        | b"core.precomposeunicode"
                        | b"core.ignorecase"
                        | b"core.symlinks"
                        | b"remote.origin.url"
                        | b"remote.origin.fetch"
                        | b"branch.main.remote"
                        | b"branch.main.merge"
                        | b"user.name"
                        | b"user.email"
                ),
                "unsupported repository config"
            );
        }
        let origins = checked(
            self.command()
                .args(["config", "--no-includes", "--file"])
                .arg(config)
                .args(["--null", "--get-all", "remote.origin.url"]),
            "missing canonical origin",
        )?;
        let origins = nul_records(&origins)?;
        ensure!(
            origins.len() == 1 && self.remote.matches_origin(origins[0]),
            "origin is not the canonical Pandaemon repository"
        );
        let bare = checked(
            self.git().args(["rev-parse", "--is-bare-repository"]),
            "cannot inspect checkout",
        )?;
        ensure!(bare == b"false\n", "requires a non-bare canonical checkout");
        // Environment also disables substitutes, but reject unexpected metadata
        // rather than accepting an operator view different from this operation.
        let replacements = checked(
            self.git()
                .args(["for-each-ref", "--format=%(refname)", "refs/replace/"]),
            "cannot inspect replacement refs",
        )?;
        ensure!(
            replacements.is_empty(),
            "replacement refs are not supported"
        );
        Ok(())
    }

    fn clean_main(&self, base: &str, oid: &str, allow_promoted: bool) -> Result<bool> {
        self.validate_metadata()?;
        let branch = checked(
            self.git()
                .args(["symbolic-ref", "--quiet", "--no-recurse", "HEAD"]),
            "requires an attached canonical main checkout",
        )?;
        ensure!(
            branch == b"refs/heads/main\n",
            "requires an attached canonical main checkout"
        );
        let main_ref = self
            .git()
            .args(["symbolic-ref", "--quiet", "--no-recurse", MAIN])
            .output()
            .map_err(|_| anyhow::anyhow!("cannot inspect local main ref"))?;
        ensure!(
            main_ref.status.code() == Some(1),
            "local main is not a direct ref"
        );
        let head = checked(
            self.git().args(["rev-parse", "--verify", "HEAD"]),
            "cannot read local main",
        )?;
        ensure!(
            head.strip_suffix(b"\n")
                .is_some_and(|h| h == base.as_bytes() || (allow_promoted && h == oid.as_bytes())),
            "local main differs from expected base"
        );
        let index = checked(
            self.git().args(["ls-files", "-z", "-v"]),
            "cannot inspect index",
        )?;
        ensure!(
            nul_records(&index)?
                .iter()
                .all(|entry| entry.starts_with(b"H ")),
            "index contains unsupported flags"
        );
        let status = checked(
            self.git().args([
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--ignore-submodules=none",
                "--no-ahead-behind",
            ]),
            "cannot check canonical checkout status",
        )?;
        ensure!(status.is_empty(), "canonical checkout is not clean");
        Ok(head == format!("{oid}\n").as_bytes())
    }

    fn sync_local_main(&self, base: &str, oid: &str) -> Result<()> {
        ensure!(
            self.remote_ref(MAIN)?.as_deref() == Some(oid),
            "remote main no longer matches the verified commit"
        );
        if !self.clean_main(base, oid, true)? {
            checked(
                self.git().args([
                    "merge",
                    "--ff-only",
                    "--no-edit",
                    "--no-overwrite-ignore",
                    "--no-autostash",
                    "--no-verify",
                    "--no-gpg-sign",
                    "--",
                    oid,
                ]),
                "local fast-forward refused (check ignored-file conflicts)",
            )?;
            ensure!(
                self.clean_main(base, oid, true)?,
                "local main did not reach the verified commit"
            );
        }
        Ok(())
    }

    fn validate_range(&self, base: &str, oid: &str) -> Result<()> {
        // Parse actual commit objects (not a revision expression or a peeled
        // tag). Every published commit is checked, including changes reverted
        // later, since the entire reachable history becomes public.
        self.commit(base)?;
        let mut current = oid.to_owned();
        for _ in 0..MAX_COMMITS {
            let commit = self.commit(&current)?;
            let headers = commit
                .split(|b| *b == b'\n')
                .take_while(|line| !line.is_empty());
            let mut parents = headers.filter_map(|line| line.strip_prefix(b"parent "));
            let parent = parents
                .next()
                .and_then(|p| std::str::from_utf8(p).ok())
                .filter(|p| is_oid(p))
                .context("integration does not have the expected linear ancestry")?;
            ensure!(
                parents.next().is_none(),
                "integration contains a merge commit"
            );
            self.audit_diff(parent, &current)?;
            self.audit_tree(&current)?;
            if parent == base {
                return Ok(());
            }
            current = parent.to_owned();
        }
        bail!("integration did not reach expected base within ancestry limit")
    }

    fn commit(&self, oid: &str) -> Result<Vec<u8>> {
        let kind = checked(
            self.git().args(["cat-file", "-t", oid]),
            "cannot read exact Git object",
        )?;
        ensure!(kind == b"commit\n", "exact Git object is not a commit");
        checked(
            self.git().args(["cat-file", "commit", oid]),
            "cannot read exact commit",
        )
    }

    fn audit_diff(&self, parent: &str, child: &str) -> Result<()> {
        let diff = checked(
            self.git().args([
                "diff-tree",
                "--no-commit-id",
                "--no-renames",
                "--no-ext-diff",
                "--no-textconv",
                "--raw",
                "--no-abbrev",
                "-r",
                "-t",
                "-z",
                parent,
                child,
                "--",
            ]),
            "cannot audit integration diff",
        )?;
        let records = nul_records(&diff)?;
        let mut pairs = records.chunks_exact(2);
        for pair in &mut pairs {
            let modes = pair[0]
                .strip_prefix(b":")
                .context("invalid integration diff")?;
            let mut fields = modes.split(|b| *b == b' ');
            for _ in 0..2 {
                ensure!(
                    matches!(
                        fields.next(),
                        Some(b"000000" | b"040000" | b"100644" | b"100755")
                    ),
                    "integration changes a symlink, submodule or unsupported mode"
                );
            }
            ensure!(
                safe_path(pair[1]),
                "integration changes a sensitive, workflow or unsafe path"
            );
        }
        ensure!(pairs.remainder().is_empty(), "invalid integration diff");
        Ok(())
    }

    fn audit_tree(&self, oid: &str) -> Result<()> {
        let tree = checked(
            self.git()
                .args(["ls-tree", "-r", "-t", "-z", "--full-tree", oid]),
            "cannot inspect candidate tree",
        )?;
        let mut names = std::collections::HashSet::new();
        for entry in nul_records(&tree)? {
            let delimiter = entry
                .iter()
                .position(|b| *b == b'\t')
                .context("invalid candidate tree record")?;
            let path = &entry[delimiter + 1..];
            ensure!(
                !entry[..delimiter].starts_with(b"160000 "),
                "candidate tree contains a submodule"
            );
            // Check even unchanged entries for case aliases and controller state.
            ensure!(
                portable_path(path)
                    && !path
                        .split(|b| *b == b'/')
                        .any(|part| part.to_ascii_lowercase().starts_with(b".pandaemon")),
                "candidate tree contains an unsafe or controller-state path"
            );
            ensure!(
                names.insert(path.to_ascii_lowercase()),
                "candidate tree contains colliding paths on macOS"
            );
        }
        Ok(())
    }

    fn remote_ref(&self, branch: &str) -> Result<Option<String>> {
        let bytes = checked(
            self.net()
                .args(["ls-remote", "--refs", "--heads", "--"])
                .arg(self.remote.target())
                .arg(branch),
            "cannot query the canonical remote",
        )?;
        if bytes.is_empty() {
            return Ok(None);
        }
        let line = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|s| s.strip_suffix('\n'))
            .context("invalid remote ref response")?;
        let (oid, name) = line
            .split_once('\t')
            .context("invalid remote ref response")?;
        ensure!(
            name == branch && is_oid(oid),
            "unexpected remote ref response"
        );
        Ok(Some(oid.to_owned()))
    }

    fn compare_and_swap(&self, branch: &str, expected: &str, oid: &str) -> Result<()> {
        // A normal push can update an unexpected *ancestor* advertised between
        // ls-remote and push, or recreate a deleted branch. This exact lease is
        // CAS, not permission to overwrite: candidate requires nonexistence;
        // main requires the exact base proven to be an ancestor above. Git's
        // receive-pack also checks the old OID when locking the ref.
        let result = self
            .net()
            .args([
                "push",
                "--porcelain",
                "--no-verify",
                "--no-follow-tags",
                "--recurse-submodules=no",
            ])
            .arg(format!("--force-with-lease={branch}:{expected}"))
            .arg("--")
            .arg(self.remote.target())
            .arg(format!("{oid}:{branch}"))
            .output();
        // Even an error can mean the server committed the update. Never emit
        // transport stdout/stderr, and do not retry with weaker preconditions.
        if result.is_ok_and(|r| r.status.success())
            || self.remote_ref(branch)?.as_deref() == Some(oid)
        {
            return Ok(());
        }
        bail!("remote rejected the conditional push or did not confirm it")
    }
}

fn checked(command: &mut Command, failure: &'static str) -> Result<Vec<u8>> {
    let Output { status, stdout, .. } = command.output().map_err(|_| anyhow::anyhow!(failure))?;
    ensure!(status.success(), "{failure}");
    Ok(stdout)
}

fn nul_records(bytes: &[u8]) -> Result<Vec<&[u8]>> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let body = bytes
        .strip_suffix(b"\0")
        .context("invalid Git record stream")?;
    Ok(body.split(|b| *b == 0).collect())
}

fn portable_path(path: &[u8]) -> bool {
    path.split(|b| *b == b'/').all(|part| {
        // Conservative portable spelling rules out control characters, HFS
        // Unicode aliases, NTFS streams, and DOS short-name aliases (~).
        !part.is_empty()
            && !part.starts_with(b" ")
            && !part.ends_with(b" ")
            && !part.ends_with(b".")
            && part
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || b"._- +@()".contains(b))
    })
}

fn safe_path(path: &[u8]) -> bool {
    portable_path(path)
        && path.split(|b| *b == b'/').all(|component| {
            let name = component.to_ascii_lowercase();
            let name = std::str::from_utf8(&name).expect("ASCII path");
            let stem = name.split('.').next().unwrap_or_default();
            !name.starts_with(".git")
                && !name.starts_with(".env")
                && !name.starts_with(".pandaemon")
                && !matches!(
                    name,
                    ".ssh"
                        | ".aws"
                        | ".azure"
                        | ".config"
                        | ".gnupg"
                        | ".kube"
                        | ".docker"
                        | ".netrc"
                        | "_netrc"
                        | ".npmrc"
                        | ".pypirc"
                        | ".circleci"
                        | ".buildkite"
                        | "jenkinsfile"
                        | "credentials"
                        | "credentials.json"
                        | "credentials.toml"
                        | "secrets"
                        | "secrets.json"
                        | "id_rsa"
                        | "id_ed25519"
                        | "id_ecdsa"
                        | "id_dsa"
                        | ".ds_store"
                )
                && ![
                    ".pem",
                    ".key",
                    ".p12",
                    ".pfx",
                    ".keystore",
                    ".sqlite",
                    ".sqlite3",
                    ".db",
                ]
                .iter()
                .any(|ext| name.ends_with(ext))
                && !matches!(stem, "con" | "prn" | "aux" | "nul")
                && !matches!(
                    stem.as_bytes(),
                    [b'c', b'o', b'm', b'1'..=b'9'] | [b'l', b'p', b't', b'1'..=b'9']
                )
        })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn git(path: &Path, args: &[&str]) -> String {
        let out = Command::new("/usr/bin/git")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", path)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ALLOW_PROTOCOL", "file")
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .current_dir(path)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().into()
    }

    struct Fixture {
        _root: tempfile::TempDir,
        repo: PathBuf,
        bare: PathBuf,
        remote: Remote,
        base: String,
    }

    impl Fixture {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let repo = root.path().join("repo");
            let bare = root.path().join("bare");
            fs::create_dir(&repo).unwrap();
            fs::create_dir(&bare).unwrap();
            git(&repo, &["init", "-b", "main"]);
            git(&bare, &["init", "--bare", "-b", "main"]);
            git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
            fs::write(repo.join("README"), "base\n").unwrap();
            fs::write(repo.join(".gitignore"), "/.pandaemon/\n/ignored\n").unwrap();
            git(&repo, &["add", "."]);
            git(&repo, &["commit", "-m", "base"]);
            git(&repo, &["push", "origin", "main"]);
            let base = git(&repo, &["rev-parse", "HEAD"]);
            let remote = Remote::Fixture(bare.clone());
            Self {
                _root: root,
                repo,
                bare,
                remote,
                base,
            }
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.repo.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn branch(&self) {
            git(&self.repo, &["switch", "-c", "integration"]);
        }

        fn commit(&self, path: &str, text: &str) -> String {
            self.write(path, text);
            git(&self.repo, &["add", "-f", "--", path]);
            git(&self.repo, &["commit", "-m", "candidate change"]);
            self.local()
        }

        fn candidate(&self, path: &str) -> String {
            self.branch();
            let oid = self.commit(path, "candidate");
            git(&self.repo, &["switch", "main"]);
            oid
        }

        fn local(&self) -> String {
            git(&self.repo, &["rev-parse", "HEAD"])
        }

        fn remote_tip(&self, branch: &str) -> String {
            git(&self.bare, &["rev-parse", "--verify", branch])
        }

        fn publish(&self, oid: &str) -> Result<String> {
            publish(&self.repo, &self.remote, &self.base, oid)
        }

        fn promote(&self, oid: &str) -> Result<()> {
            promote(&self.repo, &self.remote, &self.base, oid)
        }
    }

    #[test]
    fn exact_publish_and_promotion_are_idempotent_and_do_not_run_hooks() {
        let f = Fixture::new();
        let oid = f.candidate("new.txt");
        f.write(".pandaemon/host/develop/receipt", "unchanged private state");
        for hook in ["pre-push", "post-merge", "reference-transaction"] {
            let hook = f.repo.join(".git/hooks").join(hook);
            fs::write(&hook, "#!/bin/sh\ntouch hook-ran\nexit 1\n").unwrap();
            fs::set_permissions(hook, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let branch = f.publish(&oid).unwrap();
        assert_eq!(branch, candidate_ref(&oid));
        assert_eq!(f.publish(&oid).unwrap(), branch);
        assert_eq!(f.remote_tip(&branch), oid);
        assert_eq!(f.remote_tip(MAIN), f.base);
        assert_eq!(f.local(), f.base);
        f.promote(&oid).unwrap();
        f.promote(&oid).unwrap();
        assert_eq!(f.publish(&oid).unwrap(), branch);
        assert_eq!(f.remote_tip(MAIN), oid);
        assert_eq!(f.local(), oid);
        assert_eq!(
            fs::read_to_string(f.repo.join("new.txt")).unwrap(),
            "candidate"
        );
        assert_eq!(
            fs::read_to_string(f.repo.join(".pandaemon/host/develop/receipt")).unwrap(),
            "unchanged private state"
        );
        assert!(!f.repo.join("hook-ran").exists());
    }

    #[test]
    fn crash_between_remote_and_local_recovers_without_overwriting_dirty_checkout() {
        let f = Fixture::new();
        let oid = f.candidate("new.txt");
        f.publish(&oid).unwrap();
        Git::open(&f.repo, &f.remote)
            .unwrap()
            .compare_and_swap(MAIN, &f.base, &oid)
            .unwrap();
        assert_eq!(f.local(), f.base);
        f.write("README", "local edit");
        let err = f.promote(&oid).unwrap_err();
        assert!(
            err.to_string()
                .contains("remote promoted; local main pending")
        );
        assert!(format!("{err:#}").contains("not clean"));
        assert_eq!(f.local(), f.base);
        assert_eq!(f.remote_tip(MAIN), oid);
        assert_eq!(
            fs::read_to_string(f.repo.join("README")).unwrap(),
            "local edit"
        );
        f.write("README", "base\n");
        f.promote(&oid).unwrap();
        assert_eq!(f.local(), oid);
    }

    #[test]
    fn dirty_canonical_checkout_prevents_remote_promotion() {
        let f = Fixture::new();
        let oid = f.candidate("new.txt");
        f.publish(&oid).unwrap();
        f.write("untracked", "must survive");
        assert!(
            f.promote(&oid)
                .unwrap_err()
                .to_string()
                .contains("not clean")
        );
        assert_eq!(f.remote_tip(MAIN), f.base);
        fs::remove_file(f.repo.join("untracked")).unwrap();
        git(&f.repo, &["update-index", "--assume-unchanged", "README"]);
        assert!(
            f.promote(&oid)
                .unwrap_err()
                .to_string()
                .contains("index contains unsupported flags")
        );
        assert_eq!(f.remote_tip(MAIN), f.base);
    }

    #[test]
    fn ignored_file_collision_is_pending_not_overwritten() {
        let f = Fixture::new();
        let oid = f.candidate("ignored");
        f.publish(&oid).unwrap();
        f.write("ignored", "local private data");
        let err = f.promote(&oid).unwrap_err();
        assert!(
            err.to_string()
                .contains("remote promoted; local main pending")
        );
        assert_eq!(f.remote_tip(MAIN), oid);
        assert_eq!(f.local(), f.base);
        assert_eq!(
            fs::read_to_string(f.repo.join("ignored")).unwrap(),
            "local private data"
        );
        fs::remove_file(f.repo.join("ignored")).unwrap();
        f.promote(&oid).unwrap();
        assert_eq!(f.local(), oid);
    }

    #[test]
    fn exact_cas_never_replaces_an_existing_branch_or_moves_changed_main() {
        let f = Fixture::new();
        f.branch();
        let prior = f.commit("first", "first");
        let oid = f.commit("second", "second");
        git(&f.repo, &["switch", "main"]);
        let branch = candidate_ref(&oid);
        git(&f.repo, &["push", "origin", &format!("{prior}:{branch}")]);
        let ops = Git::open(&f.repo, &f.remote).unwrap();
        assert!(ops.compare_and_swap(&branch, "", &oid).is_err());
        assert!(f.publish(&oid).is_err());
        assert_eq!(f.remote_tip(&branch), prior);
        git(&f.repo, &["push", "origin", &format!("{prior}:{MAIN}")]);
        assert!(ops.compare_and_swap(MAIN, &f.base, &oid).is_err());
        assert_eq!(f.remote_tip(MAIN), prior);
        assert_eq!(f.local(), f.base);
    }

    #[test]
    fn refuses_sensitive_workflow_and_metadata_changes_in_even_reverted_history() {
        for path in [
            ".PANDAEMON/host/develop/state",
            ".github/workflows/verify.yml",
            ".GITATTRIBUTES",
            ".gitignore",
            ".gitmodules",
            ".env.local",
            "nested/private.pem",
        ] {
            let f = Fixture::new();
            f.branch();
            let bad = f.commit(path, "blocked file");
            git(&f.repo, &["revert", "--no-edit", &bad]);
            let oid = f.local();
            git(&f.repo, &["switch", "main"]);
            let err = f.publish(&oid).unwrap_err();
            assert!(
                err.to_string()
                    .contains("sensitive, workflow or unsafe path"),
                "{path}: {err:#}"
            );
            assert_eq!(f.remote_tip(MAIN), f.base);
        }
        assert!(!safe_path(".pan\u{200c}daemon/host".as_bytes()));
        assert!(!safe_path(b".pandaemon./host"));
    }

    #[test]
    fn rejects_symlinks_wrong_origins_detached_main_and_merge_ancestry() {
        let f = Fixture::new();
        f.branch();
        symlink("README", f.repo.join("pointer")).unwrap();
        git(&f.repo, &["add", "pointer"]);
        git(&f.repo, &["commit", "-m", "symlink"]);
        let symlink_commit = f.local();
        git(&f.repo, &["switch", "main"]);
        assert!(
            f.publish(&symlink_commit)
                .unwrap_err()
                .to_string()
                .contains("symlink")
        );
        git(&f.repo, &["merge", "--no-ff", "integration", "-m", "merge"]);
        assert!(
            f.publish(&f.local())
                .unwrap_err()
                .to_string()
                .contains("merge commit")
        );
        let f = Fixture::new();
        let oid = f.candidate("new.txt");
        git(&f.repo, &["switch", "--detach"]);
        assert!(
            f.publish(&oid)
                .unwrap_err()
                .to_string()
                .contains("attached")
        );
        git(
            &f.repo,
            &[
                "remote",
                "set-url",
                "origin",
                "https://dummy-secret@example.invalid/other",
            ],
        );
        let err = f.publish(&oid).unwrap_err();
        assert!(err.to_string().contains("origin is not"));
        assert!(!format!("{err:#}").contains("dummy-secret"));
    }
}
