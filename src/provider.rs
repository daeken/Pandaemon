//! Subscription-only adapter for a bounded, ephemeral local Codex invocation.
//! Authentication is read by the CLI from the current user's normal location;
//! this module never opens, copies, or reports credentials.
use anyhow::{Result, bail, ensure};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const LOGIN_TIMEOUT: Duration = Duration::from_secs(20);
const EXEC_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);
const MAX_PROMPT: usize = 512_000;
const MAX_RESPONSE: u64 = 512_000;

#[cfg(unix)]
fn configure_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}
#[cfg(not(unix))]
fn configure_group(_: &mut Command) {}

fn stop(child: &mut Child) {
    #[cfg(unix)]
    {
        // The child starts a private process group. Kill its managed descendants
        // as well, so a timed-out CLI cannot leave its shell running.
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        if let Ok(pid) = i32::try_from(child.id()) {
            unsafe {
                kill(-pid, 9);
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn run_bounded(
    mut command: Command,
    timeout: Duration,
    heartbeat: &mut impl FnMut() -> Result<()>,
) -> Result<()> {
    configure_group(&mut command);
    let mut child = command
        .spawn()
        .map_err(|_| anyhow::anyhow!("could not start Codex CLI"))?;
    let start = Instant::now();
    let mut next_heartbeat = start;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                bail!("Codex CLI exited unsuccessfully");
            }
            Ok(None) => {}
            Err(_) => {
                stop(&mut child);
                bail!("could not monitor Codex CLI");
            }
        }
        let now = Instant::now();
        if now.duration_since(start) >= timeout {
            stop(&mut child);
            bail!("Codex CLI timed out");
        }
        if now >= next_heartbeat {
            if heartbeat().is_err() {
                stop(&mut child);
                bail!("Codex invocation cancelled by heartbeat");
            }
            next_heartbeat = Instant::now() + HEARTBEAT_INTERVAL;
        }
        thread::sleep(Duration::from_millis(100).min(timeout.saturating_sub(start.elapsed())));
    }
}

fn command(codex: &Path) -> Command {
    let mut command = Command::new(codex);
    command.env_clear();
    // No provider API keys, alternate CODEX_HOME, or inherited tool settings.
    for name in ["HOME", "USER", "LOGNAME", "TMPDIR", "LANG", "LC_ALL"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    let mut paths = vec![
        std::path::PathBuf::from("/usr/bin"),
        "/bin".into(),
        "/usr/sbin".into(),
        "/sbin".into(),
        "/opt/homebrew/bin".into(),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        paths.push(std::path::PathBuf::from(home).join(".cargo/bin"));
    }
    if let Ok(path) = std::env::join_paths(paths) {
        command.env("PATH", path);
    }
    command
}

fn bounded_text(path: &Path, max: u64) -> Result<String> {
    let file = File::open(path)
        .map_err(|_| anyhow::anyhow!("Codex did not produce the expected output"))?;
    let mut bytes = Vec::new();
    file.take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow::anyhow!("could not read Codex output"))?;
    ensure!(
        bytes.len() as u64 <= max,
        "Codex output exceeds the size limit"
    );
    String::from_utf8(bytes).map_err(|_| anyhow::anyhow!("Codex output was not UTF-8"))
}

fn invoke_with_timeouts(
    codex: &Path,
    worktree: &Path,
    prompt: &str,
    writable: bool,
    mut heartbeat: impl FnMut() -> Result<()>,
    login_timeout: Duration,
    exec_timeout: Duration,
) -> Result<String> {
    ensure!(
        codex.is_absolute() && worktree.is_absolute(),
        "Codex and worktree paths must be absolute"
    );
    ensure!(worktree.is_dir(), "worktree is unavailable");
    ensure!(
        !prompt.trim().is_empty() && prompt.len() <= MAX_PROMPT,
        "prompt is empty or exceeds the size limit"
    );
    let dir = tempfile::tempdir()
        .map_err(|_| anyhow::anyhow!("could not create private invocation directory"))?;
    let login_out = dir.path().join("login-out");
    let login_err = dir.path().join("login-err");
    let out =
        File::create(&login_out).map_err(|_| anyhow::anyhow!("could not prepare login check"))?;
    let err =
        File::create(&login_err).map_err(|_| anyhow::anyhow!("could not prepare login check"))?;
    let mut login = command(codex);
    login
        .arg("login")
        .arg("status")
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err);
    run_bounded(login, login_timeout, &mut heartbeat)?;
    let auth_out = bounded_text(&login_out, 4096)?;
    let auth_err = bounded_text(&login_err, 4096)?;
    ensure!(
        auth_out
            .lines()
            .chain(auth_err.lines())
            .any(|line| line.trim() == "Logged in using ChatGPT"),
        "Codex must be signed in with ChatGPT"
    );

    let prompt_path = dir.path().join("prompt");
    let output_path = dir.path().join("answer");
    let mut input =
        File::create(&prompt_path).map_err(|_| anyhow::anyhow!("could not prepare prompt"))?;
    input
        .write_all(prompt.as_bytes())
        .map_err(|_| anyhow::anyhow!("could not prepare prompt"))?;
    drop(input);
    let input =
        File::open(&prompt_path).map_err(|_| anyhow::anyhow!("could not prepare prompt"))?;
    let mut exec = command(codex);
    exec.arg("exec")
        .arg("--ephemeral")
        .arg("--ignore-user-config")
        .arg("-C")
        .arg(worktree)
        .arg("--sandbox")
        .arg(if writable {
            "workspace-write"
        } else {
            "read-only"
        })
        .arg("--model")
        .arg("gpt-6.1-terra")
        .arg("-c")
        .arg("model_reasoning_effort=\"xhigh\"")
        // Session flags override project configuration. Do not let a worktree
        // redirect a subscription request to a custom provider or endpoint.
        .arg("-c")
        .arg("model_provider=\"openai\"")
        .arg("-c")
        .arg("openai_base_url=\"https://chatgpt.com/backend-api/codex\"")
        .arg("-c")
        .arg("chatgpt_base_url=\"https://chatgpt.com/backend-api/\"")
        .arg("--json")
        .arg("--output-last-message")
        .arg(&output_path)
        .arg("-")
        .current_dir(worktree)
        .stdin(input)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    run_bounded(exec, exec_timeout, &mut heartbeat)?;
    let answer = bounded_text(&output_path, MAX_RESPONSE)?;
    ensure!(
        !answer.trim().is_empty(),
        "Codex returned an empty response"
    );
    // Explicit cleanup happens here; TempDir also removes everything on errors.
    fs::remove_file(prompt_path)
        .map_err(|_| anyhow::anyhow!("could not remove temporary prompt"))?;
    Ok(answer)
}

pub fn invoke(
    codex: &Path,
    worktree: &Path,
    prompt: &str,
    writable: bool,
    heartbeat: impl FnMut() -> Result<()>,
) -> Result<String> {
    invoke_with_timeouts(
        codex,
        worktree,
        prompt,
        writable,
        heartbeat,
        LOGIN_TIMEOUT,
        EXEC_TIMEOUT,
    )
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fake(body: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("codex");
        fs::write(&cli, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
        (dir, cli)
    }

    #[test]
    fn subscription_success_and_exact_options() -> Result<()> {
        let (dir, cli) = fake(
            r#"
if [ "$1" = login ]; then echo 'Logged in using ChatGPT' >&2; exit 0; fi
[ "$1" = exec ] || exit 2
shift
expect_model=0; expect_effort=0; expect_sandbox=0; expect_ephemeral=0; expect_ignore=0
while [ "$#" -gt 0 ]; do
 case "$1" in
 --model) shift; [ "$1" = gpt-6.1-terra ] && expect_model=1;;
 -c) shift; [ "$1" = 'model_reasoning_effort="xhigh"' ] && expect_effort=1;;
 --sandbox) shift; [ "$1" = read-only ] && expect_sandbox=1;;
 --ephemeral) expect_ephemeral=1;;
 --ignore-user-config) expect_ignore=1;;
 --output-last-message) shift; output="$1";;
 esac
 shift
done
[ "$expect_model$expect_effort$expect_sandbox$expect_ephemeral$expect_ignore" = 11111 ] || exit 3
[ -z "$OPENAI_API_KEY$CODEX_HOME" ] || exit 4
IFS= read -r prompt
[ "$prompt" = 'test prompt' ] || exit 5
printf 'answer' > "$output"
"#,
        );
        let mut heartbeats = 0;
        let result = invoke(&cli, dir.path(), "test prompt\n", false, || {
            heartbeats += 1;
            Ok(())
        })?;
        assert_eq!(result, "answer");
        assert!(heartbeats >= 1);
        Ok(())
    }

    #[test]
    fn rejects_api_key_login_and_suppresses_cli_output() {
        let (dir, cli) = fake(
            "if [ \"$1\" = login ]; then echo 'Logged in using an API key'; exit 0; fi; echo SECRET >&2; exit 3",
        );
        let error = invoke(&cli, dir.path(), "test", true, || Ok(()))
            .unwrap_err()
            .to_string();
        assert!(error.contains("ChatGPT"));
        assert!(!error.contains("SECRET"));
    }

    #[test]
    fn timeout_and_heartbeat_failure_stop_the_cli() {
        let (dir, cli) = fake(
            "if [ \"$1\" = login ]; then echo 'Logged in using ChatGPT'; exit 0; fi; sleep 10",
        );
        let error = invoke_with_timeouts(
            &cli,
            dir.path(),
            "test",
            false,
            || Ok(()),
            Duration::from_secs(2),
            Duration::from_millis(200),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("timed out"));
        let error = invoke_with_timeouts(
            &cli,
            dir.path(),
            "test",
            false,
            || bail!("private failure"),
            Duration::from_secs(2),
            Duration::from_secs(2),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("heartbeat"));
        assert!(!error.contains("private failure"));
    }
}
