//! A board snapshot from the admitted candidate after its scheduler has stopped.
use anyhow::Result;
use serde_json::Value;
use std::{
    env,
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

// The included source's unit-test helpers are unused without libtest.
#[allow(dead_code)]
mod candidate {
    include!("../src/bin/panda-server.rs");

    pub(super) use scheduler_stop::ARM_FILE;

    pub(super) fn run() -> anyhow::Result<()> {
        main()
    }
}

const TEST: &str = "healthy_board_read_with_stopped_scheduler_reverts_trial";
const CLI: &str = env!("CARGO_BIN_EXE_panda");
const SERVER: &str = env!("CARGO_BIN_EXE_panda-server");
const SUPERVISOR: &str = env!("CARGO_BIN_EXE_panda-supervisor");
const FAILURE: &str = "readiness check failed: synthetic scheduler is unavailable";
const EDITOR: &str = "Trial editor";
const TITLE: &str = "Title acknowledged by the candidate";

fn main() -> Result<()> {
    // The supervisor launches the staged executable directly. Its ordinary
    // server main owns the socket and reports its own staged build digest.
    let args: Vec<_> = env::args().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "--generation") {
        return candidate::run();
    }
    // Keep common cargo test selectors usable with this dual-entry executable.
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--list" => {
                println!("{TEST}: test");
                return Ok(());
            }
            "--skip" if args.next().is_some_and(|filter| TEST.contains(filter)) => return Ok(()),
            "--ignored" => return Ok(()),
            filter if !filter.starts_with('-') && !TEST.contains(filter) => return Ok(()),
            _ => {}
        }
    }
    healthy_board_read_with_stopped_scheduler_reverts_trial();
    println!("test {TEST} ... ok");
    Ok(())
}

struct Home {
    dir: TempDir,
    supervisor: Option<Child>,
}

impl Home {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            supervisor: None,
        }
    }

    fn command(&self, executable: impl AsRef<Path>) -> Command {
        let mut cmd = Command::new(executable.as_ref());
        cmd.env_clear()
            .env("HOME", self.dir.path())
            .env("TMPDIR", self.dir.path())
            .current_dir(self.dir.path())
            .stdin(Stdio::null());
        cmd
    }

    fn start(&mut self, trial_ms: &str) {
        assert!(self.supervisor.is_none());
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.path().join("supervisor.log"))
            .unwrap();
        self.supervisor = Some(
            self.command(SUPERVISOR)
                .arg("--home")
                .arg(self.dir.path())
                .args([
                    "--readiness-ms",
                    "5000",
                    "--probe-ms",
                    "250",
                    "--trial-ms",
                    trial_ms,
                ])
                .stdout(log.try_clone().unwrap())
                .stderr(log)
                .spawn()
                .unwrap(),
        );
        self.wait("supervisor started", |status| {
            status["supervisor_running"] == true
        });
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.supervisor.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn cli(&self, args: &[&str]) -> Output {
        self.command(CLI)
            .arg("--home")
            .arg(self.dir.path())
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

    fn wait(&self, label: &str, ready: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let status = self.json(&["status"]);
            if ready(&status) {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "{label}: {status:#}\n{}",
                fs::read_to_string(self.dir.path().join("supervisor.log")).unwrap_or_default(),
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn assert_quarantined(&self, candidate: &Path, id: &str) {
        let denied = self.cli(&deploy_args(candidate, id));
        let stderr = String::from_utf8_lossy(&denied.stderr);
        assert!(
            !denied.status.success() && stderr.contains("quarantined build"),
            "{stderr}"
        );
        assert!(self.json(&["status"])["deployments"][id].is_null());
    }

    fn assert_preserved(&self, edited: &Value) {
        assert_snapshot(&self.json(&["board"]), edited);
        let history = self.json(&["history", "1"]);
        let rows: Vec<_> = history["revisions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["card"]["revision"] == edited["revision"])
            .collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["attribution"]["actor"], EDITOR);
        assert_eq!(rows[0]["card"]["title"], TITLE);
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        self.stop(); // The real server exits on EOF of the private control socket.
    }
}

fn deploy_args<'a>(binary: &'a Path, id: &'a str) -> [&'a str; 6] {
    [
        "deploy",
        binary.to_str().unwrap(),
        "--id",
        id,
        "--source",
        "scheduler-regression",
    ]
}

fn generation(status: &Value) -> u64 {
    status["generation"].as_u64().unwrap()
}

fn assert_snapshot(board: &Value, edited: &Value) {
    let cards = board["cards"].as_array().unwrap();
    assert_eq!(cards.len(), 1);
    assert_eq!(board["total_cards"], 1);
    assert_eq!(board["truncated"], 0);
    for field in ["id", "title", "revision", "paused"] {
        assert_eq!(cards[0][field], edited[field], "snapshot field {field}");
    }
}

fn healthy_board_read_with_stopped_scheduler_reverts_trial() {
    let mut home = Home::new();
    let candidate: PathBuf = env::current_exe().unwrap();
    home.start("200");
    let baseline = home.json(&deploy_args(Path::new(SERVER), "baseline"))["release"].clone();
    let first = home.wait("baseline confirmed", |status| {
        status["deployments"]["baseline"]["outcome"] == "confirmed"
    });
    let root = home.json(&["show"]);
    let paused = home.json(&[
        "update",
        "1",
        "--revision",
        &root["revision"].to_string(),
        "--pause",
        "paused",
        "--actor",
        "Baseline editor",
    ]);
    assert_eq!(paused["paused"], true);

    // A long trial lets the test drive the fault, not race promotion.
    home.stop();
    home.start("60000");
    let before = home.wait("confirmed server after restart", |status| {
        status["phase"] == "running" && generation(status) > generation(&first)
    });
    let trial_release = home.json(&deploy_args(&candidate, "trial"))["release"].clone();
    assert_ne!(trial_release["sha256"], baseline["sha256"]);
    let trial = home.wait("candidate in trial", |status| {
        status["phase"] == "trial" && status["pending"] == "trial"
    });
    assert_eq!(trial["confirmed"], baseline);
    assert!(generation(&trial) > generation(&before));

    let edited = home.json(&[
        "update",
        "1",
        "--revision",
        &paused["revision"].to_string(),
        "--title",
        TITLE,
        "--actor",
        EDITOR,
    ]);
    assert_eq!(edited["title"], TITLE);
    assert_eq!(edited["paused"], true);
    assert_ne!(edited["revision"], paused["revision"]);

    let arm = home.dir.path().join("data").join(candidate::ARM_FILE);
    fs::write(&arm, b"").unwrap();
    // This CLI request travels through the unmodified supervisor to the
    // candidate. The arm is only consumed once its scheduler inbox is closed,
    // before that same request executes the real board read and sends its reply.
    // A read from baseline could not have consumed the arm.
    assert_snapshot(&home.json(&["board"]), &edited);
    assert!(
        !arm.try_exists().unwrap(),
        "candidate did not trip the fault"
    );

    // No operator rollback or kill: observe the supervisor's own health check
    // fail and the previously confirmed release come back in a new generation.
    let recovered = home.wait("automatic fallback", |status| {
        status["phase"] == "running" && status["deployments"]["trial"]["outcome"] == "failed"
    });
    assert!(generation(&recovered) > generation(&trial));
    assert_eq!(recovered["confirmed"], baseline);
    assert!(recovered["pending"].is_null());
    let receipt = &recovered["deployments"]["trial"];
    assert_eq!(receipt["release"], trial_release);
    let reason = receipt["reason"].as_str().unwrap();
    assert!(reason.starts_with(FAILURE), "unexpected failure: {reason}");
    let diagnostic = home.dir.path().join(receipt["log"].as_str().unwrap());
    assert!(fs::read_to_string(diagnostic).unwrap().contains(reason));
    assert!(
        recovered["rejected"]
            .as_array()
            .unwrap()
            .contains(&trial_release["sha256"])
    );
    home.assert_preserved(&edited);
    home.assert_quarantined(&candidate, "retry-before-restart");

    home.stop();
    assert_eq!(home.json(&["status"])["supervisor_running"], false);
    home.start("60000");
    let restarted = home.wait("confirmed server after supervisor restart", |status| {
        status["phase"] == "running" && generation(status) > generation(&recovered)
    });
    assert_eq!(restarted["confirmed"], baseline);
    assert_eq!(restarted["deployments"]["trial"], *receipt);
    assert_eq!(restarted["rejected"], recovered["rejected"]);
    home.assert_quarantined(&candidate, "retry-after-restart");
    home.assert_preserved(&edited);
}
