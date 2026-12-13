//! These tests exercise the shipped CLI and supervisor over their process boundaries.
#![cfg(unix)]
use serde_json::Value;
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

const SUPERVISOR: &str = env!("CARGO_BIN_EXE_panda-supervisor");
const PANDA: &str = env!("CARGO_BIN_EXE_panda");
const SERVER: &str = env!("CARGO_BIN_EXE_panda-server");

struct Harness {
    dir: TempDir,
    server: PathBuf,
    supervisor: Option<Child>,
}
impl Harness {
    fn new(trial_ms: u64) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let server = dir.path().join("server-original");
        fs::copy(SERVER, &server).unwrap();
        let mut h = Self {
            dir,
            server,
            supervisor: None,
        };
        h.start(trial_ms);
        h
    }
    fn home(&self) -> &Path {
        self.dir.path()
    }
    fn start(&mut self, trial_ms: u64) {
        self.start_with_readiness(trial_ms, 2500);
    }
    fn start_with_readiness(&mut self, trial_ms: u64, readiness_ms: u64) {
        assert!(self.supervisor.is_none());
        let out = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.home().join("supervisor-test.log"))
            .unwrap();
        self.supervisor = Some(
            Command::new(SUPERVISOR)
                .arg("--home")
                .arg(self.home())
                .args([
                    "--readiness-ms",
                    &readiness_ms.to_string(),
                    "--probe-ms",
                    "100",
                    "--trial-ms",
                    &trial_ms.to_string(),
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(out)
                .spawn()
                .unwrap(),
        );
        self.wait(|j| j["supervisor_running"] == true);
    }
    fn stop(&mut self) {
        if let Some(mut p) = self.supervisor.take() {
            let _ = p.kill();
            let _ = p.wait();
        }
    }
    fn cmd(&self, args: &[&str]) -> Output {
        Command::new(PANDA)
            .env_remove("PANDA_SOCKET")
            .env_remove("PANDA_SESSION")
            .arg("--home")
            .arg(self.home())
            .args(args)
            .output()
            .unwrap()
    }
    fn ok(&self, args: &[&str]) -> Value {
        let out = self.cmd(args);
        assert!(
            out.status.success(),
            "panda {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }
    fn status(&self) -> Value {
        self.ok(&["status"])
    }
    fn wait(&self, f: impl Fn(&Value) -> bool) -> Value {
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            let status = self.status();
            if f(&status) {
                return status;
            }
            assert!(
                Instant::now() < until,
                "timed out: {status:#} supervisor log: {}",
                fs::read_to_string(self.home().join("supervisor-test.log")).unwrap_or_default()
            );
            thread::sleep(Duration::from_millis(20));
        }
    }
    fn deploy(&self, path: &Path, id: &str) -> Value {
        self.ok(&[
            "deploy",
            path.to_str().unwrap(),
            "--id",
            id,
            "--source",
            "test-revision",
            "--card",
            "release-card",
        ])
    }
    fn outcome(&self, id: &str, outcome: &str) -> Value {
        self.wait(|j| j["deployments"][id]["outcome"] == outcome)
    }
    fn show(&self) -> Value {
        self.ok(&["show"])
    }
    fn edit(&self, title: &str, paused: bool, actor: &str) -> Value {
        let rev = self.show()["revision"].as_i64().unwrap().to_string();
        self.ok(&[
            "edit",
            "--revision",
            &rev,
            "--title",
            title,
            "--paused",
            if paused { "true" } else { "false" },
            "--actor",
            actor,
        ])
    }
    fn proxy(&self, mode: &str) -> PathBuf {
        let python = Command::new("which").arg("python3").output().unwrap();
        assert!(
            python.status.success(),
            "python3 is required for the process fixture"
        );
        let interpreter = String::from_utf8(python.stdout).unwrap().trim().to_owned();
        let template = include_str!("fixtures/server_proxy.py");
        let contents = template
            .replace("#!PYTHON", &format!("#!{interpreter}"))
            .replace(
                "REAL_SERVER",
                &serde_json::to_string(self.server.to_str().unwrap()).unwrap(),
            )
            .replace("MODE", &serde_json::to_string(mode).unwrap());
        let path = self.home().join(format!("proxy-{mode}"));
        fs::write(&path, contents).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    }
    fn confirmed(&self, path: &Path, id: &str) -> Value {
        self.deploy(path, id);
        self.outcome(id, "confirmed")
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.stop();
    }
}

#[test]
fn cold_install_rehearsal_failure_quarantine_and_idempotent_receipt() {
    let h = Harness::new(350);
    let installed = h.confirmed(&h.server, "first");
    assert_eq!(installed["phase"], "running");
    let first_pid = installed["pid"].as_u64().unwrap();
    assert_eq!(
        h.edit("paused before deployment", true, "Sera")["paused"],
        true
    );
    let broken = h.home().join("broken");
    fs::write(&broken, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&broken, fs::Permissions::from_mode(0o700)).unwrap();
    h.deploy(&broken, "broken");
    let failed = h.outcome("broken", "failed");
    let receipt = &failed["deployments"]["broken"];
    assert!(receipt["reason"].as_str().unwrap().contains("rehearsal"));
    assert_eq!(receipt["card"], "release-card");
    assert!(
        !fs::read_to_string(h.home().join(receipt["log"].as_str().unwrap()))
            .unwrap()
            .is_empty()
    );
    assert_eq!(failed["pid"], first_pid);
    assert!(
        failed["rejected"]
            .as_array()
            .unwrap()
            .contains(&receipt["release"]["sha256"])
    );
    assert_eq!(h.show()["title"], "paused before deployment");
    assert_eq!(h.deploy(&broken, "broken"), *receipt);
    let denied = h.cmd(&[
        "deploy",
        broken.to_str().unwrap(),
        "--id",
        "second",
        "--source",
        "different",
    ]);
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("quarantined"));
}

#[test]
fn acknowledged_trial_edit_survives_failure_with_attribution() {
    let h = Harness::new(4000);
    h.confirmed(&h.server, "first");
    h.edit("paused", true, "Sera");
    let proxy = h.proxy("exit-after-edit");
    h.deploy(&proxy, "trial");
    h.wait(|j| j["phase"] == "trial");
    let edit = h.edit("edit during trial", true, "Ada");
    assert_eq!(edit["title"], "edit during trial");
    let failed = h.outcome("trial", "failed");
    assert_eq!(
        failed["confirmed"]["sha256"],
        pandaemon::digest(&h.server).unwrap()
    );
    h.wait(|j| j["phase"] == "running");
    let card = h.show();
    assert_eq!(card["title"], "edit during trial");
    assert_eq!(card["paused"], true);
    let board = panda_board::Board::open(h.home().join("data/board.sqlite")).unwrap();
    let history = board.history(1).unwrap();
    assert!(
        history
            .iter()
            .any(|r| r.attribution.actor == "Ada" && r.card.title == "edit during trial")
    );
}

#[test]
fn healthy_responses_with_stale_scheduler_trigger_recovery() {
    let h = Harness::new(4000);
    h.confirmed(&h.server, "first");
    let proxy = h.proxy("stale");
    h.deploy(&proxy, "stale");
    let failed = h.outcome("stale", "failed");
    assert!(
        failed["deployments"]["stale"]["reason"]
            .as_str()
            .unwrap()
            .contains("scheduler")
    );
    h.wait(|j| j["phase"] == "running");
    assert_eq!(h.show()["id"], 1);
}

#[test]
fn supervisor_killed_in_trial_recovers_and_keeps_digest_quarantined() {
    let mut h = Harness::new(5000);
    let proxy = h.proxy("normal");
    h.confirmed(&proxy, "first");
    h.deploy(&h.server, "interrupted");
    let trial = h.wait(|j| j["phase"] == "trial");
    let digest = trial["deployments"]["interrupted"]["release"]["sha256"].clone();
    h.stop();
    h.start(5000);
    let recovered = h.outcome("interrupted", "failed");
    assert!(recovered["rejected"].as_array().unwrap().contains(&digest));
    assert!(
        recovered["deployments"]["interrupted"]["reason"]
            .as_str()
            .unwrap()
            .contains("interrupted")
    );
    h.wait(|j| j["phase"] == "running");
    assert_eq!(h.show()["id"], 1);
    // The server acquires the same writer lock before starting its scheduler.
    let second_writer = Command::new(&h.server)
        .current_dir(h.home().join("data"))
        .args(["--generation", "999"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!second_writer.status.success());
    assert!(String::from_utf8_lossy(&second_writer.stderr).contains("writer lock"));
    h.stop();
    h.start(5000);
    let next_login = h.wait(|j| j["phase"] == "running");
    assert!(next_login["rejected"].as_array().unwrap().contains(&digest));
    assert!(
        !h.cmd(&[
            "deploy",
            h.server.to_str().unwrap(),
            "--id",
            "again",
            "--source",
            "test"
        ])
        .status
        .success()
    );
}

#[test]
fn rollback_trials_the_retained_release_and_preserves_current_state() {
    let h = Harness::new(350);
    h.confirmed(&h.server, "first");
    let proxy = h.proxy("normal");
    let second = h.confirmed(&proxy, "second");
    assert_eq!(
        second["fallback"]["sha256"],
        pandaemon::digest(&h.server).unwrap()
    );
    h.edit("preserved after rollback", true, "Sera");
    h.ok(&["rollback", "--id", "rollback"]);
    let result = h.outcome("rollback", "confirmed");
    assert_eq!(
        result["confirmed"]["sha256"],
        pandaemon::digest(&h.server).unwrap()
    );
    let card = h.show();
    assert_eq!(card["title"], "preserved after rollback");
    assert_eq!(card["paused"], true);
}

#[test]
fn failed_first_install_keeps_diagnostics_and_can_be_repaired() {
    let h = Harness::new(350);
    let broken = h.home().join("broken-first");
    fs::write(&broken, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&broken, fs::Permissions::from_mode(0o700)).unwrap();
    h.deploy(&broken, "failed-first");
    let failed = h.outcome("failed-first", "failed");
    assert!(failed["confirmed"].is_null());
    let receipt = &failed["deployments"]["failed-first"];
    assert!(
        !fs::read_to_string(h.home().join(receipt["log"].as_str().unwrap()))
            .unwrap()
            .is_empty()
    );
    h.confirmed(&h.server, "repair");
    assert_eq!(h.show()["id"], 1);
}

// Simulate an interruption at each durable transition, after shutting down our
// test supervisor. All executable staging and recovery still use the real CLI.
#[test]
fn restart_rejects_unfinished_deployments_at_each_durable_phase() {
    for phase in [
        "rehearsing",
        "draining",
        "preparing",
        "starting_trial",
        "trial",
    ] {
        let mut h = Harness::new(350);
        h.confirmed(&h.server, "first");
        h.edit("paused before interruption", true, "Sera");
        let candidate = h.proxy("normal");
        h.stop();
        let queued = h.deploy(&candidate, "pending");
        let digest = queued["release"]["sha256"].clone();
        let journal_path = h.home().join("journal.json");
        let mut journal: Value = serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
        journal["phase"] = phase.into();
        journal["deployments"]["pending"]["outcome"] = "pending".into();
        fs::write(&journal_path, serde_json::to_vec(&journal).unwrap()).unwrap();
        h.start(350);
        let recovered = h.outcome("pending", "failed");
        assert_eq!(
            recovered["confirmed"]["sha256"],
            pandaemon::digest(&h.server).unwrap(),
            "phase {phase}"
        );
        assert!(
            recovered["rejected"].as_array().unwrap().contains(&digest),
            "phase {phase}"
        );
        assert!(recovered["pending"].is_null(), "phase {phase}");
        assert!(
            recovered["deployments"]["pending"]["reason"]
                .as_str()
                .unwrap()
                .contains("interrupted")
        );
        h.wait(|j| j["phase"] == "running");
        let card = h.show();
        assert_eq!(card["title"], "paused before interruption", "phase {phase}");
        assert_eq!(card["paused"], true, "phase {phase}");
    }
}

#[test]
fn queued_deployment_remains_durable_across_restart() {
    for phase in ["idle", "starting", "running"] {
        let mut h = Harness::new(350);
        h.confirmed(&h.server, "first");
        let candidate = h.proxy("normal");
        h.stop();
        h.deploy(&candidate, "queued");
        let path = h.home().join("journal.json");
        let mut journal: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        journal["phase"] = phase.into();
        fs::write(path, serde_json::to_vec(&journal).unwrap()).unwrap();
        h.start(350);
        let done = h.outcome("queued", "confirmed");
        assert_eq!(
            done["confirmed"]["sha256"],
            pandaemon::digest(&candidate).unwrap(),
            "phase {phase}"
        );
    }
}

#[test]
fn failed_backup_preserves_current_data_and_does_not_quarantine_candidate() {
    let h = Harness::new(350);
    h.confirmed(&h.server, "first");
    h.edit("preserve original", true, "Sera");
    let candidate = h.proxy("normal");
    let backups = h.home().join("backups");
    fs::remove_dir(&backups).unwrap();
    fs::write(&backups, "injected backup failure").unwrap();
    let receipt = h.deploy(&candidate, "backup-failure");
    let failed = h.outcome("backup-failure", "failed");
    assert!(
        failed["deployments"]["backup-failure"]["reason"]
            .as_str()
            .unwrap()
            .contains("preparation")
    );
    assert!(
        !failed["rejected"]
            .as_array()
            .unwrap()
            .contains(&receipt["release"]["sha256"])
    );
    h.wait(|j| j["phase"] == "running");
    let card = h.show();
    assert_eq!(card["title"], "preserve original");
    assert_eq!(card["paused"], true);
}

#[test]
fn confirmed_crash_loop_recovers_retained_fallback() {
    let mut h = Harness::new(350);
    h.confirmed(&h.server, "first");
    let candidate = h.proxy("crash-on-restart");
    let promoted = h.confirmed(&candidate, "second");
    let failed_digest = promoted["confirmed"]["sha256"].clone();
    h.edit("kept through crash loop", true, "Sera");
    h.stop();
    fs::write(h.home().join("crash-crash-on-restart"), "enabled").unwrap();
    h.start_with_readiness(350, 800);
    let recovered =
        h.wait(|j| j["phase"] == "running" && j["confirmed"]["sha256"] != failed_digest);
    assert!(
        recovered["rejected"]
            .as_array()
            .unwrap()
            .contains(&failed_digest)
    );
    assert!(recovered["fallback"].is_null());
    let card = h.show();
    assert_eq!(card["title"], "kept through crash loop");
    assert_eq!(card["paused"], true);
}

#[test]
fn both_confirmed_releases_failing_stop_in_recovery_without_alternation() {
    let mut h = Harness::new(350);
    let first = h.proxy("fail-first");
    h.confirmed(&first, "first");
    let second = h.proxy("fail-second");
    h.confirmed(&second, "second");
    h.stop();
    fs::write(h.home().join("crash-fail-first"), "enabled").unwrap();
    fs::write(h.home().join("crash-fail-second"), "enabled").unwrap();
    h.start_with_readiness(350, 800);
    let failed = h.wait(|j| j["phase"] == "recovery");
    assert!(failed["pid"].is_null());
    assert!(failed["fallback"].is_null());
    assert!(failed["last_error"].is_string());
    assert_eq!(failed["rejected"].as_array().unwrap().len(), 2);
    let generation = failed["generation"].clone();
    thread::sleep(Duration::from_millis(700));
    assert_eq!(
        h.status()["generation"],
        generation,
        "unexpected restart after recovery"
    );
    h.stop();
    h.start_with_readiness(350, 800);
    let resumed = h.status();
    assert_eq!(resumed["phase"], "recovery");
    assert_eq!(resumed["generation"], generation);
}

#[test]
fn unrecoverable_writer_lock_does_not_blame_either_release() {
    let mut h = Harness::new(350);
    h.confirmed(&h.server, "first");
    let second = h.proxy("normal");
    let before = h.confirmed(&second, "second");
    h.stop();
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(h.home().join("data/writer.lock"))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while lock.try_lock().is_err() {
        assert!(Instant::now() < deadline, "original writer did not exit");
        thread::sleep(Duration::from_millis(20));
    }
    h.start_with_readiness(350, 500);
    let failed = h.wait(|j| j["phase"] == "recovery");
    assert!(failed["pid"].is_null());
    assert_eq!(failed["confirmed"], before["confirmed"]);
    assert_eq!(failed["fallback"], before["fallback"]);
    assert_eq!(failed["rejected"], before["rejected"]);
    assert!(failed["last_error"].as_str().unwrap().contains("writer"));
    let generation = failed["generation"].clone();
    thread::sleep(Duration::from_millis(700));
    assert_eq!(h.status()["generation"], generation);
}

#[test]
fn native_feature_once_leaves_waiting_child_and_unrelated_stale_claim_untouched() {
    let h = Harness::new(250);
    h.confirmed(&h.server, "initial");
    let feature = |id: &str| h.ok(&["feature", "--id", id, "--title", id, "--actor", "Test"]);
    let unrelated = feature("other-feature")["planning"].as_i64().unwrap();
    let scoped = feature("scoped-feature");
    let child = scoped["planning"].as_i64().unwrap();
    let database = h.home().join("data/board.sqlite");
    // Seed an expired claim and future retry in the disposable server only.
    panda_board::Board::open(&database)
        .unwrap()
        .claim(unrelated, "old-test-worker", 1, 1)
        .unwrap();
    let db = rusqlite::Connection::open(database).unwrap();
    db.execute(
        "INSERT INTO runtime_queue(card_id,retry_at,reason) VALUES(?1,?2,'fixture backoff')",
        rusqlite::params![child, i64::MAX],
    )
    .unwrap();
    let before = h.ok(&["board"]);
    let cards = before["cards"].as_array().unwrap();
    let card = |id| cards.iter().find(|c| c["id"] == id).unwrap();
    assert_eq!(card(unrelated)["column"], "InProgress");
    assert_eq!(card(unrelated)["reasons"], serde_json::json!([]));
    assert_eq!(card(child)["reasons"], serde_json::json!([]));
    assert_eq!(card(child)["waiting"]["retry_at"], i64::MAX);
    let result = h.cmd(&[
        "run",
        "--repo",
        h.home().to_str().unwrap(),
        "--feature-card",
        &scoped["feature"].to_string(),
        "--once",
    ]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(h.ok(&["board"]), before);
    let claims: i64 = db
        .query_row("SELECT COUNT(*) FROM claims", [], |r| r.get(0))
        .unwrap();
    assert_eq!(claims, 1, "the scoped runner must not claim either card");
    assert!(!h.home().join("runner-pending").exists());
}

#[test]
fn unattended_worker_drains_bootstrap_graph_through_verified_git_revision() {
    let h = Harness::new(250);
    h.confirmed(&h.server, "initial");
    let repo = h.home().join("project");
    fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let result = Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q"]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "-c",
        "commit.gpgSign=false",
        "commit",
        "-qm",
        "Base",
        "--allow-empty",
    ]);
    let old = git(&["rev-parse", "HEAD"]);
    let python = Command::new("which").arg("python3").output().unwrap();
    let codex = h.home().join("fixture-cli");
    let script = include_str!("fixtures/codex_stub.py").replace(
        "#!PYTHON",
        &format!("#!{}", String::from_utf8(python.stdout).unwrap().trim()),
    );
    fs::write(&codex, script).unwrap();
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();
    h.ok(&["bootstrap"]);
    let extra = h.ok(&[
        "feature",
        "--id",
        "other",
        "--title",
        "Add a test note",
        "--actor",
        "Sera",
    ]);
    let result = h.cmd(&[
        "run",
        "--repo",
        repo.to_str().unwrap(),
        "--codex",
        codex.to_str().unwrap(),
        "--once",
    ]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let board = h.ok(&["board"]);
    let cards = board["cards"].as_array().unwrap();
    let by_key = |key: &str| cards.iter().find(|c| c["key"] == key).unwrap();
    for key in [
        "plan",
        "definition",
        "challenge",
        "revision",
        "approval",
        "implement",
        "integrate",
        "verify",
    ] {
        assert_eq!(by_key(key)["column"], "Done", "{board}");
    }
    let extra_cards = cards
        .iter()
        .filter(|c| c["parent_id"] == extra["feature"])
        .collect::<Vec<_>>();
    assert_eq!(extra_cards.len(), 6, "{board}");
    assert!(extra_cards.iter().all(|c| c["column"] == "Done"), "{board}");
    assert_eq!(by_key("release")["column"], "Backlog");
    assert_eq!(by_key("release")["reasons"], serde_json::json!([]));
    let result = h.ok(&["history", &by_key("verify")["id"].to_string()]);
    let checked: Value =
        serde_json::from_str(result["products"][0]["payload"].as_str().unwrap()).unwrap();
    assert_eq!(checked["verdict"], "passed");
    let sha = checked["commit"].as_str().unwrap();
    assert_ne!(sha, old);
    assert_eq!(git(&["show", &format!("{sha}:feature.txt")]), "implemented");
    assert_eq!(git(&["rev-parse", "HEAD"]), old);
    assert!(!repo.join("feature.txt").exists());
}
