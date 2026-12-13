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
        reason.contains("scheduler failed to advance for three probes"),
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
            .starts_with(h.home().join("logs"))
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
