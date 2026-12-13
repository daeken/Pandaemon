use super::*;
use serde_json::json;

fn card<'a>(board: &'a Value, key: &str) -> &'a Value {
    board["cards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|card| card["key"] == key)
        .unwrap_or_else(|| panic!("missing {key} on {board}"))
}

fn history(h: &Harness, id: &Value) -> Value {
    h.ok(&["history", &id.to_string()])
}

fn product(h: &Harness, id: &Value, name: &str) -> Value {
    history(h, id)["products"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == name && p["card_id"] == *id)
        .unwrap_or_else(|| panic!("missing {name} from card {id}"))
        .clone()
}

fn result(p: &Value) -> Value {
    serde_json::from_str(p["payload"].as_str().unwrap()).unwrap()
}

fn assert_cites(citation: &Value, product: &Value) {
    assert_eq!(citation["card_id"], product["card_id"]);
    assert_eq!(citation["product_id"], product["id"]);
    assert_eq!(citation["revision"], product["revision"]);
    assert_eq!(citation["inputs"], product["inputs"]);
    assert_eq!(citation["result"], result(product));
}

fn release_events(h: &Harness, id: &Value) -> Vec<Value> {
    history(h, id)["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "release_result")
        .map(|e| e["payload"].clone())
        .collect()
}

fn seed_build_recipe(h: &Harness, repo: &Path) {
    // A dependency-free Cargo binary built by `panda ship` from the verified
    // checkout. It execs a transparent proxy of the real test server. The proxy
    // reports the staged launcher's digest, not that of the delegated server.
    let proxy = h.proxy("pass-through");
    let source = format!(
        r#"
use std::os::unix::process::CommandExt;
fn main() {{
    let here = std::env::current_exe().unwrap();
    panic!("{{}}", std::process::Command::new({python:?})
        .arg("-c").arg(include_str!("proxy.py")).arg(here)
        .args(std::env::args_os().skip(1)).exec());
}}
"#,
        python = fs::read_to_string(&proxy)
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .strip_prefix("#!")
            .unwrap()
    );
    fs::write(repo.join("launcher.rs"), source).unwrap();
    fs::write(
        repo.join("proxy.py"),
        format!(
            "import sys\nsys.argv[0] = sys.argv.pop(1)\n{}",
            fs::read_to_string(proxy).unwrap()
        ),
    )
    .unwrap();
    fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = 'fixture-release'\nversion = '0.1.0'\nedition = '2024'\n\n[[bin]]\nname = 'panda-server'\npath = 'launcher.rs'\n",
    )
    .unwrap();
    fs::write(
        repo.join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = 'fixture-release'\nversion = '0.1.0'\n",
    )
    .unwrap();
    h.git(repo, &["add", "."]);
    h.git(
        repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "Add the offline release build recipe",
        ],
    );
}

#[test]
fn guarded_feature_ships_and_imports_exact_release_inputs() {
    let h = Harness::new(2500);
    h.confirmed(&h.server, "initial");
    let repo = h.fixture_repo();
    seed_build_recipe(&h, &repo);
    fs::write(h.home().join("release-rehearsal"), "").unwrap();
    let worker = h.fixture_worker();
    let feature = h.ok(&[
        "feature",
        "--id",
        "guarded-ship",
        "--title",
        "Commit an executable note check",
        "--actor",
        "Test",
        "--release",
    ]);
    let run = h.cmd(&[
        "run",
        "--repo",
        repo.to_str().unwrap(),
        "--codex",
        worker.to_str().unwrap(),
        "--once",
    ]);
    assert!(
        run.status.success(),
        "runner: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let before = h.ok(&["board"]);
    let release = card(&before, "release");
    let id = &release["id"];
    assert_eq!(release["parent_id"], feature["feature"]);
    assert_eq!(release["column"], "Backlog");
    assert_eq!(release["reasons"], json!([]));
    let plan = product(&h, &feature["planning"], "work-graph");
    assert!(result(&plan)["commit"].is_null());
    let integrated = product(&h, &card(&before, "integrate")["id"], "integrated-revision");
    let verified = product(&h, &card(&before, "verify")["id"], "verification-result");
    let approval = product(
        &h,
        &card(&before, "approval")["id"],
        "approved-specification",
    );
    let sha = result(&integrated)["commit"].as_str().unwrap().to_owned();
    let pin = |p: &Value| json!({"product_id":p["id"],"revision":p["revision"]});
    for p in [&integrated, &verified] {
        for required in [&plan, &approval] {
            assert!(p["inputs"].as_array().unwrap().contains(&pin(required)));
        }
    }
    let ship = || {
        h.cli(Path::new(PANDA))
            .env("CARGO_NET_OFFLINE", "true")
            .args([
                "ship",
                "--repo",
                repo.to_str().unwrap(),
                "--card",
                &id.to_string(),
            ])
            .output()
            .unwrap()
    };

    // Corrupt one edge at a time in this disposable database. A same-SHA
    // verification with the wrong revision or approval must not even stage.
    let db = rusqlite::Connection::open(h.home().join("data/board.sqlite")).unwrap();
    let reject_ship = |reason: &str| {
        let rejected = ship();
        assert!(!rejected.status.success());
        let error = String::from_utf8_lossy(&rejected.stderr);
        assert!(error.contains(reason), "{error}");
    };
    for (edge, reason) in [
        (&integrated, "verification references a different build"),
        (&approval, "references different graph inputs"),
    ] {
        let params = rusqlite::params![verified["id"].as_i64(), edge["id"].as_i64()];
        assert_eq!(db.execute("UPDATE product_inputs SET input_revision=input_revision+1 WHERE product_id=?1 AND input_id=?2", params).unwrap(), 1);
        reject_ship(reason);
        assert_eq!(db.execute("UPDATE product_inputs SET input_revision=input_revision-1 WHERE product_id=?1 AND input_id=?2", params).unwrap(), 1);
    }
    let check_id = verified["id"].as_i64().unwrap();
    let approval_id = approval["id"].as_i64().unwrap();
    let update_payload = |id, payload: &str| {
        assert_eq!(
            db.execute(
                "UPDATE products SET payload=?1 WHERE id=?2",
                rusqlite::params![payload, id]
            )
            .unwrap(),
            1
        );
    };
    db.execute("UPDATE products SET kind='review' WHERE id=?1", [check_id])
        .unwrap();
    reject_ship("invalid kind for verification-result");
    db.execute(
        "UPDATE products SET kind='verification' WHERE id=?1",
        [check_id],
    )
    .unwrap();
    for bad in [
        json!({"commit": sha, "verdict": "failed"}),
        json!({"commit": "a".repeat(40), "verdict": "passed"}),
    ] {
        update_payload(check_id, &bad.to_string());
        reject_ship("this commit did not pass verification");
    }
    update_payload(check_id, verified["payload"].as_str().unwrap());
    let mut foreign = result(&approval);
    foreign["created_cards"][3] = feature["planning"].clone();
    update_payload(approval_id, &foreign.to_string());
    reject_ship("execution graph was not created by this approval");
    update_payload(approval_id, approval["payload"].as_str().unwrap());
    assert!(!h.home().join("builds").exists());
    assert_eq!(h.ok(&["board"]), before);

    // A confirmed low-level deployment with the right SHA but no evidence
    // binding is still not a guarded ship, and must not close the card.
    let manual = h.proxy("pass-through");
    h.ok(&[
        "deploy",
        manual.to_str().unwrap(),
        "--id",
        "manual-same-source",
        "--source",
        &sha,
        "--card",
        &id.to_string(),
    ]);
    let unbound = h.wait(|s| {
        s["imported"]
            .as_array()
            .unwrap()
            .contains(&json!("manual-same-source"))
    });
    let receipt = &unbound["deployments"]["manual-same-source"];
    assert_eq!(receipt["outcome"], "confirmed");
    let log = fs::read_to_string(h.home().join(receipt["log"].as_str().unwrap())).unwrap();
    assert!(
        log.contains("receipt is not bound to this guarded release evidence"),
        "{log}"
    );
    assert_eq!(h.ok(&["board"]), before);

    let out = ship();
    assert!(
        out.status.success(),
        "ship: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let queued: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(queued["release"]["source"], sha);
    let deployment = &queued["id"];
    let shipped = h.wait(|s| s["imported"].as_array().unwrap().contains(deployment));
    let confirmed = &shipped["deployments"][deployment.as_str().unwrap()];
    assert_eq!(confirmed["outcome"], "confirmed");
    assert_eq!(shipped["confirmed"], queued["release"]);
    assert_eq!(card(&h.ok(&["board"]), "release")["column"], "Done");
    let delivered = product(&h, id, "release-result");
    let mut expected = [&integrated, &verified, &plan];
    expected.sort_by_key(|p| p["id"].as_i64().unwrap());
    assert_eq!(delivered["inputs"], json!(expected.map(pin)));
    assert_eq!(result(&delivered)["receipt"], *confirmed);
    assert_eq!(
        release_events(&h, id),
        [json!({"deployment":deployment,"evidence":confirmed})]
    );
    // A retry after the release card closes still returns the same receipt.
    let again = ship();
    assert!(again.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&again.stdout).unwrap(),
        *confirmed
    );
    println!(
        "guarded release card #{id} confirmed {sha} with plan {}, approval {}, verification {}",
        plan["id"], approval["id"], verified["id"]
    );
}

#[test]
fn handover_bad_trial_then_verified_ship_on_same_board() {
    let h = Harness::new(2500);
    let initial = h.confirmed(&h.server, "initial");
    let repo = h.fixture_repo();
    seed_build_recipe(&h, &repo);
    let base = h.git(&repo, &["rev-parse", "HEAD"]);
    fs::write(h.home().join("release-rehearsal"), "").unwrap();
    let worker = h.fixture_worker();
    h.ok(&["bootstrap"]);
    let run = h.cmd(&[
        "run",
        "--repo",
        repo.to_str().unwrap(),
        "--codex",
        worker.to_str().unwrap(),
        "--once",
    ]);
    assert!(
        run.status.success(),
        "runner: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let before = h.ok(&["board"]);
    let release = card(&before, "release");
    let id = &release["id"];
    let implementation = card(&before, "implement");
    assert_eq!(implementation["column"], "Done");
    assert_eq!(release["kind"], "release");
    assert_eq!(release["column"], "Backlog");
    let integration = product(&h, &card(&before, "integrate")["id"], "integrated-revision");
    let verification = product(&h, &card(&before, "verify")["id"], "verification-result");
    let source = result(&integration);
    let sha = source["commit"].as_str().unwrap();
    assert_ne!(sha, base);
    assert_eq!(result(&verification)["commit"], sha);
    assert_eq!(result(&verification)["verdict"], "passed");
    assert!(verification["inputs"].as_array().unwrap().contains(&json!({
        "product_id": integration["id"], "revision": integration["revision"]
    })));

    // The bad artifact is intentional fault injection, not the verified
    // artifact. It behaves in isolated rehearsal and stops advancing the
    // scheduler only after live admission. No restart or rollback command.
    let bad = h.proxy("stale");
    let bad_id = "rehearsal-bad";
    let queued = h.ok(&[
        "deploy",
        bad.to_str().unwrap(),
        "--id",
        bad_id,
        "--source",
        "fixture-stale-scheduler",
        "--card",
        &id.to_string(),
    ]);
    assert_eq!(queued["outcome"], "queued");
    let recovered = h.wait(|s| {
        s["phase"] == "running" && s["imported"].as_array().unwrap().contains(&json!(bad_id))
    });
    let failure = &recovered["deployments"][bad_id];
    assert_eq!(failure["outcome"], "failed");
    assert_eq!(failure["card"], id.to_string());
    let reason = failure["reason"].as_str().unwrap();
    assert!(
        // On a slow runner, the shared deadline may expire between stale
        // replies before the third probe. Both are scheduler rejections.
        reason.contains("scheduler failed to advance for three probes")
            || reason.contains("scheduler probe deadline exceeded"),
        "{failure}"
    );
    assert_eq!(recovered["confirmed"], initial["confirmed"]);
    assert_ne!(recovered["pid"], initial["pid"]);
    assert_eq!(
        recovered["generation"].as_u64().unwrap(),
        initial["generation"].as_u64().unwrap() + 2
    );
    assert!(
        recovered["rejected"]
            .as_array()
            .unwrap()
            .contains(&failure["release"]["sha256"])
    );
    let log = h.home().join(failure["log"].as_str().unwrap());
    assert!(
        log.canonicalize()
            .unwrap()
            .starts_with(h.home().canonicalize().unwrap().join("logs"))
    );
    let diagnostics = fs::read_to_string(&log).unwrap();
    assert!(diagnostics.contains(reason));
    assert_eq!(h.ok(&["board"]), before);
    let failed_event = json!({"deployment": bad_id, "evidence": failure});
    assert_eq!(release_events(&h, id), [failed_event.clone()]);

    let out = h
        .cli(Path::new(PANDA))
        .env("CARGO_NET_OFFLINE", "true")
        .args([
            "ship",
            "--repo",
            repo.to_str().unwrap(),
            "--card",
            &id.to_string(),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "ship: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let good: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(good["card"], id.to_string());
    assert_eq!(good["release"]["source"], sha);
    let good_id = good["id"].as_str().unwrap();
    assert_ne!(good_id, bad_id);
    let shipped = h.wait(|s| {
        s["phase"] == "running" && s["imported"].as_array().unwrap().contains(&json!(good_id))
    });
    let success = &shipped["deployments"][good_id];
    assert_eq!(success["outcome"], "confirmed");
    assert_eq!(shipped["confirmed"], good["release"]);
    assert_eq!(shipped["fallback"], initial["confirmed"]);
    assert_eq!(shipped["deployments"][bad_id], *failure);
    assert_ne!(failure["release"]["sha256"], good["release"]["sha256"]);
    assert_eq!(fs::read_to_string(&log).unwrap(), diagnostics);
    let after = h.ok(&["board"]);
    assert_eq!(card(&after, "release")["id"], *id);
    assert_eq!(card(&after, "release")["column"], "Done");
    assert_eq!(
        release_events(&h, id),
        [
            failed_event,
            json!({"deployment": good_id, "evidence": success})
        ]
    );
    let delivered = product(&h, id, "release-result");
    assert_eq!(result(&delivered)["receipt"], *success);
    // The same full-board response read by the Mac adapter now counts all
    // nine delivered direct children of the original bootstrap feature.
    let feature = |board: &Value| {
        board["cards"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == release["parent_id"])
            .unwrap()
            .clone()
    };
    assert_eq!(feature(&before)["completed_children"], 8);
    assert_eq!(feature(&after)["completed_children"], 9);
    assert_eq!(feature(&after)["total_children"], 9);

    let question = format!("Why did descendant #{} count?", implementation["id"]);
    let reply = h.ok(&[
        "ask",
        &implementation["id"].to_string(),
        "--message",
        &question,
    ]);
    let payload = &reply["answer"]["payload"];
    let trace = &payload["trace"];
    let definitions = trace["reviewed_definitions"].as_array().unwrap();
    let checks = trace["verifications"].as_array().unwrap();
    assert_eq!(definitions.len(), 1);
    assert_eq!(checks.len(), 1);
    assert_cites(
        &trace["implementation"],
        &product(&h, &implementation["id"], "implementation"),
    );
    assert_cites(
        &definitions[0]["definition"],
        &product(&h, &card(&after, "revision")["id"], "revised-work"),
    );
    assert_cites(
        &definitions[0]["review"],
        &product(
            &h,
            &card(&after, "approval")["id"],
            "approved-specification",
        ),
    );
    assert_cites(&checks[0]["integration"], &integration);
    assert_cites(&checks[0]["verification"], &verification);
    let answer = payload["answer"].as_str().unwrap();
    assert!(answer.contains("Count direct non-Ideas children") && answer.contains(sha));
    assert!(answer.contains("cannot establish why a particular descendant counted"));
    assert_eq!(h.git(&repo, &["rev-parse", "HEAD"]), base);
    assert_eq!(h.git(&repo, &["status", "--porcelain"]), "");
    println!(
        "release card #{id}: {bad_id} failed ({reason}); prior generation recovered; log {} retained; {good_id} confirmed; feature 8/9 → 9/9; review {} and verification {} cited for {sha}",
        failure["log"],
        definitions[0]["review"]["product_id"],
        checks[0]["verification"]["product_id"]
    );
}
