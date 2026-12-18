//! Opt-in, single-feature controller. The native worker never owns hosted
//! verification credentials, and this path never claims release work.

use crate::{marten::OpenAiModel, protocol::Request};
use anyhow::{Context, Result, bail, ensure};
use panda_board::{Dependency, Product};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs::{self, DirBuilder, File, OpenOptions},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const WORKER: &str = "panda-develop-hosted";
const INTEGRATED: &str = "integrated-revision";
const PASSED: &str = "verification-result";
const FAILED: &str = "failed-verification";
const WORKFLOW: &str = "daeken/Pandaemon/.github/workflows/verify-integration.yml";

fn candidate_ref(oid: &str) -> String {
    format!("refs/heads/pandaemon/candidate/{oid}")
}

#[derive(Debug, Serialize)]
pub struct Report {
    feature_card: i64,
    verification_card: i64,
    commit: String,
    verdict: Verdict,
    run_url: String,
    promoted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Verdict {
    Passed,
    Failed,
}

impl Verdict {
    fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
        }
    }
}

impl Report {
    pub fn passed(&self) -> bool {
        self.verdict == Verdict::Passed
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
struct Receipt {
    commit: String,
    run_url: String,
    run_id: u64,
    run_attempt: u64,
    candidate_branch: String,
    workflow_sha: String,
    correlation: String,
    verdict: Verdict,
}

use crate::{hosted::CheckProfile, runtime::scope::HostedDependency};

trait Backend {
    fn preflight(&mut self) -> Result<()>;
    fn pending_marker(&mut self, card: i64) -> Result<bool>;
    fn native(&mut self) -> Result<()>;
    fn request(&mut self, request: Request) -> Result<Value>;
    fn check_base(&mut self, commit: &str) -> Result<()>;
    fn check_scope_evidence(&mut self, commit: &str, evidence: &Value) -> Result<()>;
    fn hosted(&mut self, target: &Target, session: &str) -> Result<Receipt>;
    fn load_receipt(&mut self, target: &Target) -> Result<Option<Receipt>>;
    fn store_receipt(&mut self, target: &Target, receipt: &Receipt) -> Result<()>;
    fn revalidate(&mut self, target: &Target, receipt: &Receipt) -> Result<CheckProfile>;
    fn promote(&mut self, commit: &str) -> Result<()>;
}

fn full_oid(oid: &str) -> bool {
    oid.len() == 40
        && oid
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn id(v: &Value) -> Option<i64> {
    v["id"].as_i64().filter(|id| *id > 0)
}

fn direct(card: &Value, parent: i64, kind: &str, key: &str) -> bool {
    card["parent_id"].as_i64() == Some(parent) && card["kind"] == kind && card["key"] == key
}

fn board(backend: &mut impl Backend) -> Result<Vec<Value>> {
    let snapshot = backend.request(Request::Board)?;
    let cards = snapshot["cards"]
        .as_array()
        .context("invalid Board snapshot")?;
    ensure!(
        snapshot["truncated"].as_u64() == Some(0)
            && snapshot
                .get("total_cards")
                .is_none_or(|total| total.as_u64() == Some(cards.len() as u64)),
        "develop requires a complete Board snapshot"
    );
    let mut seen = HashSet::new();
    ensure!(
        cards
            .iter()
            .all(|card| id(card).is_some_and(|id| seen.insert(id))),
        "Board returned invalid or duplicate card IDs"
    );
    Ok(cards.clone())
}

fn feature_active(cards: &[Value], feature: i64) -> Result<()> {
    let root = cards
        .iter()
        .find(|card| id(card) == Some(1))
        .context("missing project root")?;
    let parent = cards
        .iter()
        .find(|card| id(card) == Some(feature))
        .context("missing feature")?;
    ensure!(
        direct(parent, 1, "project", "feature"),
        "expected a feature parent"
    );
    ensure!(
        [root, parent]
            .into_iter()
            .all(|card| card["paused"] == false && card["column"] != "Blocked"),
        "project or feature is paused or blocked"
    );
    Ok(())
}

fn history(backend: &mut impl Backend, card: i64) -> Result<Value> {
    let evidence = backend.request(Request::History { id: card })?;
    ensure!(
        id(&evidence["card"]) == Some(card),
        "history returned a different card"
    );
    let truncated = evidence["truncated"]
        .as_object()
        .context("missing history limits")?;
    ensure!(
        !truncated.contains_key("products") && !truncated.contains_key("dependencies"),
        "cannot use truncated product or dependency history for card #{card}"
    );
    Ok(evidence)
}

fn products(history: &Value) -> Result<Vec<Product>> {
    Ok(serde_json::from_value(history["products"].clone())?)
}

#[derive(Debug)]
struct Target {
    card: i64,
    verification: Value,
    integration: Product,
    commit: String,
    result: Option<Product>,
    hosted_dependencies: Vec<HostedDependency>,
}

fn target(backend: &mut impl Backend, feature: i64) -> Result<Target> {
    let cards = board(backend)?;
    feature_active(&cards, feature)?;
    let children: Vec<_> = cards
        .iter()
        .filter(|card| {
            card["parent_id"].as_i64() == Some(feature) && card["kind"] == "verification"
        })
        .collect();
    let [verification] = children.as_slice() else {
        bail!(
            "feature #{feature} needs exactly one direct verification card; found {}",
            children.len()
        );
    };
    ensure!(
        direct(verification, feature, "verification", "verify"),
        "unexpected verification card kind or key"
    );
    let card = id(verification).context("invalid verification ID")?;
    let verification = history(backend, card)?;
    let status = &verification["card"];
    ensure!(
        direct(status, feature, "verification", "verify"),
        "verification card moved or changed kind"
    );
    let deps: Vec<Dependency> = serde_json::from_value(verification["dependencies"].clone())?;
    let producers: Vec<_> = deps
        .into_iter()
        .filter_map(|dep| match dep {
            Dependency::Delivery { card_id, name } if name == INTEGRATED => Some(card_id),
            _ => None,
        })
        .collect();
    let [producer] = producers.as_slice() else {
        bail!("verification needs exactly one integration input");
    };
    ensure!(
        cards
            .iter()
            .any(|c| id(c) == Some(*producer) && direct(c, feature, "integration", "integrate")),
        "verification integration dependency leaves this feature"
    );
    let upstream = history(backend, *producer)?;
    ensure!(
        direct(&upstream["card"], feature, "integration", "integrate")
            && upstream["card"]["column"] == "Done",
        "integration is not a completed child of this feature"
    );
    let integration = products(&upstream)?
        .into_iter()
        .rev()
        .find(|p| p.card_id == *producer && p.name == INTEGRATED && p.kind == "integration")
        .context("integration has not delivered a revision")?;
    let payload: Value = serde_json::from_str(&integration.payload)?;
    let commit = payload["commit"]
        .as_str()
        .filter(|oid| full_oid(oid))
        .context("integration is not a full lowercase GitHub commit SHA")?
        .to_owned();
    let hosted_dependencies = crate::runtime::scope::require_audit(&payload, &commit)?;
    backend.check_scope_evidence(&commit, &payload["scope_checks"])?;
    let result = products(&verification)?
        .into_iter()
        .rev()
        .find(|p| matches!(p.name.as_str(), PASSED | FAILED));
    Ok(Target {
        card,
        verification: status.clone(),
        integration,
        commit,
        result,
        hosted_dependencies,
    })
}

fn pinned_product(result: &Product, target: &Target) -> bool {
    result.inputs.iter().any(|input| {
        input.product_id == target.integration.id && input.revision == target.integration.revision
    })
}

fn receipt_from_board(target: &Target, product: &Product) -> Result<Receipt> {
    ensure!(
        product.card_id == target.card
            && product.creator == WORKER
            && product.kind == "verification"
            && pinned_product(product, target),
        "existing board delivery is not this controller's receipt for the current integration"
    );
    let payload: Value = serde_json::from_str(&product.payload)?;
    let verdict = match (product.name.as_str(), payload["verdict"].as_str()) {
        (PASSED, Some("passed")) => Verdict::Passed,
        (FAILED, Some("failed")) => Verdict::Failed,
        _ => bail!("inconsistent verification verdict"),
    };
    let receipt: Receipt = serde_json::from_value(payload)?;
    ensure!(
        receipt.verdict == verdict,
        "inconsistent hosted receipt verdict"
    );
    check_receipt(target, &receipt)?;
    Ok(receipt)
}

fn check_receipt(target: &Target, receipt: &Receipt) -> Result<()> {
    ensure!(
        receipt.commit == target.commit
            && receipt.run_id > 0
            && receipt.run_attempt == 1
            && receipt.candidate_branch == candidate_ref(&target.commit)
            && full_oid(&receipt.workflow_sha)
            && receipt.run_url
                == format!(
                    "https://github.com/daeken/Pandaemon/actions/runs/{}/attempts/{}",
                    receipt.run_id, receipt.run_attempt
                ),
        "hosted verification did not return a run URL for the exact integration"
    );
    Ok(())
}

fn agent(backend: &mut impl Backend, payload: Value) -> Result<Value> {
    backend.request(Request::Agent(payload))
}

fn claim(backend: &mut impl Backend, feature: i64, target: &Target) -> Result<String> {
    let card = &target.verification;
    let now = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())?;
    ensure!(
        card["reasons"].as_array().is_some_and(Vec::is_empty)
            && (card["waiting"].is_null()
                || card["waiting"]["retry_at"]
                    .as_i64()
                    .is_some_and(|retry| retry <= now)),
        "verification card #{} is not eligible",
        target.card
    );
    let assignment = agent(
        backend,
        json!({"op":"claim", "worker":WORKER, "card":target.card}),
    )
    .context("verification claim outcome uncertain; refresh the Board before retrying")?;
    ensure!(
        !assignment.is_null(),
        "verification card is no longer claimable"
    );
    let assigned = &assignment["card"];
    ensure!(
        id(assigned) == Some(target.card)
            && assigned["parent_id"].as_i64() == Some(feature)
            && assigned["revision"].as_i64().is_some()
            && assigned["revision"] == card["revision"]
            && assignment["job"]["kind"] == "verification"
            && assignment["job"]["key"] == "verify",
        "unexpected verification assignment; do not use its session, let the lease expire"
    );
    let inputs: Vec<Product> = serde_json::from_value(assignment["inputs"].clone())?;
    let mut integrated = inputs.iter().filter(|p| p.name == INTEGRATED);
    ensure!(
        integrated.next() == Some(&target.integration) && integrated.next().is_none(),
        "claimed integration differs from the scoped board evidence; let the lease expire"
    );
    Ok(assignment["session"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("missing verification session")?
        .into())
}

fn same_target(current: &Target, expected: &Target) -> Result<()> {
    ensure!(
        current.card == expected.card
            && current.integration == expected.integration
            && current.commit == expected.commit,
        "verification scope or integration changed"
    );
    Ok(())
}

fn heartbeat(home: &Path, session: &str) -> Result<()> {
    let reply = crate::local::board(
        home,
        Request::Agent(json!({"op":"heartbeat", "session":session})),
    )?;
    check_heartbeat(&reply)
}

fn check_heartbeat(reply: &Value) -> Result<()> {
    ensure!(
        reply["expires_at"]
            .as_i64()
            .is_some_and(|expiry| expiry > 0),
        "invalid heartbeat response"
    );
    Ok(())
}

fn check_scope(
    backend: &mut impl Backend,
    feature: i64,
    cards: &[Value],
    live: Option<i64>,
) -> Result<()> {
    feature_active(cards, feature)?;
    let mut scope = HashSet::from([feature]);
    loop {
        let mut changed = false;
        for card in cards {
            if card["parent_id"]
                .as_i64()
                .is_some_and(|parent| scope.contains(&parent))
            {
                changed |= scope.insert(id(card).context("invalid scope card ID")?);
            }
        }
        if !changed {
            break;
        }
    }
    for card in cards
        .iter()
        .filter(|card| id(card).is_some_and(|id| scope.contains(&id)))
    {
        let card_id = id(card).context("invalid scope card ID")?;
        ensure!(
            !backend.pending_marker(card_id)?,
            "card #{card_id} has an unresolved native execution marker; reconcile before develop"
        );
        if card["column"] != "InProgress" && card["column"] != "In progress" {
            continue;
        }
        if live == Some(card_id) {
            continue;
        } // Our exact, heartbeat-fenced claim.
        if direct(card, feature, "verification", "verify")
            && card["reasons"].as_array().is_some_and(Vec::is_empty)
        {
            let h = history(backend, card_id)?;
            let attempts: Vec<panda_board::Attempt> =
                serde_json::from_value(h["attempts"].clone())?;
            let now = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())?;
            // The previous controller might have dispatched. The existing
            // journal (or lack of a pre-dispatch binding) is the only resume path.
            if attempts
                .last()
                .is_some_and(|a| a.worker == WORKER && !a.ended && a.expires_at <= now)
            {
                continue;
            }
        }
        bail!(
            "card #{card_id} has unresolved execution; reconcile or let its verification lease expire before develop"
        );
    }
    Ok(())
}

fn develop(backend: &mut impl Backend, feature: i64, promote: bool) -> Result<Report> {
    let cards = board(backend)?;
    check_scope(backend, feature, &cards, None)?;
    // A completed verification or expired controller claim is a resume, not
    // an invitation to claim more native work. In the completed case remote
    // main may already have advanced; the promotion backend reconciles it.
    let resume = cards.iter().any(|card| {
        direct(card, feature, "verification", "verify")
            && matches!(
                card["column"].as_str(),
                Some("Done" | "InProgress" | "In progress")
            )
    });
    if !resume {
        backend.preflight()?;
        let refreshed = board(backend)?;
        check_scope(backend, feature, &refreshed, None)?;
        backend.native()?;
    }
    let refreshed = board(backend)?;
    check_scope(backend, feature, &refreshed, None)?;
    let expected = target(backend, feature)?;
    backend.check_base(&expected.commit)?;
    let persisted = backend.load_receipt(&expected)?;
    let (receipt, delivery) = if expected.verification["column"] == "Done" {
        let delivery = expected
            .result
            .as_ref()
            .context("verification is Done without a delivery")?;
        let receipt = receipt_from_board(&expected, delivery)?;
        ensure!(
            persisted.as_ref() == Some(&receipt),
            "board delivery does not match the private hosted receipt"
        );
        (receipt, delivery.clone())
    } else {
        ensure!(
            expected.result.is_none(),
            "verification was reopened after delivery; reconcile before retrying"
        );
        if let Some(receipt) = &persisted {
            check_receipt(&expected, receipt)?;
        }
        let session = claim(backend, feature, &expected)?;
        let renew = |backend: &mut _| -> Result<()> {
            check_heartbeat(&agent(
                backend,
                json!({"op":"heartbeat", "session":session}),
            )?)
        };
        let result = (|| -> Result<_> {
            renew(backend)?;
            let receipt = match persisted {
                Some(receipt) => receipt,
                None => {
                    let receipt = backend.hosted(&expected, &session)?;
                    check_receipt(&expected, &receipt)?;
                    backend.store_receipt(&expected, &receipt)?;
                    receipt
                }
            };
            let refreshed = board(backend)?;
            check_scope(backend, feature, &refreshed, Some(expected.card))?;
            same_target(&target(backend, feature)?, &expected)?;
            renew(backend)?;
            let mut result = serde_json::to_value(&receipt)?;
            result["summary"] = json!(format!(
                "GitHub-hosted verification {} for {}: {}",
                receipt.verdict.as_str(),
                receipt.commit,
                receipt.run_url
            ));
            let delivery = agent(
                backend,
                json!({"op":"deliver", "session":session, "result":result}),
            )?;
            let delivery: Product = serde_json::from_value(delivery)?;
            ensure!(
                receipt_from_board(&expected, &delivery)? == receipt,
                "unexpected verification delivery response"
            );
            Ok((receipt, delivery))
        })();
        // Do not release a potentially superseded session, or pretend an
        // unacknowledged delivery did not happen. The controller can retry after
        // the lease expires; the Board and journals determine what to resume.
        result.with_context(|| format!("stopped on verification card #{}; check Board history and retry after any active lease expires", expected.card))?
    };
    let promoted = promote && receipt.verdict == Verdict::Passed;
    if promoted {
        let checked = backend.revalidate(&expected, &receipt).with_context(|| {
            format!(
                "cannot revalidate hosted pass for {} at {}; not promoted",
                receipt.commit, receipt.run_url
            )
        })?;
        let refreshed = board(backend)?;
        check_scope(backend, feature, &refreshed, None)?;
        let current = target(backend, feature)?;
        same_target(&current, &expected)?;
        ensure!(
            current.verification["column"] == "Done"
                && current.verification["paused"] == false
                && current.result.as_ref() == Some(&delivery),
            "verification delivery or admission changed before promotion"
        );
        ensure!(
            current
                .hosted_dependencies
                .iter()
                .all(|dependency| dependency.required_check == checked),
            "required criterion hosted CI profile was not established; not promoted"
        );
        backend.promote(&receipt.commit).with_context(|| format!(
            "hosted verification passed for {} at {}; promotion not confirmed; retry with the same base and --promote",
            receipt.commit, receipt.run_url
        ))?;
    }
    Ok(Report {
        feature_card: feature,
        verification_card: expected.card,
        commit: receipt.commit,
        verdict: receipt.verdict,
        run_url: receipt.run_url,
        promoted,
    })
}

struct Controller<'a> {
    home: &'a Path,
    repo: PathBuf,
    base: &'a str,
    feature: i64,
    model: OpenAiModel,
    state: PathBuf,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
struct Binding {
    repo: PathBuf,
    base: String,
}

fn private_dir(path: &Path) -> Result<()> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {
            File::open(path.parent().context("state directory without parent")?)?.sync_all()?
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(err) => return Err(err.into()),
    }
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_dir() && meta.permissions().mode() & 0o077 == 0,
        "develop state must be a private directory (0700)"
    );
    Ok(())
}

fn read_private<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.permissions().mode() & 0o077 == 0 && meta.len() <= 16384,
        "develop state must be a private regular file (0600)"
    );
    Ok(Some(serde_json::from_reader(file).context(
        "invalid develop state; reconcile before retrying",
    )?))
}

fn write_private(path: &Path, data: &impl Serialize) -> Result<()> {
    let dir = path.parent().context("state file without parent")?;
    let file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(file.as_file(), data)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path)?;
    File::open(dir)?.sync_all()?;
    Ok(())
}

fn git_output(repo: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.as_bytes().starts_with(b"GIT_") {
            command.env_remove(key);
        }
    }
    let output = command
        .arg("-C")
        .arg(repo)
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args(args)
        .output()?;
    ensure!(output.status.success(), "local Git {} failed", args[0]);
    Ok(output.stdout)
}

fn git(repo: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8(git_output(repo, args)?)?
        .trim_end_matches('\n')
        .to_owned())
}

fn disjoint(a: &[u8], b: &[u8]) -> bool {
    fn contains(a: &[u8], b: &[u8]) -> bool {
        b.get(..a.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(a))
            && (b.len() == a.len() || b.get(a.len()) == Some(&b'/'))
    }
    !contains(a, b) && !contains(b, a)
}

fn untracked(records: &[u8], path: &Path) -> Result<()> {
    for entry in records.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let separator = entry
            .iter()
            .position(|b| *b == b'\t')
            .context("invalid tracked path record")?;
        ensure!(
            disjoint(&entry[separator + 1..], path.as_os_str().as_bytes()),
            "develop state overlaps a tracked file or non-directory ancestor"
        );
    }
    Ok(())
}

impl Controller<'_> {
    fn check_paths(&self, integration: Option<&str>) -> Result<()> {
        let root =
            PathBuf::from(git(&self.repo, &["rev-parse", "--show-toplevel"])?).canonicalize()?;
        let git_dir = PathBuf::from(git(
            &self.repo,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?)
        .canonicalize()?;
        let state = self.state.parent().context("missing state root")?;
        ensure!(
            root == self.repo && self.home.canonicalize()? == self.home,
            "develop requires canonical checkout and home paths"
        );
        ensure!(
            !state.starts_with(&git_dir) && !git_dir.starts_with(state),
            "develop state overlaps Git metadata"
        );
        for dir in [state, self.state.as_path()] {
            match fs::symlink_metadata(dir) {
                Ok(meta) => ensure!(
                    meta.is_dir()
                        && meta.permissions().mode() & 0o077 == 0
                        && dir.canonicalize()? == dir,
                    "develop state is not a private canonical directory"
                ),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound && integration.is_none() => {
                    ()
                }
                Err(err) => return Err(err.into()),
            }
        }
        let workspaces = self.home.join("workspaces");
        match fs::symlink_metadata(&workspaces) {
            Ok(meta) => ensure!(
                meta.is_dir() && workspaces.canonicalize()? == workspaces,
                "native workspace root must not escape Pandaemon home"
            ),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
            Err(err) => return Err(err.into()),
        }
        ensure!(
            !root.starts_with(&workspaces)
                && !state.starts_with(&workspaces)
                && !workspaces.starts_with(state),
            "develop controller must not use a native candidate checkout"
        );
        if let Ok(relative) = state.strip_prefix(&root) {
            ensure!(
                relative == Path::new(".pandaemon/host/develop"),
                "only the development home is allowed inside the checkout"
            );
            let ignored = format!("{}/", relative.to_str().context("non-UTF-8 state path")?);
            git_output(
                &self.repo,
                &["check-ignore", "--quiet", "--no-index", "--", &ignored],
            )
            .context("develop state inside the checkout must be ignored")?;
            untracked(
                &git_output(&self.repo, &["ls-files", "--stage", "-z"])?,
                relative,
            )?;
            for tree in [Some(self.base), integration].into_iter().flatten() {
                untracked(
                    &git_output(&self.repo, &["ls-tree", "--full-tree", "-r", "-z", tree])?,
                    relative,
                )?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
struct Candidate {
    checkout: Binding,
    feature: i64,
    verification: i64,
    input_id: i64,
    input_revision: i64,
    integration: String,
    branch: String,
    workflow: String,
}

#[derive(Deserialize, Serialize)]
struct SavedReceipt {
    candidate: Candidate,
    receipt: Receipt,
}

impl Controller<'_> {
    fn candidate(&self, target: &Target) -> Candidate {
        Candidate {
            checkout: Binding {
                repo: self.repo.clone(),
                base: self.base.to_owned(),
            },
            feature: self.feature,
            verification: target.card,
            input_id: target.integration.id,
            input_revision: target.integration.revision,
            integration: target.commit.clone(),
            branch: candidate_ref(&target.commit),
            workflow: WORKFLOW.to_owned(),
        }
    }

    fn candidate_dir(&self, target: &Target) -> PathBuf {
        self.state.join(format!(
            "candidate-{}-{}-{}",
            target.card, target.integration.id, target.integration.revision
        ))
    }

    fn bind_candidate(&self, target: &Target) -> Result<PathBuf> {
        let dir = self.candidate_dir(target);
        private_dir(&dir)?;
        let candidate = self.candidate(target);
        let path = dir.join("candidate.json");
        match read_private::<Candidate>(&path)? {
            Some(previous) => ensure!(previous == candidate, "candidate journal identity changed"),
            None => write_private(&path, &candidate)?,
        }
        Ok(dir)
    }
}

impl Backend for Controller<'_> {
    fn check_scope_evidence(&mut self, commit: &str, evidence: &Value) -> Result<()> {
        crate::runtime::scope::verify_git_evidence(&self.repo, commit, evidence)
    }

    fn preflight(&mut self) -> Result<()> {
        self.check_paths(None)?;
        ensure!(
            git(&self.repo, &["symbolic-ref", "HEAD"])? == "refs/heads/main"
                && git(&self.repo, &["rev-parse", "--verify", "refs/heads/main"])? == self.base,
            "local checkout must be on main at the expected base before native work"
        );
        let origin = git(
            &self.repo,
            &["config", "--local", "--get-all", "remote.origin.url"],
        )?;
        ensure!(
            matches!(
                origin.as_str(),
                "git@github.com:daeken/Pandaemon.git" | "ssh://git@github.com/daeken/Pandaemon.git"
            ),
            "develop requires the authoritative Pandaemon repository"
        );
        // Run outside the repository and ignore ambient Git configuration. A
        // configured URL rewrite or a local origin-tracking ref is not proof.
        let scratch = tempfile::tempdir()?;
        let mut command = Command::new("/usr/bin/git");
        for (key, _) in std::env::vars_os() {
            if key.as_bytes().starts_with(b"GIT_") {
                command.env_remove(key);
            }
        }
        let output = command.current_dir(scratch.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0").env("GIT_CEILING_DIRECTORIES", scratch.path().parent().context("missing scratch parent")?)
            .env("GIT_SSH_COMMAND", "/usr/bin/ssh -F /dev/null -o BatchMode=yes -o StrictHostKeyChecking=yes -o ForwardAgent=no -o ClearAllForwardings=yes -o ConnectTimeout=15 -o ServerAliveInterval=15 -o ServerAliveCountMax=2")
            .args(["ls-remote", "--exit-code", "--refs", "ssh://git@github.com/daeken/Pandaemon.git", "refs/heads/main"]).output()?;
        ensure!(
            output.status.success()
                && output.stdout == format!("{}\trefs/heads/main\n", self.base).as_bytes(),
            "authoritative remote main could not be proven at the expected base; no native work started"
        );
        ensure!(
            git(&self.repo, &["symbolic-ref", "HEAD"])? == "refs/heads/main"
                && git(&self.repo, &["rev-parse", "--verify", "refs/heads/main"])? == self.base,
            "local main moved during preflight"
        );
        Ok(())
    }

    fn pending_marker(&mut self, card: i64) -> Result<bool> {
        match fs::symlink_metadata(self.home.join("runner-pending").join(card.to_string())) {
            Ok(_) => Ok(true),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    fn native(&mut self) -> Result<()> {
        crate::runner::run_feature_once_with_model(
            self.home,
            &self.repo,
            self.base,
            self.feature,
            self.model,
        )
    }

    fn request(&mut self, request: Request) -> Result<Value> {
        crate::local::board(self.home, request)
    }

    fn check_base(&mut self, commit: &str) -> Result<()> {
        ensure!(
            commit != self.base
                && git(
                    &self.repo,
                    &["rev-parse", "--verify", &format!("{commit}^{{commit}}")]
                )? == commit,
            "integration must be a distinct exact local commit"
        );
        git_output(
            &self.repo,
            &["merge-base", "--is-ancestor", self.base, commit],
        )
        .context("integration does not descend from the selected base")?;
        self.check_paths(Some(commit))
    }

    fn hosted(&mut self, target: &Target, session: &str) -> Result<Receipt> {
        use crate::hosted::{HostedError, HostedRequest};
        self.check_paths(Some(&target.commit))?;
        let dir = self.bind_candidate(target)?;
        let state_dir = dir.join("hosted");
        private_dir(&state_dir)?;
        let branch = with_publish_heartbeat(self.home, session, || {
            crate::promotion::publish_candidate(&self.repo, self.base, &target.commit)
        })?;
        ensure!(
            branch == candidate_ref(&target.commit),
            "publication did not return the exact candidate ref"
        );
        let request = HostedRequest {
            state_dir: &state_dir,
            integration_oid: &target.commit,
            candidate_branch: &branch,
        };
        let (hosted, verdict) =
            match crate::hosted::verify(&request, || heartbeat(self.home, session)) {
                Ok(receipt) => (receipt, Verdict::Passed),
                Err(HostedError::TestFailed(receipt)) => (receipt, Verdict::Failed),
                Err(err) => return Err(err.into()),
            };
        Ok(Receipt {
            run_url: hosted.url(),
            commit: hosted.integration_oid,
            candidate_branch: hosted.candidate_branch,
            run_id: hosted.run_id,
            run_attempt: hosted.run_attempt,
            workflow_sha: hosted.workflow_sha,
            correlation: hosted.correlation,
            verdict,
        })
    }

    fn load_receipt(&mut self, target: &Target) -> Result<Option<Receipt>> {
        let dir = self.candidate_dir(target);
        match fs::symlink_metadata(&dir) {
            Ok(_) => private_dir(&dir)?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        }
        let Some(saved) = read_private::<SavedReceipt>(&dir.join("receipt.json"))? else {
            return Ok(None);
        };
        ensure!(
            saved.candidate == self.candidate(target)
                && read_private::<Candidate>(&dir.join("candidate.json"))? == Some(saved.candidate),
            "private verification receipt is bound to a different candidate"
        );
        Ok(Some(saved.receipt))
    }

    fn store_receipt(&mut self, target: &Target, receipt: &Receipt) -> Result<()> {
        let dir = self.bind_candidate(target)?;
        write_private(
            &dir.join("receipt.json"),
            &SavedReceipt {
                candidate: self.candidate(target),
                receipt: receipt.clone(),
            },
        )
    }

    fn revalidate(&mut self, target: &Target, receipt: &Receipt) -> Result<CheckProfile> {
        let state_dir = self.candidate_dir(target).join("hosted");
        let meta = fs::symlink_metadata(&state_dir)?;
        ensure!(
            meta.is_dir()
                && meta.permissions().mode() & 0o077 == 0
                && state_dir.canonicalize()? == state_dir,
            "missing private hosted journal directory"
        );
        let request = crate::hosted::HostedRequest {
            state_dir: &state_dir,
            integration_oid: &target.commit,
            candidate_branch: &receipt.candidate_branch,
        };
        let hosted = crate::hosted::HostedReceipt {
            integration_oid: receipt.commit.clone(),
            candidate_branch: receipt.candidate_branch.clone(),
            correlation: receipt.correlation.clone(),
            run_id: receipt.run_id,
            run_attempt: receipt.run_attempt,
            workflow_sha: receipt.workflow_sha.clone(),
        };
        Ok(crate::hosted::revalidate(&request, &hosted, || Ok(()))?)
    }

    fn promote(&mut self, commit: &str) -> Result<()> {
        self.check_paths(Some(commit))?;
        crate::promotion::promote_verified(&self.repo, self.base, commit)
    }
}

fn with_publish_heartbeat<T>(
    home: &Path,
    session: &str,
    publish: impl FnOnce() -> Result<T>,
) -> Result<T> {
    heartbeat(home, session)?;
    thread::scope(|scope| {
        let (stop, rx) = mpsc::channel::<()>();
        let keepalive = scope.spawn(move || -> Result<()> {
            while let Err(mpsc::RecvTimeoutError::Timeout) =
                rx.recv_timeout(Duration::from_secs(30))
            {
                heartbeat(home, session)?;
            }
            Ok(())
        });
        let published = publish();
        drop(stop);
        keepalive
            .join()
            .map_err(|_| anyhow::anyhow!("verification heartbeat stopped unexpectedly"))??;
        let result = published?;
        heartbeat(home, session)?;
        Ok(result)
    })
}

/// Run the reviewed feature pipeline once. Passing `promote` authorizes only
/// the verified Git fast-forward, never a release claim or deployment.
pub fn run(home: &Path, repo: &Path, base: &str, feature: i64, promote: bool) -> Result<Report> {
    run_with_model(
        home,
        repo,
        base,
        feature,
        promote,
        crate::runner::DEFAULT_FEATURE_MODEL,
    )
}

/// Select the subscription model for this run's native phase only.
pub fn run_with_model(
    home: &Path,
    repo: &Path,
    base: &str,
    feature: i64,
    promote: bool,
    model: OpenAiModel,
) -> Result<Report> {
    ensure!(
        feature > 1 && full_oid(base),
        "develop needs a feature ID and a full lowercase 40-character base commit SHA"
    );
    let repo = repo.canonicalize().context("resolve develop repository")?;
    ensure!(
        git(
            &repo,
            &["rev-parse", "--verify", &format!("{base}^{{commit}}")]
        )? == base,
        "base is not an exact local commit"
    );
    let home = &home.canonicalize().context("resolve Pandaemon home")?;
    let state_root = home.join("develop");
    // Validate the requested feature before making a durable binding.
    let state = state_root.join(format!("feature-{feature}"));
    let mut controller = Controller {
        home,
        repo,
        base,
        feature,
        model,
        state,
    };
    feature_active(&board(&mut controller)?, feature)?;
    controller.check_paths(None)?;
    private_dir(&state_root)?;
    private_dir(&controller.state)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(controller.state.join("lock"))?;
    lock.try_lock()
        .context("another develop command is using this feature")?;
    let binding = Binding {
        repo: controller.repo.clone(),
        base: base.to_owned(),
    };
    let binding_path = controller.state.join("binding.json");
    match read_private::<Binding>(&binding_path)? {
        Some(previous) => ensure!(
            previous == binding,
            "this feature is already bound to another repository path or base"
        ),
        None => write_private(&binding_path, &binding)?,
    }
    develop(&mut controller, feature, promote)
}

#[cfg(test)]
mod tests {
    use super::*;
    use panda_board::Input;

    const FEATURE: i64 = 10;
    const INTEGRATION: i64 = 11;
    const VERIFY: i64 = 12;

    struct Fake {
        integration: Product,
        returned: Receipt,
        persisted: Option<Receipt>,
        delivered: Option<Product>,
        ops: Vec<&'static str>,
        lost_delivery: bool,
        promotion_error: bool,
        out_of_scope: bool,
        other_dependency: bool,
        no_heartbeat: bool,
        stale_base: bool,
        marked_card: Option<i64>,
        uncertain_hosted: bool,
        invalid_revalidation: bool,
    }

    impl Fake {
        fn new(verdict: Verdict) -> Self {
            let commit = "a".repeat(40);
            Self {
                integration: Product {
                    id: 40,
                    card_id: INTEGRATION,
                    revision: 2,
                    name: INTEGRATED.into(),
                    kind: "integration".into(),
                    creator: "test".into(),
                    payload: json!({"commit":commit,
                        "feature_scope_audit":{"version":1,"commit":commit,"criteria":[
                            {"id":"goal","requirement":"Original outcome"},
                            {"id":"plan-1","requirement":"Exercise the outcome"}]},
                        "scope_checks":[{"id":"goal","status":"covered","evidence":"Inspected exact implementation",
                            "behavior":{"path":"src/lib.rs","line":1,"excerpt":"result"},"verification":{"path":"tests/feature.rs","line":1,"excerpt":"assert"}},
                            {"id":"plan-1","status":"covered","evidence":"Checked outcome fixture",
                             "behavior":{"path":"src/lib.rs","line":1,"excerpt":"result"},"verification":{"path":"tests/feature.rs","line":1,"excerpt":"assert"}}] }).to_string(),
                    criteria: String::new(),
                    inputs: vec![],
                },
                returned: Receipt {
                    candidate_branch: candidate_ref(&commit),
                    commit,
                    run_id: 1234,
                    run_attempt: 1,
                    run_url: "https://github.com/daeken/Pandaemon/actions/runs/1234/attempts/1"
                        .into(),
                    workflow_sha: "b".repeat(40),
                    correlation: "c".repeat(32),
                    verdict,
                },
                persisted: None,
                delivered: None,
                ops: vec![],
                lost_delivery: false,
                promotion_error: false,
                out_of_scope: false,
                other_dependency: false,
                no_heartbeat: false,
                stale_base: false,
                marked_card: None,
                uncertain_hosted: false,
                invalid_revalidation: false,
            }
        }

        fn dependencies(&mut self, rows: Value) {
            let mut payload: Value = serde_json::from_str(&self.integration.payload).unwrap();
            payload[crate::runtime::scope::HOSTED_DEPENDENCIES] = rows;
            self.integration.payload = payload.to_string();
        }

        fn card(&self, id: i64) -> Value {
            let (parent, kind, key, column) = match id {
                1 => (None, "project", "root", "Backlog"),
                FEATURE => (Some(1), "project", "feature", "Backlog"),
                INTEGRATION => (Some(FEATURE), "integration", "integrate", "Done"),
                VERIFY => (
                    Some(FEATURE),
                    "verification",
                    "verify",
                    if self.delivered.is_some() {
                        "Done"
                    } else {
                        "Ready"
                    },
                ),
                13 => (Some(1), "verification", "verify", "Ready"),
                14 => (Some(FEATURE), "release", "release", "Ready"),
                _ => panic!("unexpected card {id}"),
            };
            json!({"id":id, "revision":1, "parent_id":parent, "kind":kind, "key":key, "column":column, "paused":false, "reasons":[]})
        }
    }

    impl Backend for Fake {
        fn check_scope_evidence(&mut self, _commit: &str, _evidence: &Value) -> Result<()> {
            Ok(())
        }

        fn preflight(&mut self) -> Result<()> {
            self.ops.push("preflight");
            ensure!(!self.stale_base, "remote main moved");
            Ok(())
        }
        fn pending_marker(&mut self, card: i64) -> Result<bool> {
            Ok(self.marked_card == Some(card))
        }
        fn native(&mut self) -> Result<()> {
            self.ops.push("native");
            Ok(())
        }

        fn request(&mut self, request: Request) -> Result<Value> {
            match request {
                Request::Board => Ok(
                    json!({"truncated":0,"cards":([1,FEATURE,INTEGRATION,VERIFY,13,14].map(|id| self.card(id)))}),
                ),
                Request::History { id: INTEGRATION } => Ok(
                    json!({"card":self.card(INTEGRATION),"truncated":{},"products":[self.integration],"dependencies":[]}),
                ),
                Request::History { id: VERIFY } => {
                    Ok(json!({"card":self.card(VERIFY), "truncated":{},
                    "products":self.delivered.iter().collect::<Vec<_>>(),
                    "dependencies":[Dependency::Delivery { card_id: if self.other_dependency { 13 } else { INTEGRATION },name: INTEGRATED.into() }]}))
                }
                Request::Agent(r) => match r["op"].as_str().unwrap() {
                    "claim" => {
                        assert_eq!(r["card"], VERIFY);
                        assert_eq!(r["worker"], WORKER);
                        self.ops.push("claim");
                        Ok(
                            json!({"job":{"kind":"verification","key":"verify"},"session":"test-secret",
                            "inputs":[self.integration], "card":self.card(if self.out_of_scope {13} else {VERIFY})}),
                        )
                    }
                    "heartbeat" => {
                        assert_eq!(r["session"], "test-secret");
                        self.ops.push("heartbeat");
                        ensure!(!self.no_heartbeat, "lease lost");
                        Ok(json!({"expires_at":1}))
                    }
                    "deliver" => {
                        assert_eq!(r["session"], "test-secret");
                        self.ops.push("deliver");
                        assert_eq!(r["result"]["commit"], self.returned.commit);
                        assert_eq!(r["result"]["run_url"], self.returned.run_url);
                        assert_eq!(r["result"]["verdict"], self.returned.verdict.as_str());
                        let product = Product {
                            id: 41,
                            card_id: VERIFY,
                            revision: 1,
                            name: if self.returned.verdict == Verdict::Passed {
                                PASSED
                            } else {
                                FAILED
                            }
                            .into(),
                            kind: "verification".into(),
                            payload: r["result"].to_string(),
                            criteria: String::new(),
                            creator: WORKER.into(),
                            inputs: vec![Input {
                                product_id: self.integration.id,
                                revision: self.integration.revision,
                            }],
                        };
                        assert!(self.delivered.replace(product.clone()).is_none());
                        ensure!(!self.lost_delivery, "reply lost after delivery");
                        Ok(serde_json::to_value(product)?)
                    }
                    op => panic!("unexpected agent operation {op}"),
                },
                _ => panic!("unexpected board request"),
            }
        }

        fn check_base(&mut self, commit: &str) -> Result<()> {
            assert_eq!(commit, "a".repeat(40));
            Ok(())
        }
        fn hosted(&mut self, target: &Target, session: &str) -> Result<Receipt> {
            assert_eq!(target.card, VERIFY);
            assert_eq!(session, "test-secret");
            self.ops.push("hosted");
            ensure!(!self.uncertain_hosted, "unknown run status");
            Ok(self.returned.clone())
        }
        fn load_receipt(&mut self, _: &Target) -> Result<Option<Receipt>> {
            Ok(self.persisted.clone())
        }
        fn store_receipt(&mut self, _: &Target, receipt: &Receipt) -> Result<()> {
            assert!(self.persisted.replace(receipt.clone()).is_none());
            self.ops.push("save");
            Ok(())
        }
        fn revalidate(&mut self, target: &Target, receipt: &Receipt) -> Result<CheckProfile> {
            assert_eq!(target.card, VERIFY);
            assert_eq!(*receipt, self.returned);
            self.ops.push("revalidate");
            ensure!(!self.invalid_revalidation, "required hosted job missing");
            Ok(CheckProfile::PandaemonMacosRustSwiftV1)
        }
        fn promote(&mut self, commit: &str) -> Result<()> {
            assert_eq!(commit, self.returned.commit);
            assert!(self.delivered.is_some());
            self.ops.push("promote");
            ensure!(!self.promotion_error, "promotion interrupted");
            Ok(())
        }
    }

    #[test]
    fn hosted_pass_does_not_authorize_promotion_without_exact_scope_audit() -> Result<()> {
        let mut fake = Fake::new(Verdict::Passed);
        let audited = fake.integration.payload.clone();
        fake.integration.payload = json!({"commit":fake.returned.commit}).to_string();
        assert!(
            develop(&mut fake, FEATURE, true)
                .unwrap_err()
                .to_string()
                .contains("no feature scope audit")
        );
        assert!(!fake.ops.contains(&"hosted") && !fake.ops.contains(&"promote"));

        fake.integration.payload = audited;
        assert!(develop(&mut fake, FEATURE, false)?.passed());
        fake.ops.clear();
        let mut payload: Value = serde_json::from_str(&fake.integration.payload)?;
        payload["feature_scope_audit"]["commit"] = json!("b".repeat(40));
        fake.integration.payload = payload.to_string();
        assert!(
            develop(&mut fake, FEATURE, true)
                .unwrap_err()
                .to_string()
                .contains("no complete scope audit")
        );
        assert!(fake.ops.is_empty());
        Ok(())
    }

    #[test]
    fn opt_in_promotion_reuses_confirmed_delivery_with_no_second_claim_or_dispatch() -> Result<()> {
        let mut fake = Fake::new(Verdict::Passed);
        let report = develop(&mut fake, FEATURE, false)?;
        assert!(report.passed() && !report.promoted);
        assert_eq!(
            fake.ops,
            [
                "preflight",
                "native",
                "claim",
                "heartbeat",
                "hosted",
                "save",
                "heartbeat",
                "deliver"
            ]
        );
        fake.ops.clear();
        fake.promotion_error = true;
        assert!(develop(&mut fake, FEATURE, true).is_err());
        assert_eq!(fake.ops, ["revalidate", "promote"]);
        fake.ops.clear();
        fake.stale_base = true; // Remote may already be at the verified tip.
        fake.promotion_error = false;
        assert!(develop(&mut fake, FEATURE, true)?.promoted);
        assert_eq!(fake.ops, ["revalidate", "promote"]);
        Ok(())
    }

    #[test]
    fn lost_delivery_reply_stops_promotion_until_board_is_reconciled() -> Result<()> {
        let mut fake = Fake::new(Verdict::Passed);
        fake.lost_delivery = true;
        assert!(develop(&mut fake, FEATURE, true).is_err());
        assert_eq!(fake.ops.last(), Some(&"deliver"));
        fake.ops.clear();
        assert!(develop(&mut fake, FEATURE, true)?.promoted);
        assert_eq!(fake.ops, ["revalidate", "promote"]);
        Ok(())
    }

    #[test]
    fn conclusive_failure_delivers_real_run_url_but_never_promotes() -> Result<()> {
        let mut fake = Fake::new(Verdict::Failed);
        let report = develop(&mut fake, FEATURE, true)?;
        assert!(!report.passed() && !report.promoted);
        assert_eq!(report.run_url, fake.returned.run_url);
        assert_eq!(fake.ops.last(), Some(&"deliver"));
        fake.ops.clear();
        assert!(!develop(&mut fake, FEATURE, true)?.passed());
        assert!(fake.ops.is_empty());
        Ok(())
    }

    #[test]
    fn conditional_scope_requires_the_revalidated_hosted_pass_before_promotion() -> Result<()> {
        let rows =
            json!([{"criterion_id":"plan-1","required_check":"pandaemon_macos_rust_swift_v1"}]);
        let mut fake = Fake::new(Verdict::Passed);
        fake.dependencies(rows.clone());
        assert!(!develop(&mut fake, FEATURE, false)?.promoted);
        fake.ops.clear();
        fake.invalid_revalidation = true;
        assert!(develop(&mut fake, FEATURE, true).is_err());
        assert_eq!(fake.ops, ["revalidate"]);
        fake.ops.clear();
        fake.invalid_revalidation = false;
        assert!(develop(&mut fake, FEATURE, true)?.promoted);
        assert_eq!(fake.ops, ["revalidate", "promote"]);

        let mut fake = Fake::new(Verdict::Failed);
        fake.dependencies(rows.clone());
        assert!(!develop(&mut fake, FEATURE, true)?.promoted);
        assert!(!fake.ops.contains(&"promote"));

        let mut fake = Fake::new(Verdict::Passed);
        fake.dependencies(rows);
        fake.returned.commit = "c".repeat(40);
        assert!(develop(&mut fake, FEATURE, true).is_err());
        assert!(fake.persisted.is_none() && fake.delivered.is_none());
        assert!(!fake.ops.contains(&"promote"));
        Ok(())
    }

    #[test]
    fn conditional_scope_rejects_unknown_checks_before_hosted_work() {
        let mut fake = Fake::new(Verdict::Passed);
        fake.dependencies(json!([{"criterion_id":"plan-1","required_check":"anything_green"}]));
        assert!(
            develop(&mut fake, FEATURE, true)
                .unwrap_err()
                .to_string()
                .contains("invalid hosted CI dependency")
        );
        assert_eq!(fake.ops, ["preflight", "native"]);
    }

    #[test]
    fn wrong_scope_wrong_sha_and_uncertain_operations_stop_before_delivery() {
        let mut fake = Fake::new(Verdict::Passed);
        fake.other_dependency = true;
        assert!(develop(&mut fake, FEATURE, true).is_err());
        assert_eq!(fake.ops, ["preflight", "native"]);
        fake.other_dependency = false;
        fake.out_of_scope = true;
        assert!(develop(&mut fake, FEATURE, true).is_err());
        assert_eq!(fake.ops.last(), Some(&"claim"));
        fake.out_of_scope = false;
        fake.no_heartbeat = true;
        assert!(develop(&mut fake, FEATURE, true).is_err());
        assert_eq!(fake.ops.last(), Some(&"heartbeat"));
        fake.no_heartbeat = false;
        fake.uncertain_hosted = true;
        assert!(develop(&mut fake, FEATURE, true).is_err());
        assert_eq!(fake.ops.last(), Some(&"hosted"));
        fake.uncertain_hosted = false;
        fake.returned.commit = "c".repeat(40);
        assert!(develop(&mut fake, FEATURE, true).is_err());
        assert!(fake.persisted.is_none() && fake.delivered.is_none());
    }

    #[test]
    fn stale_authoritative_base_and_unresolved_scoped_work_never_start_native() {
        let mut fake = Fake::new(Verdict::Passed);
        fake.stale_base = true;
        assert!(develop(&mut fake, FEATURE, true).is_err());
        assert_eq!(fake.ops, ["preflight"]);
        fake.ops.clear();
        fake.stale_base = false;
        fake.marked_card = Some(INTEGRATION);
        assert!(develop(&mut fake, FEATURE, true).is_err());
        assert!(fake.ops.is_empty());
        fake.marked_card = Some(13); // unrelated feature
        assert!(develop(&mut fake, FEATURE, false).is_ok());
    }

    #[test]
    fn private_state_rejects_symlink_and_existing_receipt_is_immutable() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let actual = dir.path().join("actual");
        private_dir(&actual)?;
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(&actual, &alias)?;
        assert!(private_dir(&alias).is_err());
        let receipt = actual.join("receipt.json");
        write_private(&receipt, &"first")?;
        assert!(write_private(&receipt, &"replacement").is_err());
        assert_eq!(read_private::<String>(&receipt)?.as_deref(), Some("first"));
        let link = actual.join("link");
        std::os::unix::fs::symlink(receipt, &link)?;
        assert!(read_private::<String>(&link).is_err());
        Ok(())
    }
}
