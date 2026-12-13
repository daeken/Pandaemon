//! Opt-in subscription smoke test; never touches a real board or project files.
use anyhow::{Result, ensure};
use pandaemon::{auth, native};
use std::{fs, path::PathBuf, process::Command};

#[test]
#[ignore = "uses a live OpenAI subscription; set PANDAEMON_SMOKE_HOME to the signed-in home"]
fn native_subscription_edits_disposable_worktree() -> Result<()> {
    let home = PathBuf::from(std::env::var("PANDAEMON_SMOKE_HOME")?).canonicalize()?;
    auth::refresh(&home)?;
    let secrets = auth::secrets(&home);
    let temp = tempfile::tempdir()?;
    let repo = temp.path().join("fixture");
    fs::create_dir(&repo)?;
    let git = |args: &[&str]| -> Result<()> {
        ensure!(
            Command::new("git")
                .current_dir(&repo)
                .args(args)
                .status()?
                .success()
        );
        Ok(())
    };
    git(&["init", "-q"])?;
    fs::write(repo.join("state.txt"), "status: pending\n")?;
    git(&["add", "state.txt"])?;
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-qm",
        "fixture",
    ])?;
    git(&["worktree", "add", "-q", "--detach", "../work", "HEAD"])?;
    let work = temp.path().join("work").canonicalize()?;
    for (writable, task, expected) in [
        (
            false,
            "Read state.txt and report its status value.",
            "pending",
        ),
        (
            true,
            "Read state.txt, replace its status value with ready, preserving whitespace, then report the new status value.",
            "ready",
        ),
    ] {
        let prompt = format!("{task} Reply with JSON {{\"status\":\"<value>\"}}.");
        let answer = native::invoke(&secrets, &work, &prompt, writable, &mut || Ok(()))?;
        let result: serde_json::Value = serde_json::from_str(&answer)?;
        ensure!(result["status"] == expected);
        ensure!(fs::read_to_string(work.join("state.txt"))? == format!("status: {expected}\n"));
        ensure!(fs::read_to_string(repo.join("state.txt"))? == "status: pending\n");
    }
    Ok(())
}
