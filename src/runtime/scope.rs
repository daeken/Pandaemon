//! Machine-checkable shape and continuity of feature intent, not a semantic proof.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::{collections::HashMap, path::Path, process::Command};

pub const CREATE_OP: &str = "feature-guarded-v1";

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Criterion {
    id: String,
    requirement: String,
}

pub(super) fn validate_checks(checks: &[String], required: bool) -> Result<()> {
    ensure!(
        (!required || !checks.is_empty()) && checks.len() <= 16,
        "acceptance_checks must contain {} to 16 checks",
        usize::from(required)
    );
    let mut seen = HashSet::new();
    ensure!(
        checks
            .iter()
            .all(|s| !s.trim().is_empty() && s.len() <= 1024 && seen.insert(s.trim())),
        "acceptance checks must be distinct, nonempty and at most 1024 bytes each"
    );
    Ok(())
}

pub(super) fn planned_checks(result: &Value) -> Result<Vec<String>> {
    let checks = serde_json::from_value::<Vec<String>>(result["acceptance_checks"].clone())
        .context("feature plan requires acceptance_checks")?;
    validate_checks(&checks, true)?;
    Ok(checks)
}

pub(super) fn criteria(goal: &str, user: &[String], plan: &[String]) -> Vec<Criterion> {
    let mut criteria = vec![Criterion {
        id: "goal".into(),
        requirement: goal.into(),
    }];
    for (prefix, checks) in [("user", user), ("plan", plan)] {
        for (i, requirement) in checks.iter().enumerate() {
            criteria.push(Criterion {
                id: format!("{prefix}-{}", i + 1),
                requirement: requirement.clone(),
            });
        }
    }
    criteria
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Covered,
    Gap,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Check {
    id: String,
    status: Status,
    evidence: String,
    behavior: Option<SourceRef>,
    verification: Option<SourceRef>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SourceRef {
    path: String,
    line: usize,
    excerpt: String,
}

impl SourceRef {
    fn valid(&self) -> bool {
        self.path.len() <= 512
            && !self.path.contains(['\0', '\r', '\n'])
            && self
                .path
                .split('/')
                .all(|piece| !matches!(piece, "" | "." | ".."))
            && self.line > 0
            && !self.excerpt.trim().is_empty()
            && self.excerpt.len() <= 512
            && !self.excerpt.contains(['\r', '\n'])
    }
}

fn sources(check: &Check) -> Result<[&SourceRef; 2]> {
    let behavior = check
        .behavior
        .as_ref()
        .context("scope check needs a behavior source reference")?;
    let verification = check
        .verification
        .as_ref()
        .context("scope check needs a verification source reference")?;
    ensure!(
        behavior.valid()
            && verification.valid()
            && (behavior.path != verification.path || behavior.line != verification.line),
        "scope check needs distinct valid behavior and verification references"
    );
    Ok([behavior, verification])
}

pub(super) fn require_sources(checks: &Value) -> Result<()> {
    for check in serde_json::from_value::<Vec<Check>>(checks.clone())? {
        sources(&check)?;
    }
    Ok(())
}

// Verify citations against committed objects, never mutable worktree files.
pub(crate) fn verify_git_evidence(repo: &Path, commit: &str, checks: &Value) -> Result<()> {
    ensure!(
        matches!(commit.len(), 40 | 64) && commit.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid scope audit commit"
    );
    let mut blobs = HashMap::new();
    for check in serde_json::from_value::<Vec<Check>>(checks.clone())? {
        for source in sources(&check)? {
            if !blobs.contains_key(&source.path) {
                let object = format!("{commit}:{}", source.path);
                let git = |mode| {
                    Command::new("git")
                        .arg("--no-replace-objects")
                        .arg("-C")
                        .arg(repo)
                        .env("GIT_NO_LAZY_FETCH", "1")
                        .args(["cat-file", mode, &object])
                        .output()
                };
                let size = git("-s")?;
                ensure!(
                    size.status.success()
                        && std::str::from_utf8(&size.stdout)?.trim().parse::<usize>()?
                            <= 2 * 1024 * 1024,
                    "scope evidence is not an available bounded Git object"
                );
                let blob = git("blob")?;
                ensure!(
                    blob.status.success(),
                    "scope evidence must point to a committed file"
                );
                blobs.insert(source.path.clone(), String::from_utf8(blob.stdout)?);
            }
            ensure!(
                blobs[&source.path]
                    .lines()
                    .nth(source.line - 1)
                    .is_some_and(|line| line.contains(source.excerpt.trim())),
                "scope evidence excerpt does not match the cited line at the integration commit"
            );
        }
    }
    Ok(())
}

pub(super) fn check_coverage(criteria: &[Criterion], checks: &Value) -> Result<bool> {
    let checks: Vec<Check> =
        serde_json::from_value(checks.clone()).context("missing or invalid scope_checks")?;
    let mut remaining: HashSet<_> = criteria.iter().map(|c| c.id.as_str()).collect();
    for check in &checks {
        ensure!(
            remaining.remove(check.id.as_str()),
            "unexpected or repeated scope check: {}",
            check.id
        );
        ensure!(
            !check.evidence.trim().is_empty() && check.evidence.len() <= 2048,
            "scope check {} requires bounded evidence",
            check.id
        );
    }
    ensure!(
        remaining.is_empty(),
        "scope checks must cover every original criterion"
    );
    Ok(checks
        .iter()
        .all(|check| matches!(check.status, Status::Covered)))
}

// Only integration finish can stamp this field. The hosted controller checks
// it before using a target (including a previously delivered verification).
pub(crate) const AUDIT: &str = "feature_scope_audit";

pub(crate) fn require_audit(result: &Value, commit: &str) -> Result<()> {
    let audit = &result[AUDIT];
    let criteria: Vec<Criterion> = serde_json::from_value(audit["criteria"].clone())
        .context("integration has no feature scope audit; re-plan this feature")?;
    ensure!(
        audit["version"] == 1
            && audit["commit"] == commit
            && criteria
                .first()
                .is_some_and(|c| c.id == "goal" && !c.requirement.trim().is_empty())
            && criteria.iter().any(|c| c.id == "plan-1")
            && check_coverage(&criteria, &result["scope_checks"])?,
        "integration has no complete scope audit for the exact commit"
    );
    require_sources(&result["scope_checks"])
}
