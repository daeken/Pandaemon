//! Process evidence: gates are driven by acknowledgements on private IPC, not
//! by racing a polled phase. Only the points without IPC use cfg(test) gates.
#![cfg(unix)]

use serde_json::Value;
use std::{
    env,
    fs::{self, OpenOptions},
    os::unix::{fs::PermissionsExt, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

// Compile the same supervisor source into this test executable so it can be
// killed at exact non-IPC cut points. All restarts use the shipped executable.
use pandaemon::{digest, protocol};
#[path = "../src/child.rs"]
mod child;
#[path = "../src/local.rs"]
#[allow(dead_code)]
mod local;
#[path = "../src/releases.rs"]
#[allow(dead_code)]
mod releases;
#[path = "../src/snapshot.rs"]
mod snapshot;
#[path = "../src/supervisor.rs"]
mod supervisor;

const SUPERVISOR: &str = env!("CARGO_BIN_EXE_panda-supervisor");
const PANDA: &str = env!("CARGO_BIN_EXE_panda");
const SERVER: &str = env!("CARGO_BIN_EXE_panda-server");
const READINESS_MS: u64 = 3_000;
const PROBE_MS: u64 = 250;
const LONG_TRIAL_MS: u64 = 60_000;
const PROMOTION_TRIAL_MS: u64 = 5_000;

#[test]
#[ignore = "only run as a subprocess of the crash harness"]
fn supervisor_child() {
    let home = env::var_os("PANDA_TEST_HOME").expect("not a harness subprocess");
    assert!(env::var_os("PANDA_TEST_TRANSITION_POINT").is_some());
    supervisor::run(
        releases::open_home(Some(home.into())).unwrap(),
        supervisor::Timing {
            readiness: Duration::from_millis(READINESS_MS),
            probe: Duration::from_millis(PROBE_MS),
            trial: Duration::from_millis(PROMOTION_TRIAL_MS),
        },
    )
    .unwrap();
}

struct Harness {
    dir: TempDir,
    supervisor: Option<Child>,
}

impl Harness {
    fn new() -> Self {
        let h = Self {
            dir: tempfile::tempdir().unwrap(),
            supervisor: None,
        };
        let python = h.command("which").arg("python3").output().unwrap();
        assert!(
            python.status.success(),
            "python3 is required for the IPC fixture"
        );
        let python = String::from_utf8(python.stdout).unwrap();
        for role in ["baseline", "candidate"] {
            let script = include_str!("fixtures/transition_server.py")
                .replace("#!PYTHON", &format!("#!{}", python.trim()))
                .replace("FIXTURE_ROLE", &serde_json::to_string(role).unwrap())
                .replace("REAL_SERVER", &serde_json::to_string(SERVER).unwrap())
                .replace("FIXTURE_HOME", &serde_json::to_string(h.home()).unwrap());
            let path = h.home().join(role);
            fs::write(&path, script).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        h
    }

    fn home(&self) -> &Path {
        self.dir.path()
    }

    fn command(&self, exe: impl AsRef<Path>) -> Command {
        let mut cmd = Command::new(exe.as_ref());
        cmd.env_clear()
            .env("PATH", env::var_os("PATH").unwrap())
            .env("HOME", self.home())
            .env("TMPDIR", self.home())
            .current_dir(self.home())
            .stdin(Stdio::null());
        cmd
    }

    fn start(&mut self, trial_ms: u64, point: Option<&str>) {
        assert!(self.supervisor.is_none());
        let mut cmd = if let Some(point) = point {
            let mut cmd = self.command(env::current_exe().unwrap());
            cmd.args(["--ignored", "--exact", "supervisor_child", "--nocapture"])
                .env("PANDA_TEST_HOME", self.home())
                .env("PANDA_TEST_TRANSITION_POINT", point);
            cmd
        } else {
            let mut cmd = self.command(SUPERVISOR);
            cmd.arg("--home").arg(self.home()).args([
                "--readiness-ms",
                &READINESS_MS.to_string(),
                "--probe-ms",
                &PROBE_MS.to_string(),
                "--trial-ms",
                &trial_ms.to_string(),
            ]);
            cmd
        };
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.home().join("supervisor.log"))
            .unwrap();
        self.supervisor = Some(
            cmd.stdout(log.try_clone().unwrap())
                .stderr(log)
                .spawn()
                .unwrap(),
        );
        self.wait("supervisor lock", |j| j["supervisor_running"] == true);
    }

    fn kill(&mut self) {
        let child = self.supervisor.as_mut().unwrap();
        child.kill().unwrap();
        let exit = child.wait().unwrap();
        self.supervisor = None;
        assert_eq!(exit.signal(), Some(libc::SIGKILL));
    }

    fn cli(&self, args: &[&str]) -> Output {
        self.command(PANDA)
            .arg("--home")
            .arg(self.home())
            .args(args)
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.cli(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn deploy(&self, role: &str, id: &str) -> Value {
        self.json(&[
            "deploy",
            self.home().join(role).to_str().unwrap(),
            "--id",
            id,
            "--source",
            "fixture",
        ])
    }

    fn status(&self) -> Value {
        self.json(&["status"])
    }

    fn wait(&self, label: &str, ready: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let status = self.status();
            if ready(&status) {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "{label}: {status:#}\n{}",
                self.log("supervisor.log")
            );
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn log(&self, path: impl Into<PathBuf>) -> String {
        fs::read_to_string(self.home().join(path.into())).unwrap_or_default()
    }

    fn reached(&self, point: &str) -> Value {
        self.wait(point, |_| self.log("reached") == point);
        // The status read in wait() can precede the marker becoming visible.
        self.status()
    }

    fn edit(&self, title: &str, actor: &str) -> Value {
        let revision = self.json(&["show"])["revision"].to_string();
        let edit = self.json(&[
            "edit",
            "--revision",
            &revision,
            "--title",
            title,
            "--paused",
            "true",
            "--actor",
            actor,
        ]);
        assert_eq!(edit["title"], title);
        assert_eq!(edit["paused"], true);
        edit
    }

    fn assert_edit(&self, edit: &Value, actor: &str) {
        assert_eq!(&self.json(&["show"]), edit);
        let history = self.json(&["history", "1"]);
        let matching: Vec<_> = history["revisions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["card"]["revision"] == edit["revision"])
            .collect();
        assert_eq!(matching.len(), 1);
        assert_eq!(matching[0]["attribution"]["actor"], actor);
        assert_eq!(matching[0]["card"]["title"], edit["title"]);
    }

    fn assert_no_second_writer(&self) {
        let out = self
            .command(SERVER)
            .current_dir(self.home().join("data"))
            .args(["--generation", "999"])
            .output()
            .unwrap();
        assert!(!out.status.success());
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("another server owns the writer lock"), "{err}");
    }

    fn baseline(&mut self, point: Option<&str>) -> (Value, Value) {
        self.start(200, None);
        self.deploy("baseline", "first");
        let first = self.wait("baseline confirmed", |j| {
            j["deployments"]["first"]["outcome"] == "confirmed"
        });
        let edit = self.edit("acknowledged before deploy", "Baseline editor");
        self.kill();
        self.start(LONG_TRIAL_MS, point);
        let running = self.wait("baseline active again", |j| {
            j["phase"] == "running" && generation(j) > generation(&first)
        });
        (running, edit)
    }

    fn assert_failed(&self, state: &Value, baseline: &Value, candidate: &Value, reason: &str) {
        assert_eq!(state["confirmed"], baseline["confirmed"]);
        assert_eq!(state["fallback"], baseline["fallback"]);
        assert_eq!(
            state["deployments"]["first"],
            baseline["deployments"]["first"]
        );
        assert_eq!(state["deployments"]["next"]["outcome"], "failed");
        assert_eq!(state["deployments"]["next"]["release"], *candidate);
        assert!(state["pending"].is_null());
        assert!(
            state["rejected"]
                .as_array()
                .unwrap()
                .contains(&candidate["sha256"])
        );
        let failure = state["deployments"]["next"]["reason"].as_str().unwrap();
        assert!(
            failure.contains(reason),
            "{failure:?} did not contain {reason:?}"
        );
        assert!(self.log("logs/deploy-next.log").contains(reason));
        let retry = self.cli(&[
            "deploy",
            self.home().join("candidate").to_str().unwrap(),
            "--id",
            "without-retry",
            "--source",
            "fixture",
        ]);
        assert!(!retry.status.success());
        assert!(String::from_utf8_lossy(&retry.stderr).contains("quarantined"));
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        // Unstick the deliberately persistent orphan even after an assertion.
        let _ = fs::write(self.home().join("release"), "");
        if let Some(mut child) = self.supervisor.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn generation(j: &Value) -> u64 {
    j["generation"].as_u64().unwrap()
}

fn assert_pending(at_gate: &Value, baseline: &Value, phase: &str) {
    assert_eq!(at_gate["phase"], phase);
    assert_eq!(at_gate["pending"], "next");
    assert_eq!(at_gate["deployments"]["next"]["outcome"], "pending");
    assert_eq!(at_gate["confirmed"], baseline["confirmed"]);
}

fn kill_at_transition(point: &str, phase: &str, journal_phase: &str) {
    let mut h = Harness::new();
    let test_gate = (point == "preparing").then_some(point);
    let (baseline, edit) = h.baseline(test_gate);
    fs::write(h.home().join("arm"), point).unwrap();
    let candidate = h.deploy("candidate", "next")["release"].clone();
    let at_gate = h.reached(point);
    assert_pending(&at_gate, &baseline, phase);
    assert!(!h.home().join("candidate-admitted").exists());
    assert_eq!(
        h.home().join("backups/next").is_dir(),
        matches!(phase, "starting_trial" | "trial")
    );
    h.assert_no_second_writer();
    h.kill();
    assert_eq!(h.status()["supervisor_running"], false);
    h.start(LONG_TRIAL_MS, None);
    let recovered = h.wait("recovered confirmed release", |j| {
        j["phase"] == "running" && generation(j) > generation(&at_gate)
    });
    h.assert_failed(
        &recovered,
        &baseline,
        &candidate,
        &format!("interrupted during {journal_phase}"),
    );
    h.assert_edit(&edit, "Baseline editor");
    h.assert_no_second_writer();
}

#[test]
fn kill_during_rehearsal() {
    kill_at_transition("rehearsing", "rehearsing", "Rehearsing");
}

#[test]
fn kill_after_drain_before_preparing() {
    kill_at_transition("draining", "draining", "Draining");
}

#[test]
fn kill_after_preparing_record_before_backup() {
    kill_at_transition("preparing", "preparing", "Preparing");
}

#[test]
fn kill_before_startup_probe_reply() {
    kill_at_transition("startup", "starting_trial", "StartingTrial");
}

#[test]
fn kill_after_trial_record_before_admit() {
    kill_at_transition("before-admit", "trial", "Trial");
}

fn kill_at_promotion(point: &str, promoted: bool) {
    let mut h = Harness::new();
    let (baseline, _) = h.baseline(Some(point));
    let candidate = h.deploy("candidate", "next")["release"].clone();
    h.wait("candidate admitted", |j| {
        j["phase"] == "trial" && h.home().join("candidate-admitted").exists()
    });
    let edit = h.edit("acknowledged during trial", "Trial editor");
    let at_gate = h.reached(point);
    if promoted {
        assert_eq!(at_gate["phase"], "running");
        assert_eq!(at_gate["deployments"]["next"]["outcome"], "confirmed");
        assert_eq!(at_gate["confirmed"], candidate);
        assert_eq!(at_gate["fallback"], baseline["confirmed"]);
        assert!(at_gate["pending"].is_null());
    } else {
        assert_pending(&at_gate, &baseline, "trial");
    }
    assert!(h.home().join("backups/next/board.sqlite").is_file());
    h.assert_no_second_writer();
    h.kill();
    let offline = h.status();
    assert_eq!(offline["supervisor_running"], false);
    assert_eq!(offline["deployments"], at_gate["deployments"]);
    h.start(LONG_TRIAL_MS, None);
    let recovered = h.wait("running after promotion-boundary kill", |j| {
        j["phase"] == "running" && generation(j) > generation(&at_gate)
    });
    if promoted {
        assert_eq!(recovered["confirmed"], candidate);
        assert_eq!(recovered["fallback"], baseline["confirmed"]);
        assert_eq!(recovered["deployments"], at_gate["deployments"]);
        assert_eq!(recovered["rejected"], at_gate["rejected"]);
    } else {
        h.assert_failed(
            &recovered,
            &baseline,
            &candidate,
            "interrupted during Trial",
        );
    }
    h.assert_edit(&edit, "Trial editor");
    h.assert_no_second_writer();
}

#[test]
fn kill_immediately_before_promotion_write() {
    kill_at_promotion("before-promotion", false);
}

#[test]
fn kill_immediately_after_durable_promotion() {
    kill_at_promotion("after-promotion", true);
}

#[test]
fn surviving_trial_writer_forces_restart_to_fail_closed() {
    let mut h = Harness::new();
    let (baseline, _) = h.baseline(None);
    let launches = h.log("baseline-launches");
    fs::write(h.home().join("arm"), "orphan").unwrap();
    let candidate = h.deploy("candidate", "next")["release"].clone();
    let trial = h.reached("orphan");
    assert_pending(&trial, &baseline, "starting_trial");
    h.kill();
    h.assert_no_second_writer(); // the real orphan still holds writer.lock
    h.start(LONG_TRIAL_MS, None);
    let failed_closed = h.wait("fail closed", |j| j["phase"] == "recovery");
    assert_eq!(generation(&failed_closed), generation(&trial));
    assert!(failed_closed["pid"].is_null());
    assert!(
        failed_closed["last_error"]
            .as_str()
            .unwrap()
            .contains("ownership uncertain")
    );
    assert_eq!(
        h.log("baseline-launches"),
        launches,
        "restart attempted another writer"
    );
    assert!(!h.home().join("candidate-admitted").exists());
    h.assert_failed(
        &failed_closed,
        &baseline,
        &candidate,
        "interrupted during StartingTrial",
    );
    h.assert_no_second_writer();

    fs::write(h.home().join("release"), "").unwrap();
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(h.home().join("data/writer.lock"))
        .unwrap();
    let still_closed = h.wait("orphan relinquished writer lock", |_| {
        lock.try_lock().is_ok()
    });
    assert_eq!(still_closed, failed_closed);
    assert_eq!(h.log("baseline-launches"), launches);
}

fn silent_candidate(point: &str, in_trial: bool) {
    let mut h = Harness::new();
    let (baseline, mut edit) = h.baseline(None);
    let mut actor = "Baseline editor";
    if !in_trial {
        fs::write(h.home().join("arm"), point).unwrap();
    }
    let candidate = h.deploy("candidate", "next")["release"].clone();
    if in_trial {
        h.wait("candidate admitted", |j| {
            j["phase"] == "trial" && h.home().join("candidate-admitted").exists()
        });
        actor = "Trial editor";
        edit = h.edit("acknowledged before silence", actor);
        fs::write(h.home().join("arm"), point).unwrap();
    }
    let at_gate = h.reached(point);
    assert_pending(
        &at_gate,
        &baseline,
        if in_trial { "trial" } else { "starting_trial" },
    );
    let recovered = h.wait("fallback after silent candidate", |j| {
        j["phase"] == "running" && j["deployments"]["next"]["outcome"] == "failed"
    });
    assert!(generation(&recovered) > generation(&at_gate));
    h.assert_failed(
        &recovered,
        &baseline,
        &candidate,
        "waiting for server reply",
    );
    let reason = recovered["deployments"]["next"]["reason"].as_str().unwrap();
    assert_eq!(reason.starts_with("trial startup failed:"), !in_trial);
    assert!(!reason.contains("server exited") && !reason.contains("closed the control channel"));
    assert_eq!(h.home().join("candidate-admitted").exists(), in_trial);
    h.assert_edit(&edit, actor);
    h.assert_no_second_writer();
}

#[test]
fn silent_startup_times_out_without_admission() {
    silent_candidate("startup", false);
}

#[test]
fn silent_admitted_candidate_recovers_acknowledged_edit() {
    silent_candidate("silent-trial", true);
}
