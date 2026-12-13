//! Subprocess entry for the macOS offline self-build wrapper, never a shipped CLI.
use super::*;

#[test]
#[ignore = "requires the disposable offline self-build supervisor and assignment"]
fn interrupted_writer() -> Result<()> {
    let root = PathBuf::from(
        std::env::var_os("PANDA_SELF_BUILD_RECOVERY_ROOT").context("missing rehearsal root")?,
    )
    .canonicalize()?;
    ensure!(
        root.parent() == Some(Path::new("/private/tmp"))
            && root
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("panda-self-build.")),
        "not a disposable rehearsal root"
    );
    let home = root.join("panda-home");
    let repo = root.join("repo");
    let fixture: Value = serde_json::from_slice(&fs::read(root.join("native-turns.json"))?)?;
    let base = fixture["base"].as_str().context("missing exact base")?;
    ensure!(
        crate::resume_integration::full_oid(base) && git_head(&repo)? == base,
        "unexpected base"
    );
    let mut claim = fixture["assignment"].clone();
    ensure!(
        claim["job"]["key"] == "implement" && claim["generation"] == 1,
        "not an original implementation claim"
    );
    claim["session"] = json!(fs::read_to_string(root.join("implementation-ticket"))?);
    let turns = fixture["turns"]
        .as_array()
        .context("missing fixture turns")?;
    let mut turn = 0;
    let mut send = |payload| local::board(&home, Request::Agent(payload));
    process_claim(
        &home,
        &repo,
        base,
        claim,
        &mut |path, prompt, writable, heartbeat| {
            ensure!(writable, "expected a native write turn");
            crate::native::invoke_with_test_provider(
                path,
                prompt,
                writable,
                heartbeat,
                |_, input, heartbeat| {
                    if turn > 0 {
                        let receipt: Value = serde_json::from_str(
                            input
                                .last()
                                .and_then(|v| v["content"].as_str())
                                .context("missing tool result")?,
                        )?;
                        ensure!(
                            receipt == json!({"tool_result":{"replaced":true}}),
                            "native replace did not succeed"
                        );
                    }
                    if let Some(reply) = turns.get(turn) {
                        turn += 1;
                        return Ok(reply.to_string());
                    }
                    // The runner still holds its real marker lock, has edited through
                    // native file tools, and has never been given a final answer.
                    fs::write(
                        root.join("native-edited"),
                        "native replace receipts observed\n",
                    )?;
                    // Do not acknowledge a turn, perform another write, or offer a
                    // final answer. The driver fences this attempt and kills/reaps us.
                    thread::sleep(Duration::from_secs(120));
                    heartbeat()?;
                    bail!("driver did not interrupt native writer within the deadline")
                },
            )
        },
        &mut send,
    )?;
    bail!("native writer returned without being interrupted")
}
