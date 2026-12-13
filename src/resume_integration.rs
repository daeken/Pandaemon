//! Audit a retained native integration checkout; never apply a patch or promote.
use crate::{hosted, protocol::Request, runner::AuditChecks, runtime::scope};
use anyhow::{Context, Result, bail, ensure};
use panda_board::{Attempt, Card, Column, Dependency, Input, Product, Revision};
use panda_worker::Workspace;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
};

#[path = "resume_integration/implementation.rs"]
pub mod implementation;
#[cfg(test)]
mod tests;

const WORKER: &str = "panda-resume-integration";
pub(crate) const MARKER: &[u8] = b"execution may require reconciliation\n";

type BoardRequest<'a> = dyn FnMut(Request) -> Result<Value> + 'a;
type Audit<'a> = dyn FnMut(&Path, &str, Value, AuditChecks<'_>, &mut dyn FnMut() -> Result<()>) -> Result<Value>
    + 'a;

struct Target<'a> {
    home: &'a Path,
    repo: &'a Path,
    base: &'a str,
    commit: &'a str,
    card: i64,
    feature: i64,
}

pub(crate) fn full_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64)
        && oid
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn git(path: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new("git")
        .arg("--no-replace-objects")
        .arg("-C")
        .arg(path)
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .output()?;
    ensure!(
        output.status.success(),
        "retained workspace Git check failed ({})",
        args[0]
    );
    Ok(output.stdout)
}

fn git_line(path: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8(git(path, args)?)?
        .trim_end_matches('\n')
        .to_owned())
}

fn commit_tree(repo: &Path, oid: &str, parent: &str) -> Result<String> {
    ensure!(
        full_oid(oid) && oid != parent,
        "expected a distinct full commit SHA"
    );
    // Inspect the actual commit object; rev-list can hide a shallow parent.
    let raw = git(repo, &["cat-file", "-p", oid])?;
    let mut lines = raw.split(|&b| b == b'\n');
    let tree = lines
        .next()
        .and_then(|line| line.strip_prefix(b"tree "))
        .context("not a commit object")?;
    let parents: Vec<_> = lines
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.strip_prefix(b"parent "))
        .collect();
    ensure!(
        parents == [parent.as_bytes()],
        "commit does not have the selected base as its sole parent"
    );
    ensure!(
        git_line(repo, &["cat-file", "-t", oid])? == "commit",
        "object is not a commit"
    );
    Ok(std::str::from_utf8(tree)?.to_owned())
}

fn verify_clean_checkout(t: &Target<'_>, path: &Path, retained_ref: &str) -> Result<()> {
    ensure!(
        Path::new(&git_line(t.repo, &["rev-parse", "--show-toplevel"])?) == t.repo
            && Path::new(&git_line(path, &["rev-parse", "--show-toplevel"])?) == path,
        "expected distinct checkout roots"
    );
    let registered = git(t.repo, &["worktree", "list", "--porcelain", "-z"])?;
    let mut header = b"worktree ".to_vec();
    header.extend_from_slice(path.as_os_str().as_encoded_bytes());
    ensure!(
        registered
            .split(|&b| b == 0)
            .collect::<Vec<_>>()
            .windows(3)
            .any(|entry| entry[0] == header
                && entry[1] == format!("HEAD {}", t.commit).as_bytes()
                && entry[2] == b"detached"),
        "expected the registered detached checkout at the exact commit"
    );
    for (repo, revision, expected) in [
        (path, "HEAD", t.commit),
        (t.repo, retained_ref, t.commit),
        (t.repo, t.base, t.base),
    ] {
        ensure!(
            git_line(
                repo,
                &["rev-parse", "--verify", &format!("{revision}^{{commit}}")]
            )? == expected,
            "retained workspace, protective ref or base does not match the pinned commit"
        );
    }
    let git_dir = PathBuf::from(git_line(path, &["rev-parse", "--absolute-git-dir"])?);
    for state in [
        "CHERRY_PICK_HEAD",
        "MERGE_HEAD",
        "REVERT_HEAD",
        "REBASE_HEAD",
        "sequencer",
        "rebase-merge",
        "rebase-apply",
        "BISECT_START",
        "index.lock",
    ] {
        match fs::symlink_metadata(git_dir.join(state)) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
            Err(err) => return Err(err.into()),
            Ok(_) => bail!("retained checkout has an unresolved Git operation ({state})"),
        }
    }
    let tracked = git(path, &["ls-files", "-v", "-z"])?;
    ensure!(
        tracked
            .split(|&b| b == 0)
            .all(|line| line.is_empty() || line.starts_with(b"H "))
            && git(
                path,
                &[
                    "-c",
                    "core.fsmonitor=false",
                    "status",
                    "--porcelain=v1",
                    "--untracked-files=all",
                    "--ignored=matching",
                    "--ignore-submodules=none"
                ]
            )?
            .is_empty(),
        "retained workspace is not clean"
    );
    Ok(())
}

fn verify_workspace(
    t: &Target<'_>,
    path: &Path,
    retained_ref: &str,
    implementation: &str,
) -> Result<()> {
    verify_clean_checkout(t, path, retained_ref)?;
    let tree = commit_tree(t.repo, t.commit, t.base)?;
    ensure!(
        tree == commit_tree(t.repo, implementation, t.base)?
            && tree
                != git_line(
                    t.repo,
                    &["rev-parse", "--verify", &format!("{}^{{tree}}", t.base)]
                )?,
        "retained integration tree is not the exact nonempty implementation delta from base"
    );
    Ok(())
}

struct Pending {
    path: PathBuf,
    identity: (u64, u64),
    contents: Vec<u8>,
}

impl Pending {
    fn path(home: &Path, card: i64) -> Result<PathBuf> {
        let dir = home.join("runner-pending");
        ensure!(
            fs::symlink_metadata(&dir)?.is_dir() && dir.canonicalize()? == dir,
            "invalid pending marker directory"
        );
        Ok(dir.join(card.to_string()))
    }

    fn open(home: &Path, card: i64) -> Result<Self> {
        let path = Self::path(home, card)?;
        Self::with_contents(path, MARKER.to_vec())
    }

    fn with_contents(path: PathBuf, contents: Vec<u8>) -> Result<Self> {
        let identity = Self::identify(&path, &contents)?;
        Ok(Self {
            path,
            identity,
            contents,
        })
    }

    fn identify(path: &Path, contents: &[u8]) -> Result<(u64, u64)> {
        let meta =
            fs::symlink_metadata(path).context("expected the retained native runner marker")?;
        ensure!(
            meta.is_file() && meta.len() == contents.len() as u64 && fs::read(path)? == contents,
            "not a native runner pending marker"
        );
        Ok((meta.dev(), meta.ino()))
    }

    fn check(&self) -> Result<()> {
        ensure!(
            Self::identify(&self.path, &self.contents)? == self.identity,
            "pending marker changed"
        );
        Ok(())
    }

    fn archive(&self, t: &Target<'_>, generation: i64) -> Result<()> {
        self.check()?;
        let dir = t.home.join("runner-pending-archive");
        match fs::create_dir(&dir) {
            Ok(()) => File::open(t.home)?.sync_all()?,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(err) => return Err(err.into()),
        }
        ensure!(
            fs::symlink_metadata(&dir)?.is_dir() && dir.canonicalize()? == dir,
            "invalid marker archive directory"
        );
        let archived = dir.join(format!("{}-{}-{}", t.card, generation, t.commit));
        // Establish and sync the archive first. Never overwrite existing evidence.
        fs::hard_link(&self.path, archived)?;
        File::open(&dir)?.sync_all()?;
        self.check()?;
        fs::remove_file(&self.path)?;
        File::open(self.path.parent().context("missing marker directory")?)?.sync_all()?;
        Ok(())
    }
}

fn history(request: &mut BoardRequest<'_>, id: i64, required: &[&str]) -> Result<Value> {
    let value = request(Request::History { id })
        .map_err(|_| anyhow::anyhow!("board history unavailable for #{id}"))?;
    let limits = value["truncated"]
        .as_object()
        .context("history limits unavailable")?;
    ensure!(
        value["card"]["id"].as_i64() == Some(id)
            && required
                .iter()
                .all(|field| !limits.contains_key(*field) && value[*field].is_array()),
        "incomplete or mismatched board history for #{id}"
    );
    Ok(value)
}

fn scoped(card: &Value, parent: i64, kind: &str, key: &str) -> bool {
    card["parent_id"].as_i64() == Some(parent) && card["kind"] == kind && card["key"] == key
}

fn feature(t: &Target<'_>, request: &mut BoardRequest<'_>) -> Result<Value> {
    let root = history(request, 1, &[])?;
    let feature = history(request, t.feature, &[])?;
    let card = &feature["card"];
    ensure!(
        scoped(card, 1, "project", "feature")
            && card["feature"].is_object()
            && [card, &root["card"]].iter().all(|c| c["paused"] == false
                && matches!(
                    c["column"].as_str(),
                    Some("Backlog" | "Ready" | "InProgress")
                )),
        "expected an active original feature and project"
    );
    Ok(card["feature"].clone())
}

fn pins(products: &[Product]) -> Vec<(i64, i64)> {
    let mut pins: Vec<_> = products.iter().map(|p| (p.id, p.revision)).collect();
    pins.sort_unstable();
    pins
}

fn input_keys(inputs: &[Input]) -> Vec<(i64, i64)> {
    let mut pins: Vec<_> = inputs.iter().map(|p| (p.product_id, p.revision)).collect();
    pins.sort_unstable();
    pins
}

#[derive(Debug, PartialEq)]
struct Original {
    card: Card,
    job: Value,
    generation: i64,
    inputs: Vec<Product>,
    implementation: String,
    criteria: Value,
}

fn criteria(brief: &Value, plan: &Product) -> Result<Value> {
    let mut criteria = vec![json!({"id":"goal", "requirement":brief["title"].as_str()
        .filter(|s| !s.trim().is_empty()).context("missing original feature goal")?})];
    let plan: Value = serde_json::from_str(&plan.payload)?;
    for (prefix, checks) in [
        ("user", &brief["acceptance_checks"]),
        ("plan", &plan["acceptance_checks"]),
    ] {
        let checks = checks
            .as_array()
            .context("missing original acceptance checks")?;
        ensure!(
            checks.len() <= 16 && (prefix != "plan" || !checks.is_empty()),
            "invalid acceptance checks"
        );
        let mut seen = BTreeSet::new();
        for (index, check) in checks.iter().enumerate() {
            let check = check
                .as_str()
                .filter(|s| !s.trim().is_empty() && s.len() <= 1024 && seen.insert(s.trim()))
                .context("invalid original acceptance check")?;
            criteria.push(json!({"id": format!("{prefix}-{}", index + 1), "requirement":check}));
        }
    }
    Ok(Value::Array(criteria))
}

fn original(t: &Target<'_>, request: &mut BoardRequest<'_>) -> Result<Original> {
    let brief = feature(t, request)?;
    let history_value = history(
        request,
        t.card,
        &[
            "products",
            "attempts",
            "input_products",
            "dependencies",
            "revisions",
        ],
    )?;
    let c = &history_value["card"];
    ensure!(
        scoped(c, t.feature, "integration", "integrate")
            && c["output"] == "integrated-revision"
            && c["feature"] == brief
            && c["description"].is_string()
            && c["column"] == "Blocked"
            && c["paused"] == false
            && history_value["products"]
                .as_array()
                .is_some_and(Vec::is_empty),
        "expected a blocked integration of this original feature with no delivery"
    );
    let attempts: Vec<Attempt> = serde_json::from_value(history_value["attempts"].clone())?;
    let first = attempts.first().context("no original native attempt")?;
    let last = attempts.last().context("no interrupted attempt")?;
    let card: Card = serde_json::from_value(c.clone())?;
    let revisions: Vec<Revision> = serde_json::from_value(history_value["revisions"].clone())?;
    let blocked = revisions.last().context("no recorded interruption")?;
    ensure!(
        blocked.card == card
            && blocked.attribution.actor == last.worker
            && last.card_revision.checked_add(1) == Some(card.revision)
            && blocked
                .attribution
                .reason
                .as_deref()
                .is_some_and(
                    |reason| c["waiting"]["reason"] == reason && reason.contains("reconcil")
                ),
        "current block is not the recorded runner interruption; refusing to override it"
    );
    let expected = input_keys(&first.inputs);
    ensure!(
        first.worker == "terra-local"
            && first.generation == 1
            && attempts.iter().all(|a| a.ended
                && matches!(a.worker.as_str(), "terra-local" | WORKER)
                && input_keys(&a.inputs) == expected),
        "attempt is live, unconfirmed stopped, or was claimed with different inputs"
    );
    let input_products: Vec<Product> =
        serde_json::from_value(history_value["input_products"].clone())?;
    let inputs: Vec<_> = input_products
        .into_iter()
        .filter(|p| expected.contains(&(p.id, p.revision)))
        .collect();
    let deps: Vec<Dependency> = serde_json::from_value(history_value["dependencies"].clone())?;
    ensure!(
        pins(&inputs) == expected && inputs.len() == 4 && deps.len() == 4,
        "cannot establish the exact four original integration inputs"
    );
    let mut found = [false; 4];
    let mut implementation = None;
    let mut acceptance = None;
    for p in &inputs {
        let (slot, kind, key) = match p.name.as_str() {
            "implementation" => (0, "implementation", "implement"),
            "specification" => (1, "specification", "definition"),
            "revised-work" => (1, "revision", "revision"),
            "approved-specification" => (2, "review", "approval"),
            "work-graph" => (3, "planning", "feature-plan"),
            _ => bail!("unexpected original integration input"),
        };
        ensure!(
            !found[slot]
                && p.kind == kind
                && deps.contains(&Dependency::Delivery {
                    card_id: p.card_id,
                    name: p.name.clone()
                }),
            "ambiguous or mismatched original integration dependency"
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
        if slot == 0 {
            let payload: Value = serde_json::from_str(&p.payload)?;
            implementation = Some(
                payload["commit"]
                    .as_str()
                    .filter(|oid| full_oid(oid))
                    .context("implementation has no exact full commit SHA")?
                    .to_owned(),
            );
        }
        if slot == 3 {
            acceptance = Some(criteria(&brief, p)?);
        }
    }
    Ok(Original {
        card,
        job: json!({"key":c["key"], "kind":c["kind"], "feature":brief, "output":c["output"], "description":c["description"]}),
        generation: last
            .generation
            .checked_add(1)
            .context("integration attempt generation overflow")?,
        inputs,
        implementation: implementation.context("missing implementation input")?,
        criteria: acceptance.context("missing approved acceptance plan")?,
    })
}

fn validate_result(
    t: &Target<'_>,
    path: &Path,
    original: &Original,
    result: &Value,
    required_ci: &[String],
) -> Result<()> {
    ensure!(
        result["verdict"] == "delivered"
            && result["commit"] == t.commit
            && result.get(scope::AUDIT).is_none()
            && result.to_string().len() <= 65536
            && result["summary"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty() && s.len() <= 32768),
        "native audit returned an invalid result"
    );
    scope::validate_integration(&original.criteria, result, required_ci)?;
    scope::verify_git_evidence(path, t.commit, &result["scope_checks"])
}

fn agent(request: &mut BoardRequest<'_>, payload: Value) -> Result<Value> {
    // Do not echo remote errors from session-bearing requests.
    request(Request::Agent(payload)).map_err(|_| anyhow::anyhow!("recovery board operation failed"))
}

fn resume(
    t: &Target<'_>,
    required_ci: &[String],
    request: &mut BoardRequest<'_>,
    ready: &mut dyn FnMut() -> Result<Option<hosted::AuditEvidence>>,
    audit: &mut Audit<'_>,
) -> Result<Product> {
    let pending = Pending::open(t.home, t.card)?;
    Workspace::with_retained(
        &t.home.join("workspaces"),
        t.repo,
        t.card,
        t.base,
        |path, retained_ref| {
            let original = original(t, request)?;
            let mut seen = std::collections::HashSet::new();
            ensure!(
                required_ci.iter().all(|id| scope::safe_criterion_id(id)
                    && seen.insert(id)
                    && original
                        .criteria
                        .as_array()
                        .is_some_and(|criteria| criteria.iter().any(|c| c["id"] == id.as_str()))),
                "--require-hosted-ci must name distinct original criterion IDs"
            );
            verify_workspace(t, path, retained_ref, &original.implementation)?;
            pending.check()?;
            // Verify optional external evidence and provider readiness before
            // changing board state, and only after proving pre-reclaim identity.
            let evidence = ready()?;
            ensure!(
                self::original(t, request)? == original,
                "integration board evidence changed during audit preparation"
            );
            verify_workspace(t, path, retained_ref, &original.implementation)?;
            pending.check()?;
            let update = request(Request::Update {
                id: t.card,
                expected_revision: original.card.revision,
                title: None,
                pause: None,
                column: Some("backlog".into()),
                actor: WORKER.into(),
            })
            .map_err(|_| {
                anyhow::anyhow!(
                    "integration revision update failed or is uncertain; marker retained"
                )
            })?;
            let mut expected = original.card.clone();
            expected.revision = expected
                .revision
                .checked_add(1)
                .context("card revision overflow")?;
            expected.column = Column::Backlog;
            ensure!(
                serde_json::from_value::<Card>(update.clone())? == expected
                    && update["reasons"].as_array().is_some_and(Vec::is_empty),
                "unexpected or ineligible card after revision update; marker retained"
            );
            let claim = agent(request, json!({"op":"claim", "worker":WORKER, "card":t.card}))
            .context("claim outcome uncertain after revision update; no lease will be changed and marker retained")?;
            ensure!(
                !claim.is_null(),
                "integration claim lost after revision update (another worker may have claimed it); winning lease untouched and marker retained"
            );
            ensure!(
                serde_json::from_value::<Card>(claim["card"].clone())
                    .ok()
                    .as_ref()
                    == Some(&expected)
                    && claim["generation"].as_i64() == Some(original.generation),
                "unexpected integration assignment after revision update; no lease will be changed and marker retained"
            );
            let session = claim["session"]
                .as_str()
                .filter(|s| !s.is_empty())
                .context("missing integration session")?
                .to_owned();
            let attempt = (|| -> Result<Value> {
                let mut inputs: Vec<Product> = serde_json::from_value(claim["inputs"].clone())?;
                let mut expected_inputs = original.inputs.clone();
                inputs.sort_by_key(|p| p.id);
                expected_inputs.sort_by_key(|p| p.id);
                ensure!(
                    claim["job"] == original.job
                        && claim["feature_criteria"] == original.criteria
                        && inputs == expected_inputs,
                    "new lease differs from the original feature contract or exact pinned inputs"
                );
                let mut heartbeat = || {
                    let reply = agent(request, json!({"op":"heartbeat", "session":session}))?;
                    ensure!(
                        reply["expires_at"]
                            .as_i64()
                            .is_some_and(|expiry| expiry > 0),
                        "invalid integration heartbeat"
                    );
                    Ok(())
                };
                heartbeat()?;
                let result = audit(
                    path,
                    t.commit,
                    claim,
                    AuditChecks {
                        required_ci,
                        evidence: evidence.as_ref(),
                    },
                    &mut heartbeat,
                )?;
                heartbeat()?;
                verify_workspace(t, path, retained_ref, &original.implementation)?;
                pending.check()?;
                validate_result(t, path, &original, &result, required_ci)?;
                ensure!(
                    feature(t, request)? == original.job["feature"],
                    "original feature changed during integration audit"
                );
                Ok(result)
            })();
            let result = match attempt {
                Ok(result) => result,
                Err(err) => {
                    let reply = agent(
                        request,
                        json!({"op":"release", "session":session, "blocked":true,
                    "reason":"retained integration audit not delivered; reconcile pending marker"}),
                    );
                    if reply.is_err() {
                        return Err(err)
                            .context("audit not delivered; release uncertain and marker retained");
                    }
                    return Err(err).context("audit not delivered; marker retained");
                }
            };
            // From here on, an error may still have committed. Do not release,
            // retry the delivery, or move the pending marker on uncertainty.
            let reply = agent(
                request,
                json!({"op":"deliver", "session":session, "result":result}),
            )
            .context("integration delivery uncertain; inspect board history, marker retained")?;
            let receipt: Product = serde_json::from_value(reply)
                .context("invalid integration delivery receipt; marker retained")?;
            let mut expected_result = result;
            expected_result[scope::AUDIT] =
                json!({"version":1, "commit":t.commit, "criteria":original.criteria});
            ensure!(
                receipt.id > 0
                    && receipt.revision > 0
                    && receipt.card_id == t.card
                    && receipt.name == "integrated-revision"
                    && receipt.kind == "integration"
                    && receipt.creator == WORKER
                    && input_keys(&receipt.inputs) == pins(&original.inputs)
                    && serde_json::from_str::<Value>(&receipt.payload)
                        .ok()
                        .as_ref()
                        == Some(&expected_result),
                "integration delivery receipt does not confirm exact delivery; marker retained"
            );
            let delivered = history(request, t.card, &["products"])?;
            let products: Vec<Product> = serde_json::from_value(delivered["products"].clone())?;
            ensure!(
                scoped(&delivered["card"], t.feature, "integration", "integrate")
                    && delivered["card"]["column"] == "Done"
                    && products == [receipt.clone()],
                "board history does not confirm exact integration delivery; marker retained"
            );
            pending
                .archive(t, original.generation)
                .context("integration delivered but marker archival did not finish")?;
            Ok(receipt)
        },
    )
}

#[derive(Default)]
pub struct ResumeOptions<'a> {
    pub required_ci: &'a [String],
    pub evidence_run: Option<u64>,
}

/// Only complete the exact integration's board delivery. Pipeline verification,
/// candidate publication, promotion and deployment are separate operations.
pub fn run(
    home: &Path,
    repo: &Path,
    card: i64,
    feature: i64,
    base: &str,
    commit: &str,
    options: ResumeOptions<'_>,
) -> Result<Product> {
    ensure!(
        card > 1
            && feature > 1
            && feature != card
            && full_oid(base)
            && full_oid(commit)
            && base.len() == commit.len()
            && base != commit,
        "expected distinct integration and feature card IDs and exact full lowercase Git SHAs"
    );
    ensure!(
        !std::env::vars_os()
            .any(|(key, _)| key.as_os_str().as_encoded_bytes().starts_with(b"GIT_")),
        "unset ambient GIT_* variables before inspecting a retained integration"
    );
    let home = home.canonicalize().context("resolve Pandaemon home")?;
    let repo = repo
        .canonicalize()
        .context("resolve integration repository")?;
    let t = Target {
        home: &home,
        repo: &repo,
        base,
        commit,
        card,
        feature,
    };
    resume(
        &t,
        options.required_ci,
        &mut |req| crate::local::board(&home, req),
        &mut || {
            let evidence = options
                .evidence_run
                .map(|id| {
                    hosted::audit_evidence(t.base, t.commit, id).with_context(|| {
                        format!("diagnostic evidence run {id} not verified; marker retained")
                    })
                })
                .transpose()?;
            crate::auth::refresh(&home).map_err(|_| {
                anyhow::anyhow!("OpenAI unavailable; check Pandaemon Settings before resuming")
            })?;
            Ok(evidence)
        },
        &mut |path, commit, claim, checks, heartbeat| {
            crate::runner::audit_retained_integration(
                &home, path, t.base, commit, claim, heartbeat, checks,
            )
            .map_err(|e| {
                anyhow::anyhow!(
                    "native read-only integration audit failed: {}",
                    crate::runner::execution_diagnostic(&e)
                )
            })
        },
    )
}
