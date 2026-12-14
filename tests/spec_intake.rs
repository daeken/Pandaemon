#![cfg(target_os = "macos")]

use clap::Parser;
use panda_board::spec_cards::SpecOperationKind;
use panda_board::spec_proposal::{
    Bindings, Coverage, EvidenceLink, Observations, RequirementId, SpecSnapshot, propose_initial,
    propose_update,
};
use pandaemon::spec_intake::SpecIntakeArgs;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, process::Command};

const SPEC: &[u8] = b"# Storage {#storage}\r\n\r\n- [x] Preserve entries\r\n  1. Reload retained entries\r\n- Preserve entries\r\n";

#[derive(Parser)]
struct LocalCli {
    #[command(subcommand)]
    command: LocalAction,
}

#[derive(clap::Subcommand)]
enum LocalAction {
    SpecIntake(SpecIntakeArgs),
}

fn invoke(args: &[&str], output: &mut Vec<u8>) -> anyhow::Result<()> {
    let LocalAction::SpecIntake(intake) = LocalCli::try_parse_from(
        ["panda", "spec-intake"]
            .into_iter()
            .chain(args.iter().copied()),
    )?
    .command;
    intake.write_to(output)
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("/usr/bin/git")
        .current_dir(repo)
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=synthetic@example.invalid",
            "-c",
            "core.autocrlf=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}

// Same typed body used by spec preparation, not a pre-approved proposal or agent request.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrepareInput {
    project_id: i64,
    kind: SpecOperationKind,
    spec: SpecSnapshot,
    observations: Observations,
}

#[test]
fn packed_local_intake_yields_preparation_inputs_only_after_exact_review() {
    let workspace = tempfile::tempdir_in("/tmp").unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let repo = root.join("repo");
    fs::create_dir(&repo).unwrap();
    git(
        &repo,
        &["init", "-q", "--template=", "--object-format=sha1"],
    );
    fs::write(repo.join("SPEC.md"), SPEC).unwrap();
    fs::write(repo.join("sample.txt"), "first\r\nsecond\r\n").unwrap();
    fs::write(repo.join("unapproved.txt"), "do not scan this fixture\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "pinned fixture"]);
    let commit = git(&repo, &["rev-parse", "HEAD"]);
    // Advance HEAD with identical spec bytes to prove a digest alone is not sufficient.
    fs::write(repo.join("sample.txt"), "later tracked, one line\n").unwrap();
    git(&repo, &["commit", "-qam", "later fixture"]);
    let later = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["gc", "--prune=now"]);
    assert!(
        repo.join(".git/objects/pack")
            .read_dir()
            .unwrap()
            .any(|entry| entry
                .unwrap()
                .path()
                .extension()
                .is_some_and(|ext| ext == "pack"))
    );
    assert!(
        !repo
            .join(".git/objects")
            .join(&commit[..2])
            .join(&commit[2..])
            .exists()
    );
    fs::write(repo.join("SPEC.md"), "checkout differs too\n").unwrap();

    let common = [
        "--repo",
        repo.to_str().unwrap(),
        "--repository",
        "offline-fixture",
        "--commit",
        &commit,
        "--spec-path",
        "SPEC.md",
        "--source",
        "scope",
        "--allow-citation",
        "sample.txt",
    ];
    let mut output = Vec::new();
    invoke(&[&["outline"][..], &common].concat(), &mut output).unwrap();
    let outline: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(outline.as_object().unwrap().len(), 2);
    assert!(outline.get("citation_suggestions").is_none());
    assert_eq!(outline["outline"][0]["identity"]["anchor"], "storage");
    assert_eq!(
        outline["outline"][1]["title"],
        outline["outline"][2]["title"]
    );
    assert_eq!(
        outline["outline"][1]["blocks"][0]["text"],
        "  1. Reload retained entries\r\n"
    );
    let mut review = outline["review_template"].clone();
    assert_eq!(
        review["pins"]["spec"]["digest"],
        hex::encode(Sha256::digest(SPEC))
    );
    assert_eq!(
        review["mappings"],
        json!([{"candidate": 1, "requirement": null}, {"candidate": 2, "requirement": null}])
    );
    let path = root.join("review.json");
    let prepare = |review: &Value, pin: &str| {
        fs::write(&path, serde_json::to_vec(review).unwrap()).unwrap();
        let mut common = common;
        common[5] = pin;
        let mut output = Vec::new();
        let result = invoke(
            &[
                &[
                    "prepare",
                    "--project-id",
                    "7",
                    "--kind",
                    "initial-board",
                    "--review",
                    path.to_str().unwrap(),
                ][..],
                &common,
            ]
            .concat(),
            &mut output,
        );
        match result {
            Ok(()) => Ok(serde_json::from_slice::<PrepareInput>(&output).unwrap()),
            Err(e) => {
                assert!(output.is_empty());
                Err(format!("{e:#}"))
            }
        }
    };
    let reject = |review: &Value, pin: &str, reason: &str| {
        let Some(error) = prepare(review, pin).err() else {
            panic!("unexpected success: {reason}")
        };
        assert!(error.contains(reason), "{error:?} missing {reason:?}");
    };
    reject(&review, &commit, "explicit reviewed: true");
    review["reviewed"] = true.into();
    reject(&review, &commit, "needs a reviewed requirement ID");
    review["mappings"][0]["requirement"] = "restore-primary".into();
    review["mappings"][1]["requirement"] = "restore-secondary".into();
    reject(&review, &later, "repository identity or commit");
    let mut stale = review.clone();
    stale["pins"]["spec"]["digest"] = "different".into();
    reject(&stale, &commit, "exact byte digest");
    let mut stale = review.clone();
    stale["pins"]["citation_paths"] = json!(["sample.txt", "unapproved.txt"]);
    reject(&stale, &commit, "allowlist does not match");
    let mut anchored_override = review.clone();
    anchored_override["mappings"]
        .as_array_mut()
        .unwrap()
        .push(json!({"candidate": 0, "requirement": "override"}));
    reject(
        &anchored_override,
        &commit,
        "cannot override explicit anchor",
    );

    review["observations"] = json!([{"requirement":"restore-primary", "coverage":"Partial", "citations":[{
        "path":"unapproved.txt", "start_line":1, "end_line":1, "observation":"Operator reports only partial behavior."
    }]}]);
    reject(&review, &commit, "outside the explicit allowlist");
    let citation = &mut review["observations"][0]["citations"][0];
    citation["path"] = "sample.txt".into();
    citation["end_line"] = 3.into();
    reject(&review, &commit, "out-of-bounds line range");
    review["observations"][0]["citations"][0]["end_line"] = 2.into();

    let input = prepare(&review, &commit).unwrap();
    assert_eq!(input.project_id, 7);
    assert_eq!(input.kind, SpecOperationKind::InitialBoard);
    assert_eq!(input.observations.repo.commit, commit);
    assert_eq!(input.observations.spec, input.spec.reference);
    let proposal = propose_initial(&input.spec, &input.observations, &Bindings::new()).unwrap();
    let primary = proposal
        .rows
        .iter()
        .find(|row| row.id == RequirementId("restore-primary".into()))
        .unwrap();
    assert_eq!(
        primary.desired.as_ref().unwrap().content.acceptance_checks,
        ["Reload retained entries"]
    );
    assert_eq!(primary.assessment.coverage, Coverage::Partial);
    assert_eq!(
        primary.assessment.evidence[0].link,
        EvidenceLink::File {
            path: "sample.txt".into(),
            lines: Some((1, 2))
        }
    );
    assert_eq!(
        primary.assessment.evidence[0].note,
        "Operator reports only partial behavior."
    );
    let secondary = proposal
        .rows
        .iter()
        .find(|row| row.id == RequirementId("restore-secondary".into()))
        .unwrap();
    assert_eq!(secondary.assessment.coverage, Coverage::Unknown);
    assert!(secondary.assessment.evidence.is_empty());
}

#[test]
fn packed_discovery_is_preview_only_at_the_pin_for_both_prepare_kinds() {
    let workspace = tempfile::tempdir_in("/tmp").unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let repo = root.join("repo");
    fs::create_dir(&repo).unwrap();
    git(
        &repo,
        &["init", "-q", "--template=", "--object-format=sha1"],
    );
    fs::write(
        repo.join("SPEC.md"),
        "# Retain widgets {#retain-widgets}\n- [x] Persist widget inventory\n- Calibrate lunar telescope {#calibrate-lunar-telescope}\n",
    )
    .unwrap();
    for dir in ["src", "tests"] {
        fs::create_dir(repo.join(dir)).unwrap();
    }
    let code = "src/widgets.rs";
    let test = "tests/widgets.rs";
    let citation_only = "src/citation_only.rs";
    let unapproved = "src/unapproved.rs";
    let code_text = "// Pinned fixture\npub fn persist_widget_inventory() {}\n";
    fs::write(repo.join(code), code_text).unwrap();
    fs::write(
        repo.join(test),
        "#[test]\nfn persist_widget_inventory() {}\n",
    )
    .unwrap();
    fs::write(repo.join(citation_only), code_text).unwrap();
    fs::write(repo.join(unapproved), code_text).unwrap();
    fs::write(repo.join("src/no_match.rs"), "fn unrelated() {}\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "pinned suggestions"]);
    let commit = git(&repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join(code), "// Later revision\n").unwrap();
    fs::write(repo.join(test), "// Later revision\n").unwrap();
    git(&repo, &["commit", "-qam", "replace pinned matches"]);
    git(&repo, &["gc", "--prune=now"]);
    assert!(
        !repo
            .join(".git/objects")
            .join(&commit[..2])
            .join(&commit[2..])
            .exists()
    );
    fs::write(repo.join(code), "// Dirty checkout\n").unwrap();
    fs::write(repo.join(test), "// Dirty checkout\n").unwrap();

    let pins = [
        "--repo",
        repo.to_str().unwrap(),
        "--repository",
        "fixture",
        "--commit",
        &commit,
        "--spec-path",
        "SPEC.md",
        "--source",
        "scope",
        "--allow-citation",
        citation_only,
    ];
    let outline = |extra: &[&str]| -> Value {
        let mut output = Vec::new();
        invoke(&[&["outline"][..], &pins, extra].concat(), &mut output).unwrap();
        serde_json::from_slice(&output).unwrap()
    };
    let baseline = outline(&[]);
    let scan = ["--scan-path", code, "--scan-path", test];
    assert_eq!(
        outline(&["--scan-path", "src/no_match.rs"])["citation_suggestions"],
        json!({})
    );
    let mut failed_scan = Vec::new();
    assert!(
        invoke(
            &[
                &["outline"][..],
                &pins,
                &["--scan-path", code, "--scan-path", "src/missing.rs"]
            ]
            .concat(),
            &mut failed_scan,
        )
        .is_err()
    );
    assert!(failed_scan.is_empty());
    let mut preview = outline(&scan);
    assert_eq!(
        preview,
        outline(&["--scan-path", test, "--scan-path", code])
    );
    let suggestions = preview
        .as_object_mut()
        .unwrap()
        .remove("citation_suggestions")
        .unwrap();
    assert_eq!(preview, baseline);
    assert_eq!(
        preview["review_template"]["mappings"],
        json!([{"candidate": 1, "requirement": null}])
    );
    assert_eq!(preview["review_template"]["observations"], json!([]));

    let matches = suggestions["1"].as_array().unwrap();
    for path in [code, test] {
        let hit = matches.iter().find(|item| item["path"] == path).unwrap();
        assert!(
            hit["start_line"]
                .as_u64()
                .is_some_and(|line| (1..=2).contains(&line))
        );
        assert_eq!(hit["end_line"], 2);
        assert_eq!(hit["commit"], commit);
        assert!(!hit["reason"].as_str().unwrap().is_empty());
    }
    assert!(suggestions.get("2").is_none());
    let suggestions_json = suggestions.to_string();
    assert!(!suggestions_json.contains(citation_only));
    assert!(!suggestions_json.contains(unapproved));

    let mut review = preview["review_template"].clone();
    review["reviewed"] = true.into();
    review["mappings"][0]["requirement"] = "widget-inventory".into();
    let path = root.join("review.json");
    let prepare = |kind: &str, review: &Value, extra: &[&str]| -> anyhow::Result<Vec<u8>> {
        fs::write(&path, serde_json::to_vec(review)?)?;
        let mut output = Vec::new();
        let result = invoke(
            &[
                &[
                    "prepare",
                    "--project-id",
                    "7",
                    "--kind",
                    kind,
                    "--review",
                    path.to_str().unwrap(),
                ][..],
                &pins,
                extra,
            ]
            .concat(),
            &mut output,
        );
        if result.is_err() {
            assert!(output.is_empty());
        }
        result.map(|()| output)
    };
    for (kind, expected) in [
        ("initial-board", SpecOperationKind::InitialBoard),
        ("update-from-spec", SpecOperationKind::UpdateFromSpec),
    ] {
        let bytes = prepare(kind, &review, &[]).unwrap();
        let input: PrepareInput = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(input.kind, expected);
        assert!(input.observations.requirements.is_empty());
        let bindings = Bindings::new();
        let proposal = match expected {
            SpecOperationKind::InitialBoard => {
                propose_initial(&input.spec, &input.observations, &bindings)
            }
            SpecOperationKind::UpdateFromSpec => {
                propose_update(&input.spec, &input.spec, &input.observations, &bindings)
            }
        }
        .unwrap();
        for id in ["widget-inventory", "calibrate-lunar-telescope"] {
            let row = proposal.rows.iter().find(|row| row.id.0 == id).unwrap();
            assert_eq!(row.assessment.coverage, Coverage::Unknown);
            assert!(row.assessment.evidence.is_empty());
        }
        assert!(
            prepare(kind, &review, &scan)
                .unwrap_err()
                .to_string()
                .contains("--scan-path")
        );
        let mut injected = review.clone();
        injected["citation_suggestions"] = suggestions.clone();
        assert!(
            format!("{:#}", prepare(kind, &injected, &[]).unwrap_err()).contains("unknown field")
        );
        let mut unauthorized = review.clone();
        unauthorized["observations"] = json!([{"requirement":"widget-inventory", "coverage":"Partial", "citations":[{
            "path":code, "start_line":2, "end_line":2, "observation":"A human tried to cite a scan-only path."
        }]}]);
        assert!(
            prepare(kind, &unauthorized, &[])
                .unwrap_err()
                .to_string()
                .contains("outside the explicit allowlist")
        );
    }
}
