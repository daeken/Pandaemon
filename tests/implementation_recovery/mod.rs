use super::*;
use serde_json::json;

// A credential-free, independently killable stand-in for the in-process
// native file turn. The real worker's marker selection/lock is tested in runner.
#[test]
fn interrupted_native_writer_fixture() {
    let Some(root) = std::env::var_os("PANDA_TEST_INTERRUPTED_WRITER") else {
        return;
    };
    let root = PathBuf::from(root).canonicalize().unwrap();
    let assignment: Value =
        serde_json::from_slice(&fs::read(root.join("assignment.json")).unwrap()).unwrap();
    let card = assignment["card"]["id"].as_i64().unwrap();
    let revision = assignment["card"]["revision"].as_i64().unwrap();
    let base = fs::read_to_string(root.join("base")).unwrap();
    let pending = root.join("runner-pending");
    fs::create_dir(&pending).unwrap();
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(pending.join(card.to_string()))
        .unwrap();
    file.try_lock().unwrap();
    use std::io::Write;
    writeln!(
        file,
        "execution may require reconciliation\nnative-implementation-v1:1:{revision}:{base}"
    )
    .unwrap();
    file.sync_all().unwrap();
    let workspace =
        panda_worker::Workspace::open(&root.join("workspaces"), &root.join("project"), card, &base)
            .unwrap();
    fs::write(
        workspace.path().join("retained.txt"),
        "survived the interrupted turn\n",
    )
    .unwrap();
    fs::write(root.join("edited"), "ready").unwrap();
    thread::sleep(Duration::from_secs(60));
    drop(file);
}

#[test]
fn reviewed_native_edit_survives_supervised_restart_and_stale_delivery_is_denied() {
    let mut h = Harness::new(350);
    let before = h.confirmed(&h.server, "first");
    let repo = h.fixture_repo();
    let base = h.git(&repo, &["rev-parse", "HEAD"]);
    let seed = h.ok(&[
        "feature",
        "--id",
        "recovery",
        "--title",
        "Retain the exact edit",
        "--actor",
        "Test",
    ]);
    let next = |h: &Harness, card: &Value, label: &str, worker: &str| {
        let ticket = h.home().join(format!("ticket-{label}"));
        let assigned = h.ok(&[
            "next",
            "--card",
            &card.to_string(),
            "--ticket",
            ticket.to_str().unwrap(),
            "--worker",
            worker,
        ]);
        (ticket, assigned)
    };
    let deliver = |h: &Harness, ticket: &Path, result: Value| {
        let result_path = h.home().join("result.json");
        fs::write(&result_path, serde_json::to_vec(&result).unwrap()).unwrap();
        h.ok(&[
            "deliver",
            "--ticket",
            ticket.to_str().unwrap(),
            "--file",
            result_path.to_str().unwrap(),
        ])
    };
    let created = |product: &Value| -> Value {
        serde_json::from_str::<Value>(product["payload"].as_str().unwrap()).unwrap()["created_cards"].clone()
    };
    let (ticket, _) = next(&h, &seed["planning"], "plan", "fixture");
    let planned = deliver(
        &h,
        &ticket,
        json!({"summary":"plan","acceptance_checks":["Read the retained file"]}),
    );
    let prepared = created(&planned);
    let covered = json!([{"id":"goal","status":"covered","evidence":"Retain the exact edit"},
        {"id":"plan-1","status":"covered","evidence":"Read the retained file"}]);
    let (ticket, _) = next(&h, &prepared[0], "spec", "fixture");
    deliver(
        &h,
        &ticket,
        json!({"summary":"spec","scope_checks":covered}),
    );
    let (ticket, _) = next(&h, &prepared[1], "approval", "fixture");
    let approved = deliver(
        &h,
        &ticket,
        json!({"summary":"approval","verdict":"approved","scope_checks":covered}),
    );
    let execution = created(&approved);
    let card = execution[0].to_string();
    let feature = seed["feature"].to_string();
    let (stale_ticket, assignment) = next(&h, &execution[0], "stale", "terra-local");
    fs::write(h.home().join("base"), &base).unwrap();
    fs::write(
        h.home().join("assignment.json"),
        serde_json::to_vec(&assignment).unwrap(),
    )
    .unwrap();
    let mut writer = Runner(
        h.command(&std::env::current_exe().unwrap())
            .env("PANDA_TEST_INTERRUPTED_WRITER", h.home())
            .args([
                "--exact",
                "implementation_recovery::interrupted_native_writer_fixture",
            ])
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait_for_file(&h.home().join("edited"));
    let dir = h.home().join("workspaces").join(format!("card-{card}"));
    let path = dir.join("worktree");
    let pending = h.home().join("runner-pending").join(&card);
    let marker_bytes = fs::read(&pending).unwrap();
    let retained = "survived the interrupted turn\n";
    assert_eq!(
        fs::read_to_string(path.join("retained.txt")).unwrap(),
        retained
    );
    h.stop();
    h.start(350);
    h.wait(|j| j["phase"] == "running" && j["generation"].as_u64() > before["generation"].as_u64());
    let interrupted = h.ok(&["history", &card]);
    assert_eq!(interrupted["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(interrupted["attempts"][0]["ended"], true);
    assert_eq!(interrupted["events"][1]["kind"], "interrupted");
    assert_eq!(interrupted["card"]["column"], "Backlog");
    // Eligibility alone is not authority to reclaim a different revision or attempt.
    let original_revision = assignment["card"]["revision"].as_i64().unwrap();
    for (revision, generation) in [(original_revision + 1, 1), (original_revision, 2)] {
        let rejected = pandaemon::local::board(
            h.home(),
            pandaemon::protocol::Request::Agent(json!({
                "op":"claim-implementation-recovery-v1", "worker":"fixture", "card":execution[0],
                "expected_revision":revision, "previous_generation":generation,
            })),
        )
        .unwrap();
        assert!(rejected.is_null());
    }
    assert_eq!(h.ok(&["history", &card]), interrupted);
    let args = |commit: &str, consent: bool| {
        let mut args = [
            "resume-implementation",
            "--card",
            &card,
            "--feature-card",
            &feature,
            "--repo",
            repo.to_str().unwrap(),
            "--base",
            &base,
            "--commit",
            commit,
            "--summary",
            "Manually reviewed the retained edit; tests not run.",
        ]
        .map(str::to_owned)
        .to_vec();
        if consent {
            args.push("--confirm-reviewed".into());
        }
        args
    };
    let command = |h: &Harness, commit: &str, consent| {
        h.cli(Path::new(PANDA))
            .env_remove("GIT_CONFIG_NOSYSTEM")
            .env_remove("GIT_CONFIG_GLOBAL")
            .args(args(commit, consent))
            .output()
            .unwrap()
    };
    let bogus = "a".repeat(base.len());
    let denied = command(&h, &bogus, true);
    assert!(!denied.status.success());
    assert!(
        String::from_utf8_lossy(&denied.stderr).contains("writer has not exited"),
        "{denied:?}"
    );
    writer.0.kill().unwrap();
    assert!(!writer.0.wait().unwrap().success());
    assert_eq!(
        fs::read_to_string(path.join("retained.txt")).unwrap(),
        retained
    );
    assert!(!command(&h, &bogus, true).status.success());
    assert_eq!(h.ok(&["history", &card]), interrupted);
    assert_eq!(fs::read(&pending).unwrap(), marker_bytes);
    assert_eq!(
        fs::read_to_string(path.join("retained.txt")).unwrap(),
        retained
    );

    // Human review boundary: stage just the reviewed edit and pin the resulting
    // commit with a compare-and-swap of the registered protective ref.
    h.git(&path, &["add", "--", "retained.txt"]);
    h.git(
        &path,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "Reviewed edit",
        ],
    );
    let commit = h.git(&path, &["rev-parse", "HEAD"]);
    let registration: Value =
        serde_json::from_slice(&fs::read(dir.join("registration.json")).unwrap()).unwrap();
    let git_ref = registration["git_ref"].as_str().unwrap();
    h.git(&path, &["update-ref", git_ref, &commit, &base]);
    assert!(!command(&h, &commit, false).status.success());
    fs::write(path.join("unreviewed"), "not in commit").unwrap();
    let dirty = command(&h, &commit, true);
    assert!(!dirty.status.success());
    assert!(
        String::from_utf8_lossy(&dirty.stderr).contains("not clean"),
        "{dirty:?}"
    );
    fs::remove_file(path.join("unreviewed")).unwrap();
    fs::write(&pending, "execution may require reconciliation\n").unwrap();
    let legacy = command(&h, &commit, true);
    assert!(!legacy.status.success());
    assert!(
        String::from_utf8_lossy(&legacy.stderr).contains("legacy or ambiguous"),
        "{legacy:?}"
    );
    assert_eq!(
        fs::read(&pending).unwrap(),
        b"execution may require reconciliation\n"
    );
    fs::write(&pending, &marker_bytes).unwrap();
    assert_eq!(h.ok(&["history", &card]), interrupted);

    let recovered = command(&h, &commit, true);
    assert!(recovered.status.success(), "{recovered:?}");
    let done = h.ok(&["history", &card]);
    assert_eq!(done["card"]["column"], "Done");
    assert_eq!(done["attempts"][1]["generation"], 2);
    assert_eq!(done["attempts"][0]["inputs"], done["attempts"][1]["inputs"]);
    assert_eq!(done["products"][0]["inputs"], done["attempts"][0]["inputs"]);
    assert_eq!(
        done["products"][0]["creator"],
        "panda-resume-implementation"
    );
    let delivered: Value =
        serde_json::from_str(done["products"][0]["payload"].as_str().unwrap()).unwrap();
    assert_eq!(delivered["commit"], commit);
    assert_eq!(delivered["recovery"]["base"], base);
    assert_eq!(
        h.git(&path, &["show", "HEAD:retained.txt"]),
        retained.trim_end()
    );
    assert!(!repo.join("retained.txt").exists());
    assert!(!pending.exists());
    assert_eq!(
        fs::read(
            h.home()
                .join("runner-pending-archive")
                .join(format!("{card}-2-{commit}"))
        )
        .unwrap(),
        marker_bytes
    );
    let late = h.home().join("stale-result.json");
    fs::write(
        &late,
        json!({"summary":"stale overwrite", "commit":bogus}).to_string(),
    )
    .unwrap();
    let stale = h.cmd(&[
        "deliver",
        "--ticket",
        stale_ticket.to_str().unwrap(),
        "--file",
        late.to_str().unwrap(),
    ]);
    assert!(!stale.status.success());
    assert!(
        String::from_utf8_lossy(&stale.stderr).contains("unknown or fenced session"),
        "{stale:?}"
    );
    assert!(!command(&h, &commit, true).status.success());
    assert_eq!(h.ok(&["history", &card]), done);
}
