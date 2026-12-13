//! Operator-facing handoff from the verification card to the stable supervisor.
//! Select commits from the board, never from an agent's build directory.
use crate::{
    local,
    protocol::Request,
    releases::{self, Outcome, Receipt},
    runtime::release::{EVIDENCE_OP, Evidence},
};
use anyhow::{Context, Result, ensure};
use panda_worker::Workspace;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::Command,
    thread::sleep,
    time::{Duration, Instant},
};

#[derive(Deserialize, PartialEq)]
struct Snapshot {
    evidence: Evidence,
    card: Value,
}

fn evidence(home: &Path, id: i64) -> Result<Snapshot> {
    let value = local::board(home, Request::Agent(json!({"op":EVIDENCE_OP,"card":id})))
        .with_context(|| format!("cannot validate release evidence for card {id}"))?;
    Ok(serde_json::from_value(value)?)
}

fn check_checkout(path: &Path, sha: &str) -> Result<()> {
    let run = |args: &[&str]| -> Result<String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(path)
            .args(args)
            .output()?;
        ensure!(out.status.success(), "failed to inspect release worktree");
        Ok(String::from_utf8(out.stdout)?.trim().to_owned())
    };
    ensure!(
        run(&["rev-parse", "HEAD"])? == sha
            && run(&["status", "--porcelain", "--untracked-files=all"])?.is_empty(),
        "release checkout must be clean and pinned to the verified revision"
    );
    Ok(())
}

pub fn verified(home: &Path, repo: &Path, id: i64, wait: bool) -> Result<Receipt> {
    let snapshot = evidence(home, id)?;
    let sha = &snapshot.evidence.commit;
    let deploy_id = &snapshot.evidence.deployment;
    let mut receipt = if let Some(old) = releases::read(home)?.deployments.remove(deploy_id) {
        old
    } else {
        ensure!(
            snapshot.card["reasons"] == json!([]) && snapshot.card["waiting"].is_null(),
            "release is not ready"
        );
        let workspace = Workspace::open_pinned(&home.join("workspaces"), repo, id, sha)?;
        check_checkout(workspace.path(), sha)?;
        let target = home.join("builds").join(sha);
        fs::create_dir_all(&target)?;
        let status = Command::new("cargo")
            .current_dir(workspace.path())
            .args([
                "build",
                "--release",
                "--locked",
                "--bin",
                "panda-server",
                "--target-dir",
            ])
            .arg(&target)
            .status()?;
        ensure!(status.success(), "release build failed");
        check_checkout(workspace.path(), sha)?;
        ensure!(
            evidence(home, id)? == snapshot,
            "release inputs or admission changed during build"
        );
        let release = releases::stage(
            home,
            &target.join("release/panda-server"),
            sha.clone(),
            None,
        )?;
        releases::submit(
            home,
            deploy_id.clone(),
            Some(release),
            Some(id.to_string()),
            false,
        )?
    };
    ensure!(
        receipt.id == *deploy_id
            && receipt.release.source == *sha
            && receipt.card == Some(id.to_string()),
        "conflicting deployment ID"
    );
    let deadline = Instant::now() + Duration::from_secs(600);
    while wait && matches!(receipt.outcome, Outcome::Queued | Outcome::Pending) {
        ensure!(
            Instant::now() < deadline,
            "deployment is still pending; inspect panda status"
        );
        sleep(Duration::from_millis(200));
        receipt = releases::read(home)?
            .deployments
            .remove(deploy_id)
            .context("receipt disappeared")?;
    }
    Ok(receipt)
}
