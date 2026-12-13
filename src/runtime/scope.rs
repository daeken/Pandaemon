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

/// Feedback safe to show to the next model turn or the operator: only
/// trusted wording and a 1-based row position, never submitted text or Git stderr.
#[derive(Debug)]
pub(crate) struct AuditRejection {
    problem: &'static str,
    row: Option<usize>,
}

impl AuditRejection {
    pub(crate) fn new(problem: &'static str) -> Self {
        Self { problem, row: None }
    }
    fn at(self, row: usize) -> Self {
        Self {
            row: Some(row + 1),
            ..self
        }
    }
}

impl std::fmt::Display for AuditRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(row) = self.row {
            write!(f, "scope_checks row {row}: ")?;
        }
        f.write_str(self.problem)
    }
}
impl std::error::Error for AuditRejection {}

fn sources(check: &Check) -> std::result::Result<[&SourceRef; 2], AuditRejection> {
    let behavior = check.behavior.as_ref().ok_or_else(|| {
        AuditRejection::new("missing behavior citation; provide path, line, and excerpt")
    })?;
    let verification = check.verification.as_ref().ok_or_else(|| {
        AuditRejection::new("missing verification citation; provide path, line, and excerpt")
    })?;
    if !behavior.valid() {
        return Err(AuditRejection::new(
            "invalid behavior citation; use a repository-relative path, a 1-based line, and a single-line excerpt (at most 512 bytes)",
        ));
    }
    if !verification.valid() {
        return Err(AuditRejection::new(
            "invalid verification citation; use a repository-relative path, a 1-based line, and a single-line excerpt (at most 512 bytes)",
        ));
    }
    if behavior.path == verification.path && behavior.line == verification.line {
        return Err(AuditRejection::new(
            "behavior and verification must cite distinct lines",
        ));
    }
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
    for (row, check) in parse_checks(checks)?.iter().enumerate() {
        let refs = sources(check).map_err(|err| err.at(row))?;
        for (slot, source) in refs.into_iter().enumerate() {
            let rejection = |behavior, verification| {
                AuditRejection::new(if slot == 0 { behavior } else { verification }).at(row)
            };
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
                if !size.status.success()
                    || std::str::from_utf8(&size.stdout)?.trim().parse::<usize>()? > 2 * 1024 * 1024
                {
                    return Err(rejection(
                        "behavior path does not resolve to an available bounded Git object",
                        "verification path does not resolve to an available bounded Git object",
                    )
                    .into());
                }
                let blob = git("blob")?;
                if !blob.status.success() {
                    return Err(rejection(
                        "behavior path must point to a committed file",
                        "verification path must point to a committed file",
                    )
                    .into());
                }
                let text = String::from_utf8(blob.stdout).map_err(|_| {
                    rejection(
                        "behavior path must point to a committed UTF-8 file",
                        "verification path must point to a committed UTF-8 file",
                    )
                })?;
                blobs.insert(source.path.clone(), text);
            }
            let line = blobs[&source.path]
                .lines()
                .nth(source.line - 1)
                .ok_or_else(|| {
                    rejection(
                        "behavior line does not exist in the committed file",
                        "verification line does not exist in the committed file",
                    )
                })?;
            if !line.contains(source.excerpt.trim()) {
                return Err(rejection(
                    "behavior excerpt is not exact text on the cited line",
                    "verification excerpt is not exact text on the cited line",
                )
                .into());
            }
        }
    }
    Ok(())
}

fn parse_checks(checks: &Value) -> Result<Vec<Check>> {
    let rows = checks
        .as_array()
        .ok_or_else(|| AuditRejection::new("missing or invalid scope_checks; return an array"))?;
    rows.iter().enumerate().map(|(row, check)| serde_json::from_value(check.clone()).map_err(|_| AuditRejection::new("invalid row shape; use id, status (covered or gap), evidence, and for covered rows in integration, behavior and verification objects with path, line (1-based integer), and excerpt").at(row).into())).collect()
}

pub(crate) fn validate_integration_coverage(criteria: &Value, checks: &Value) -> Result<bool> {
    let criteria: Vec<Criterion> =
        serde_json::from_value(criteria.clone()).context("invalid trusted integration criteria")?;
    check_coverage(&criteria, checks)
}

pub(super) fn check_coverage(criteria: &[Criterion], checks: &Value) -> Result<bool> {
    let checks = parse_checks(checks)?;
    let mut remaining: HashSet<_> = criteria.iter().map(|c| c.id.as_str()).collect();
    for (row, check) in checks.iter().enumerate() {
        if !remaining.remove(check.id.as_str()) {
            return Err(AuditRejection::new(
                "unexpected or repeated scope check ID; use one row per feature_criteria ID",
            )
            .at(row)
            .into());
        }
        if check.evidence.trim().is_empty() || check.evidence.len() > 2048 {
            return Err(
                AuditRejection::new("evidence must be nonempty and at most 2048 bytes")
                    .at(row)
                    .into(),
            );
        }
    }
    if !remaining.is_empty() {
        return Err(AuditRejection::new("scope checks must cover every original criterion; compare IDs against feature_criteria").into());
    }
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
