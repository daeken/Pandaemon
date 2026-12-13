//! Operator-facing handoff from the verification card to the stable supervisor.
//! Select commits from the board, never from an agent's build directory.
use crate::{
    local,
    protocol::Request,
    releases::{self, Outcome, Receipt},
};
use anyhow::{Context, Result, ensure};
use panda_board::{Dependency, Product};
use panda_worker::Workspace;
use serde_json::Value;
use std::{
    fs,
    path::Path,
    process::Command,
    thread::sleep,
    time::{Duration, Instant},
};

fn revision(integrated: &Product, verification: &Product) -> Result<String> {
    ensure!(
        integrated.name == "integrated-revision"
            && integrated.kind == "integration"
            && verification.name == "verification-result"
            && verification.kind == "verification",
        "invalid release products"
    );
    ensure!(
        verification
            .inputs
            .iter()
            .any(|i| i.product_id == integrated.id && i.revision == integrated.revision),
        "verification did not consume this integration"
    );
    let source: Value = serde_json::from_str(&integrated.payload)?;
    let checked: Value = serde_json::from_str(&verification.payload)?;
    let sha = source["commit"]
        .as_str()
        .context("integration has no commit")?;
    ensure!(
        matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid commit"
    );
    ensure!(
        checked["verdict"] == "passed" && checked["commit"] == sha,
        "this commit did not pass verification"
    );
    Ok(sha.to_owned())
}

fn evidence(home: &Path, id: i64) -> Result<(String, Value)> {
    let history = local::board(home, Request::History { id })?;
    let card = &history["card"];
    ensure!(
        card["kind"] == "release" && card["key"] == "release",
        "expected a release card"
    );
    ensure!(
        history["truncated"]["dependencies"].is_null(),
        "incomplete dependencies"
    );
    let deps: Vec<Dependency> = serde_json::from_value(history["dependencies"].clone())?;
    let mut integrated = None;
    let mut verification = None;
    ensure!(deps.len() == 2, "unexpected release graph");
    for dep in deps {
        if let Dependency::Delivery { card_id, name } = dep {
            let upstream = local::board(home, Request::History { id: card_id })?;
            let products: Vec<Product> = serde_json::from_value(upstream["products"].clone())?;
            let p = products
                .into_iter()
                .rev()
                .find(|p| p.card_id == card_id && p.name == name)
                .context("missing release input")?;
            match name.as_str() {
                "integrated-revision" => integrated = Some(p),
                "verification-result" => verification = Some(p),
                _ => {}
            }
        }
    }
    Ok((
        revision(
            &integrated.context("missing integration")?,
            &verification.context("missing verification")?,
        )?,
        card.clone(),
    ))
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
    let (sha, card) = evidence(home, id)?;
    let deploy_id = format!("card-{id}-{sha}");
    let mut receipt = if let Some(old) = releases::read(home)?.deployments.remove(&deploy_id) {
        ensure!(
            old.release.source == sha && old.card == Some(id.to_string()),
            "conflicting deployment ID"
        );
        old
    } else {
        ensure!(
            card["reasons"] == serde_json::json!([]) && card["waiting"].is_null(),
            "release is not ready"
        );
        let workspace = Workspace::open_pinned(&home.join("workspaces"), repo, id, &sha)?;
        check_checkout(workspace.path(), &sha)?;
        let target = home.join("builds").join(&sha);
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
        check_checkout(workspace.path(), &sha)?;
        ensure!(
            evidence(home, id)? == (sha.clone(), card),
            "release inputs or admission changed during build"
        );
        let release = releases::stage(home, &target.join("release/panda-server"), sha, None)?;
        releases::submit(
            home,
            deploy_id.clone(),
            Some(release),
            Some(id.to_string()),
            false,
        )?
    };
    let deadline = Instant::now() + Duration::from_secs(600);
    while wait && matches!(receipt.outcome, Outcome::Queued | Outcome::Pending) {
        ensure!(
            Instant::now() < deadline,
            "deployment is still pending; inspect panda status"
        );
        sleep(Duration::from_millis(200));
        receipt = releases::read(home)?
            .deployments
            .remove(&deploy_id)
            .context("receipt disappeared")?;
    }
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use panda_board::Input;
    use serde_json::json;
    #[test]
    fn verification_must_cover_the_same_revision_and_commit() {
        let sha = "c".repeat(40);
        let source = Product {
            id: 7,
            card_id: 11,
            revision: 2,
            name: "integrated-revision".into(),
            kind: "integration".into(),
            payload: json!({"commit":sha}).to_string(),
            criteria: "checked".into(),
            creator: "test".into(),
            inputs: vec![],
        };
        let mut check = Product {
            id: 8,
            card_id: 12,
            revision: 1,
            name: "verification-result".into(),
            kind: "verification".into(),
            payload: json!({"commit":sha,"verdict":"passed"}).to_string(),
            inputs: vec![Input {
                product_id: 7,
                revision: 1,
            }],
            ..source.clone()
        };
        assert!(revision(&source, &check).is_err());
        check.inputs[0].revision = 2;
        assert_eq!(revision(&source, &check).unwrap(), sha);
        check.payload = json!({"commit":"a".repeat(40),"verdict":"passed"}).to_string();
        assert!(revision(&source, &check).is_err());
        check.payload = json!({"commit":sha,"verdict":"failed"}).to_string();
        assert!(revision(&source, &check).is_err());
    }
}
