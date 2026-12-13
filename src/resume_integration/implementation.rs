//! Operator-reviewed implementation recovery. No model turn or Git writes.
use super::*;
use panda_transcript::Event;
use std::{io::Read, os::unix::fs::OpenOptionsExt};

const WORKER: &str = "panda-resume-implementation";
const PREFIX: &str = "native-implementation-v1:1:";
const INTERRUPTED: &str = "Worker interrupted. Inspect retained workspace before resuming.";

pub(crate) fn native_marker(revision: i64, base: &str) -> Vec<u8> {
    [MARKER, format!("{PREFIX}{revision}:{base}\n").as_bytes()].concat()
}

fn lock_marker(t: &Target<'_>) -> Result<(File, Pending, i64)> {
    let path = Pending::path(t.home, t.card)?;
    ensure!(
        fs::symlink_metadata(&path)?.is_file(),
        "invalid pending marker"
    );
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)?;
    file.try_lock()
        .context("native implementation writer has not exited (marker lock unavailable)")?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= 256,
        "invalid pending marker"
    );
    let mut bytes = Vec::new();
    (&mut file).take(257).read_to_end(&mut bytes)?;
    let revision: i64 = std::str::from_utf8(
        bytes
            .strip_prefix(MARKER)
            .context("invalid pending marker")?,
    )?
    .strip_prefix(PREFIX)
    .and_then(|value| value.split_once(':').map(|(revision, _)| revision))
    .context("legacy or ambiguous marker: no native writer provenance")?
    .parse()?;
    ensure!(
        revision > 0 && bytes == native_marker(revision, t.base),
        "marker does not match the exact original base and revision"
    );
    let pending = Pending::with_contents(path, bytes)?;
    ensure!(
        pending.identity == (meta.dev(), meta.ino()),
        "pending marker replaced"
    );
    Ok((file, pending, revision))
}

#[derive(Debug, PartialEq)]
struct OriginalImplementation {
    card: Card,
    job: Value,
    inputs: Vec<Product>,
    criteria: Value,
}

fn original(
    t: &Target<'_>,
    request: &mut BoardRequest<'_>,
    revision: i64,
) -> Result<OriginalImplementation> {
    let brief = feature(t, request)?;
    let h = history(
        request,
        t.card,
        &[
            "attempts",
            "dependencies",
            "events",
            "input_products",
            "products",
        ],
    )?;
    let c = &h["card"];
    ensure!(
        c["implementation_recovery_cas"] == 1,
        "implementation recovery requires a matching updated server"
    );
    ensure!(
        scoped(c, t.feature, "implementation", "implement")
            && c["feature"] == brief
            && c["output"] == "implementation"
            && c["description"].is_string()
            && c["revision"] == revision
            && c["column"] == "Backlog"
            && c["paused"] == false
            && c["waiting"]["reason"] == INTERRUPTED
            && c["reasons"].as_array().is_some_and(Vec::is_empty)
            && h["products"].as_array().is_some_and(Vec::is_empty),
        "expected the unchanged, eligible implementation after supervised interruption"
    );
    let attempts: Vec<Attempt> = serde_json::from_value(h["attempts"].clone())?;
    let [attempt] = attempts.as_slice() else {
        bail!("expected exactly one original implementation attempt")
    };
    ensure!(
        attempt.worker == "terra-local"
            && attempt.generation == 1
            && attempt.card_revision == revision
            && attempt.ended,
        "original attempt is live or does not match the marker"
    );
    let events: Vec<Event> = serde_json::from_value(h["events"].clone())?;
    let attempt_id = format!("{}:1", t.card);
    let mut execution = events
        .iter()
        .filter(|e| e.input.conversation_id == "execution");
    let assignment = execution
        .next()
        .map(|e| &e.input)
        .context("missing original assignment")?;
    let interrupted = execution
        .next()
        .map(|e| &e.input)
        .context("missing supervised interruption")?;
    ensure!(
        execution.next().is_none()
            && [assignment, interrupted]
                .iter()
                .all(|e| e.actor == attempt.worker
                    && e.attempt_id.as_deref() == Some(attempt_id.as_str())
                    && e.operation.is_none())
            && assignment.kind == "assignment"
            && assignment.event_id == format!("run:{attempt_id}:assignment")
            && interrupted.kind == "interrupted"
            && interrupted.event_id == format!("run:{attempt_id}:interrupted")
            && interrupted.payload == json!({"reason":INTERRUPTED,"unresolved":[]}),
        "missing exact supervised interruption without unresolved operations"
    );
    let expected = input_keys(&attempt.inputs);
    let mut inputs: Vec<Product> = serde_json::from_value(h["input_products"].clone())?;
    inputs.retain(|p| expected.contains(&(p.id, p.revision)));
    inputs.sort_by_key(|p| p.id);
    let deps: Vec<Dependency> = serde_json::from_value(h["dependencies"].clone())?;
    ensure!(
        pins(&inputs) == expected && inputs.len() == 3 && deps.len() == 3,
        "cannot establish the exact three original implementation inputs"
    );
    let mut found = [false; 3];
    let mut plan = None;
    let mut spec = None;
    let mut approval = None;
    for p in &inputs {
        let (slot, kind, key) = match p.name.as_str() {
            "specification" => (0, "specification", "definition"),
            "revised-work" => (0, "revision", "revision"),
            "approved-specification" => (1, "review", "approval"),
            "work-graph" => (2, "planning", "feature-plan"),
            _ => bail!("unexpected original implementation input"),
        };
        ensure!(
            !found[slot]
                && p.kind == kind
                && deps.contains(&Dependency::Delivery {
                    card_id: p.card_id,
                    name: p.name.clone()
                }),
            "ambiguous or mismatched original implementation dependency"
        );
        found[slot] = true;
        let source = history(request, p.card_id, &["products"])?;
        ensure!(
            scoped(&source["card"], t.feature, kind, key)
                && source["card"]["feature"] == brief
                && source["card"]["column"] == "Done",
            "original input producer leaves the completed feature scope"
        );
        let products: Vec<Product> = serde_json::from_value(source["products"].clone())?;
        ensure!(
            products.iter().rev().find(|other| other.name == p.name) == Some(p),
            "a current delivery differs from the original pinned input"
        );
        match slot {
            0 => spec = Some(p),
            1 => approval = Some(p),
            _ => plan = Some(p),
        }
    }
    let (Some(spec), Some(approval), Some(plan)) = (spec, approval, plan) else {
        bail!("missing exact specification, approval or plan")
    };
    ensure!(
        input_keys(&approval.inputs).contains(&(spec.id, spec.revision))
            && [spec, approval]
                .iter()
                .all(|p| input_keys(&p.inputs).contains(&(plan.id, plan.revision))),
        "approval or specification is not bound to the original plan and specification"
    );
    let criteria = criteria(&brief, plan)?;
    let job = json!({"key":c["key"],"kind":c["kind"],"feature":brief,"output":c["output"],"description":c["description"]});
    let mut assigned_inputs: Vec<Product> =
        serde_json::from_value(assignment.payload["inputs"].clone())?;
    assigned_inputs.sort_by_key(|p| p.id);
    let card: Card = serde_json::from_value(c.clone())?;
    let mut assigned: Card = serde_json::from_value(assignment.payload["card"].clone())?;
    // Supervised interruption returns the card to Backlog without a requirements edit.
    assigned.column = Column::Backlog;
    ensure!(
        assigned == card
            && assignment.payload["generation"] == 1
            && assignment.payload["job"] == job
            && assignment.payload["feature_criteria"] == criteria
            && assigned_inputs == inputs,
        "original assignment differs from the retained requirements or exact inputs"
    );
    Ok(OriginalImplementation {
        card,
        job,
        inputs,
        criteria,
    })
}

fn verify_workspace(t: &Target<'_>, path: &Path, retained_ref: &str) -> Result<()> {
    verify_clean_checkout(t, path, retained_ref)?;
    ensure!(
        commit_tree(t.repo, t.commit, t.base)?
            != git_line(
                t.repo,
                &["rev-parse", "--verify", &format!("{}^{{tree}}", t.base)]
            )?,
        "reviewed implementation has an empty delta from the selected base"
    );
    Ok(())
}

fn resume(t: &Target<'_>, summary: &str, request: &mut BoardRequest<'_>) -> Result<Product> {
    let (_writer, pending, revision) = lock_marker(t)?;
    Workspace::with_retained(
        &t.home.join("workspaces"),
        t.repo,
        t.card,
        t.base,
        |path, retained_ref| {
            let original = original(t, request, revision)?;
            verify_workspace(t, path, retained_ref)?;
            pending.check()?;
            // Reclaim the exact board revision already reopened by admission.
            let expected = &original.card;
            let claim = agent(
                request,
                json!({"op":crate::runtime::IMPLEMENTATION_RECOVERY_CLAIM, "worker":WORKER, "card":t.card,
            "expected_revision":expected.revision,"previous_generation":1}),
            )
            .context("recovery claim uncertain; marker retained")?;
            ensure!(
                !claim.is_null(),
                "recovery claim unavailable; marker retained"
            );
            ensure!(
                serde_json::from_value::<Card>(claim["card"].clone())? == *expected
                    && claim["generation"] == 2,
                "unexpected recovery assignment; lease untouched and marker retained"
            );
            let session = claim["session"]
                .as_str()
                .filter(|s| !s.is_empty())
                .context("missing recovery session")?;
            let validated = (|| -> Result<()> {
                let mut inputs: Vec<Product> = serde_json::from_value(claim["inputs"].clone())?;
                inputs.sort_by_key(|p| p.id);
                ensure!(
                    claim["job"] == original.job
                        && claim["feature_criteria"] == original.criteria
                        && inputs == original.inputs,
                    "new lease differs from original requirements or exact inputs"
                );
                verify_workspace(t, path, retained_ref)?;
                pending.check()?;
                ensure!(
                    feature(t, request)? == original.job["feature"],
                    "original feature changed during recovery"
                );
                Ok(())
            })();
            if let Err(error) = validated {
                let returned = agent(
                    request,
                    json!({"op":"release", "session":session, "blocked":true,
                "reason":"implementation recovery not delivered; reconcile retained marker"}),
                );
                return Err(error).context(if returned.is_ok() {
                    "marker retained"
                } else {
                    "release uncertain; marker retained"
                });
            }
            let result = json!({"verdict":"delivered","summary":summary,"commit":t.commit,
            "recovery":{"version":1,"method":"operator-reviewed-retained-commit","base":t.base,"original_generation":1}});
            // Once delivery is sent, even a lost/error reply might have committed.
            let receipt: Product = serde_json::from_value(
                agent(
                    request,
                    json!({"op":"deliver", "session":session, "result":result}),
                )
                .context("implementation delivery uncertain; inspect history; marker retained")?,
            )
            .context("invalid implementation receipt; marker retained")?;
            ensure!(
                receipt.id > 0
                    && receipt.revision > 0
                    && receipt.card_id == t.card
                    && receipt.name == "implementation"
                    && receipt.kind == "implementation"
                    && receipt.creator == WORKER
                    && input_keys(&receipt.inputs) == pins(&original.inputs)
                    && serde_json::from_str::<Value>(&receipt.payload)
                        .ok()
                        .as_ref()
                        == Some(&result),
                "receipt does not confirm exact implementation delivery; marker retained"
            );
            let h = history(request, t.card, &["products"])?;
            let products: Vec<Product> = serde_json::from_value(h["products"].clone())?;
            ensure!(
                scoped(&h["card"], t.feature, "implementation", "implement")
                    && h["card"]["column"] == "Done"
                    && products == [receipt.clone()],
                "history does not confirm exact implementation delivery; marker retained"
            );
            pending
                .archive(t, 2)
                .context("implementation delivered but marker archival did not finish")?;
            Ok(receipt)
        },
    )
}

/// Publish only an explicitly reviewed implementation commit. The operator
/// owns preparation of the commit; integration and verification remain separate.
pub fn run(
    home: &Path,
    repo: &Path,
    card: i64,
    feature: i64,
    base: &str,
    commit: &str,
    summary: &str,
    confirmed: bool,
) -> Result<Product> {
    ensure!(confirmed, "explicit --confirm-reviewed consent is required");
    ensure!(
        card > 1
            && feature > 1
            && feature != card
            && full_oid(base)
            && full_oid(commit)
            && base.len() == commit.len()
            && base != commit,
        "expected distinct card IDs and exact full lowercase Git SHAs"
    );
    ensure!(
        !summary.trim().is_empty() && summary.len() <= 4096,
        "operator summary must be nonempty and at most 4096 bytes"
    );
    ensure!(
        !std::env::vars_os()
            .any(|(key, _)| key.as_os_str().as_encoded_bytes().starts_with(b"GIT_")),
        "unset ambient GIT_* variables before inspecting a retained implementation"
    );
    let home = home.canonicalize().context("resolve Pandaemon home")?;
    let repo = repo
        .canonicalize()
        .context("resolve implementation repository")?;
    let t = Target {
        home: &home,
        repo: &repo,
        base,
        commit,
        card,
        feature,
    };
    resume(&t, summary, &mut |req| crate::local::board(&home, req))
}
