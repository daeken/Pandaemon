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
/// trusted wording, canonical criterion IDs and row positions, never free-form
/// submitted text or Git stderr.
#[derive(Debug)]
pub(crate) struct AuditRejection {
    problem: &'static str,
    row: Option<usize>,
    ids: Vec<String>,
}

impl AuditRejection {
    pub(crate) fn new(problem: &'static str) -> Self {
        Self {
            problem,
            row: None,
            ids: Vec::new(),
        }
    }
    fn for_ids(mut self, ids: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        self.ids = ids
            .into_iter()
            .filter_map(|id| {
                let id = id.as_ref();
                safe_criterion_id(id).then(|| id.to_owned())
            })
            .collect();
        self.ids.sort();
        self.ids.dedup();
        self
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
        f.write_str(self.problem)?;
        if !self.ids.is_empty() {
            write!(f, " (criteria: {})", self.ids.join(", "))?;
        }
        Ok(())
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

fn check_rows(checks: &Value) -> Result<&[Value]> {
    checks.as_array().map(Vec::as_slice).ok_or_else(|| {
        AuditRejection::new("missing or invalid scope_checks; return an array").into()
    })
}

fn parse_check(row: usize, check: Value) -> Result<Check> {
    serde_json::from_value(check).map_err(|_| AuditRejection::new("invalid row shape; use id, status (covered or gap), evidence, and for covered rows in integration, behavior and verification objects with path, line (1-based integer), and excerpt").at(row).into())
}

fn parse_checks(checks: &Value) -> Result<Vec<Check>> {
    check_rows(checks)?
        .iter()
        .cloned()
        .enumerate()
        .map(|(row, check)| parse_check(row, check))
        .collect()
}

pub(crate) fn safe_criterion_id(id: &str) -> bool {
    id == "goal"
        || ["user-", "plan-"].into_iter().any(|prefix| {
            id.strip_prefix(prefix).is_some_and(|n| {
                matches!(
                    n,
                    "1" | "2"
                        | "3"
                        | "4"
                        | "5"
                        | "6"
                        | "7"
                        | "8"
                        | "9"
                        | "10"
                        | "11"
                        | "12"
                        | "13"
                        | "14"
                        | "15"
                        | "16"
                )
            })
        })
}

pub(crate) const HOSTED_DEPENDENCIES: &str = "hosted_ci_dependencies";

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct HostedDependency {
    criterion_id: String,
    pub(crate) required_check: crate::hosted::CheckProfile,
}

fn hosted_dependencies(criteria: &[Criterion], result: &Value) -> Result<Vec<HostedDependency>> {
    let Some(raw) = result.get(HOSTED_DEPENDENCIES) else {
        return Ok(Vec::new());
    };
    let rows = raw
        .as_array()
        .filter(|rows| rows.len() <= criteria.len())
        .ok_or_else(|| AuditRejection::new("hosted_ci_dependencies must be a bounded array"))?;
    let mut seen = HashSet::new();
    let mut dependencies = Vec::new();
    for row in rows {
        let dep: HostedDependency = serde_json::from_value(row.clone()).map_err(|_| {
            AuditRejection::new("invalid hosted CI dependency; use criterion_id and required_check: pandaemon_macos_rust_swift_v1")
        })?;
        if !safe_criterion_id(&dep.criterion_id)
            || !criteria.iter().any(|c| c.id == dep.criterion_id)
        {
            return Err(AuditRejection::new(
                "hosted CI dependency must refer to an original criterion ID",
            )
            .into());
        }
        if !seen.insert(dep.criterion_id.clone()) {
            return Err(AuditRejection::new("duplicate hosted CI dependency")
                .for_ids([&dep.criterion_id])
                .into());
        }
        dependencies.push(dep);
    }
    Ok(dependencies)
}

pub(crate) fn validate_integration(
    criteria: &Value,
    result: &Value,
    required_ids: &[String],
) -> Result<()> {
    let criteria: Vec<Criterion> = serde_json::from_value(criteria.clone())
        .map_err(|_| AuditRejection::new("invalid trusted integration criteria"))?;
    require_coverage(&criteria, &result["scope_checks"])?;
    require_bindings(&criteria, result, required_ids)
}

fn require_bindings(criteria: &[Criterion], result: &Value, required_ids: &[String]) -> Result<()> {
    let dependencies = hosted_dependencies(criteria, result)?;
    let missing: Vec<_> = required_ids
        .iter()
        .filter(|id| !dependencies.iter().any(|dep| dep.criterion_id == **id))
        .collect();
    if !missing.is_empty() {
        return Err(
            AuditRejection::new("missing explicitly required hosted CI dependency")
                .for_ids(missing)
                .into(),
        );
    }
    Ok(())
}

pub(super) fn check_coverage(criteria: &[Criterion], checks: &Value) -> Result<bool> {
    Ok(coverage_gaps(criteria, checks)?.is_empty())
}

#[derive(Debug, PartialEq, Eq)]
enum GapReason {
    MissingBehavior,
    MissingTest,
    UnverifiableScope,
    UnsupportedExecution,
}

impl GapReason {
    const ALL: [Self; 4] = [
        Self::MissingBehavior,
        Self::MissingTest,
        Self::UnverifiableScope,
        Self::UnsupportedExecution,
    ];

    fn diagnostic(&self) -> (&'static str, &'static str) {
        match self {
            Self::MissingBehavior => (
                "missing_behavior",
                "implement the missing requested behavior",
            ),
            Self::MissingTest => (
                "missing_test",
                "commit targeted verification of the requested outcome",
            ),
            Self::UnverifiableScope => (
                "unverifiable_scope",
                "clarify the outcome or identify direct committed evidence",
            ),
            Self::UnsupportedExecution => (
                "unsupported_execution",
                "arrange verification that meets the original execution requirement",
            ),
        }
    }
}

pub(crate) const GAP_REASON_INSTRUCTIONS: &str = "For every gap row (including goal), include exactly one gap_reason string: missing_behavior if requested behavior is absent or partial; missing_test if targeted committed verification is absent or insufficient; unverifiable_scope if you cannot determine the required outcome or establish coverage from available committed evidence; unsupported_execution if the required run is not established and the exact hosted profile cannot satisfy it. Pick the primary blocker for that exact criterion. Omit gap_reason on covered rows.";

/// Gap classifications are native-only and never reach a successful delivery.
/// The generic server and retained-result validators keep their existing schema.
pub(crate) fn validate_native_integration(
    criteria: &Value,
    result: &Value,
    required_ids: &[String],
) -> Result<()> {
    let criteria: Vec<Criterion> = serde_json::from_value(criteria.clone())
        .ok()
        .filter(|criteria: &Vec<Criterion>| criteria.iter().all(|c| safe_criterion_id(&c.id)))
        .ok_or_else(|| AuditRejection::new("invalid trusted integration criteria"))?;
    let rows = check_rows(&result["scope_checks"])?;
    let mut checks = Vec::new();
    let mut reasons = Vec::new();
    for (row, mut value) in rows.iter().cloned().enumerate() {
        let reason = value
            .as_object_mut()
            .and_then(|fields| fields.remove("gap_reason"));
        let check = parse_check(row, value)?;
        if matches!(check.status, Status::Gap) {
            let reason = reason
                .as_ref()
                .and_then(Value::as_str)
                .and_then(|code| {
                    GapReason::ALL
                        .into_iter()
                        .find(|reason| reason.diagnostic().0 == code)
                })
                .ok_or_else(|| AuditRejection::new(GAP_REASON_INSTRUCTIONS).at(row))?;
            reasons.push((check.id.clone(), reason));
        } else if reason.is_some() {
            return Err(AuditRejection::new("omit gap_reason on covered rows")
                .at(row)
                .into());
        }
        checks.push(check);
    }
    validate_coverage_rows(&criteria, &checks)?;
    if !reasons.is_empty() {
        reasons.sort_by(|(lhs, _), (rhs, _)| lhs.cmp(rhs));
        return Err(ScopeGaps {
            coverage: AuditRejection::new("reported unresolved coverage"),
            reasons,
        }
        .into());
    }
    require_bindings(&criteria, result, required_ids)
}

#[derive(Debug)]
pub(crate) struct ScopeGaps {
    coverage: AuditRejection,
    reasons: Vec<(String, GapReason)>,
}
impl std::fmt::Display for ScopeGaps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.coverage.fmt(f)?;
        // Group IDs so even all 33 canonical gaps fit in the release reason.
        for reason in GapReason::ALL {
            let ids: Vec<_> = self
                .reasons
                .iter()
                .filter_map(|(id, code)| (*code == reason).then_some(id.as_str()))
                .collect();
            if !ids.is_empty() {
                let (code, action) = reason.diagnostic();
                write!(f, "; {code} (criteria: {}): {action}", ids.join(", "))?;
            }
        }
        Ok(())
    }
}
impl std::error::Error for ScopeGaps {}

pub(super) fn require_coverage(criteria: &[Criterion], checks: &Value) -> Result<()> {
    let gaps = coverage_gaps(criteria, checks)?;
    if !gaps.is_empty() {
        return Err(ScopeGaps {
            coverage: AuditRejection::new("reported unresolved coverage").for_ids(gaps),
            reasons: Vec::new(),
        }
        .into());
    }
    Ok(())
}

fn coverage_gaps(criteria: &[Criterion], checks: &Value) -> Result<Vec<String>> {
    let checks = parse_checks(checks)?;
    validate_coverage_rows(criteria, &checks)?;
    Ok(checks
        .into_iter()
        .filter(|check| matches!(check.status, Status::Gap))
        .map(|check| check.id)
        .collect())
}

fn validate_coverage_rows(criteria: &[Criterion], checks: &[Check]) -> Result<()> {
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
        return Err(AuditRejection::new(
            "scope checks must cover every original criterion; missing IDs",
        )
        .for_ids(remaining)
        .into());
    }
    Ok(())
}

// Only integration finish can stamp this field. The hosted controller checks
// it before using a target (including a previously delivered verification).
pub(crate) const AUDIT: &str = "feature_scope_audit";

pub(crate) fn require_audit(result: &Value, commit: &str) -> Result<Vec<HostedDependency>> {
    let audit = &result[AUDIT];
    let criteria: Vec<Criterion> = serde_json::from_value(audit["criteria"].clone())
        .context("integration has no feature scope audit; re-plan this feature")?;
    ensure!(
        audit["version"] == 1
            && audit["commit"] == commit
            && criteria
                .first()
                .is_some_and(|c| c.id == "goal" && !c.requirement.trim().is_empty())
            && criteria.iter().any(|c| c.id == "plan-1"),
        "integration has no complete scope audit for the exact commit"
    );
    require_coverage(&criteria, &result["scope_checks"])?;
    require_sources(&result["scope_checks"])?;
    hosted_dependencies(&criteria, result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosted_bindings_reject_duplicate_foreign_and_self_reported_passes() {
        let criteria = serde_json::json!([{"id":"goal","requirement":"Outcome"},
            {"id":"plan-9","requirement":"Hosted pass"}]);
        let row = serde_json::json!({"criterion_id":"plan-9","required_check":"pandaemon_macos_rust_swift_v1"});
        let mut result = serde_json::json!({"scope_checks":[
            {"id":"goal","status":"covered","evidence":"Original behavior and test"},
            {"id":"plan-9","status":"covered","evidence":"Committed verification; run pending"}]});
        let required = ["plan-9".to_owned()];
        for bad in [
            serde_json::json!([row, row]),
            serde_json::json!([{"criterion_id":"plan-8","required_check":row["required_check"]}]),
            serde_json::json!([{"criterion_id":"plan-9","required_check":row["required_check"],"status":"passed"}]),
            serde_json::Value::Null,
        ] {
            result[HOSTED_DEPENDENCIES] = bad;
            assert!(validate_integration(&criteria, &result, &required).is_err());
        }
        result[HOSTED_DEPENDENCIES] = serde_json::json!([row]);
        validate_integration(&criteria, &result, &required).unwrap();
        result["scope_checks"][1]["status"] = serde_json::json!("gap");
        let err = validate_integration(&criteria, &result, &required).unwrap_err();
        assert!(err.is::<ScopeGaps>());
        assert_eq!(
            err.to_string(),
            "reported unresolved coverage (criteria: plan-9)"
        );
    }

    #[test]
    fn native_gap_codes_do_not_bypass_row_shape_or_exact_ids() {
        use serde_json::json;
        let criteria = json!([{"id":"goal","requirement":"Outcome"},
            {"id":"plan-1","requirement":"Focused verification"}]);
        let goal = json!({"id":"goal","status":"gap","evidence":"private-evidence","gap_reason":"missing_test"});
        let plan = json!({"id":"plan-1","status":"covered","evidence":"Inspected"});
        for (rows, problem) in [
            (json!([goal]), "missing IDs (criteria: plan-1)"),
            (json!([goal, goal, plan]), "unexpected or repeated"),
            (
                json!([goal, {"id":"plan-2","status":"covered","evidence":"Inspected"}]),
                "unexpected or repeated",
            ),
            (
                json!([goal, {"id":"plan-1","status":"covered","evidence":"Inspected","gap_reason":null}]),
                "omit gap_reason on covered",
            ),
            (
                json!([goal, {"id":"plan-1","status":"covered","evidence":""}]),
                "evidence must be nonempty",
            ),
        ] {
            let error = validate_native_integration(&criteria, &json!({"scope_checks":rows}), &[])
                .unwrap_err();
            assert!(error.is::<AuditRejection>());
            assert!(error.to_string().contains(problem));
            assert!(!error.to_string().contains("private-evidence"));
        }
        let mut malformed = goal.clone();
        malformed.as_object_mut().unwrap().remove("gap_reason");
        for code in [
            None,
            Some(Value::Null),
            Some(json!(["missing_test"])),
            Some(json!({"missing_test":null})),
            Some(json!("private-unknown-code")),
        ] {
            if let Some(code) = code {
                malformed["gap_reason"] = code;
            }
            let error = validate_native_integration(
                &criteria,
                &json!({"scope_checks":[malformed, plan]}),
                &[],
            )
            .unwrap_err();
            assert!(error.is::<AuditRejection>());
            assert!(!error.to_string().contains("private-"));
        }
        // No diagnostic-only fields are accepted on the original server schema.
        let result = json!({"scope_checks":[goal, plan]});
        assert!(
            validate_integration(&criteria, &result, &[])
                .unwrap_err()
                .is::<AuditRejection>()
        );
    }

    #[test]
    fn native_gap_diagnostic_preserves_all_ids_within_release_budget() {
        use serde_json::json;
        let checks = vec![String::from("criterion"); 16];
        let criteria = criteria("untrusted-goal", &checks, &checks);
        let codes = GapReason::ALL.map(|reason| reason.diagnostic().0);
        let rows: Vec<_> = criteria.iter().enumerate().rev().map(|(i, criterion)|
            json!({"id":criterion.id,"status":"gap","evidence":"private-evidence","gap_reason":codes[i % codes.len()]})).collect();
        let err = validate_native_integration(&json!(criteria), &json!({"scope_checks":rows}), &[])
            .unwrap_err();
        assert!(err.is::<ScopeGaps>());
        let reason = format!(
            "{}; reconcile retained execution state before retrying",
            crate::runner::execution_diagnostic(&err)
        );
        assert!(reason.len() <= 1024);
        for code in codes {
            let (_, group) = reason.split_once(&format!("{code} (criteria: ")).unwrap();
            let (ids, _) = group.split_once("): ").unwrap();
            let mut expected: Vec<_> = rows
                .iter()
                .filter(|row| row["gap_reason"] == code)
                .map(|row| row["id"].as_str().unwrap())
                .collect();
            expected.sort_unstable();
            assert_eq!(ids.split(", ").collect::<Vec<_>>(), expected);
        }
        assert!(!reason.contains("untrusted-goal"));
        assert!(!reason.contains("private-evidence"));
    }

    #[test]
    fn criterion_diagnostics_never_interpolate_free_form_content() {
        let criteria: Vec<Criterion> = serde_json::from_value(serde_json::json!([
            {"id":"plan-9","requirement":"sensitive criterion text"},
            {"id":"plan-1\nforged output","requirement":"sensitive criterion text"}
        ]))
        .unwrap();
        let err = require_coverage(&criteria, &serde_json::json!([])).unwrap_err();
        assert_eq!(
            err.to_string(),
            "scope checks must cover every original criterion; missing IDs (criteria: plan-9)"
        );
    }
}
