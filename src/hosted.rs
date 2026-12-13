//! Exact-commit verification on the approved GitHub-hosted macOS workflow.
//!
//! The caller owns a trusted, persistent journal directory. No candidate code
//! runs in this process. Only the controller's already authenticated `gh` is
//! used; never read credentials or use candidate logs/artifacts as evidence.

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    env, fmt, fs,
    io::{Read, Write},
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const REPO: &str = "daeken/Pandaemon";
const REPO_API: &str = "repos/daeken/Pandaemon";
const WORKFLOW_FILE: &str = "verify-integration.yml";
const WORKFLOW_PATH: &str = ".github/workflows/verify-integration.yml";
const WORKFLOW_NAME: &str = "Verify Pandaemon integration";
const WORKFLOW_BYTES: &[u8] = include_bytes!("../.github/workflows/verify-integration.yml");
const CANDIDATE_PREFIX: &str = "refs/heads/pandaemon/candidate/";
const DEADLINE: Duration = Duration::from_secs(45 * 60);
const CALL_TIMEOUT: Duration = Duration::from_secs(25);
const POLL: Duration = Duration::from_secs(10);
const MAX_JSON: u64 = 8 * 1024 * 1024;

/// Positive evidence from the pinned macOS 15 workflow only: the locked
/// Rust workspace (serial), Swift Mac client, and trusted receipt all passed.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CheckProfile {
    PandaemonMacosRustSwiftV1,
}

#[derive(Debug)]
pub struct HostedRequest<'a> {
    /// Controller-owned directory (outside all candidate worktrees), persisted
    /// across invocations. Use the same directory to resume this SHA.
    pub state_dir: &'a Path,
    pub integration_oid: &'a str,
    /// Full immutable ref: `refs/heads/pandaemon/candidate/<integration_oid>`.
    pub candidate_branch: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedReceipt {
    pub integration_oid: String,
    pub candidate_branch: String,
    pub correlation: String,
    pub run_id: u64,
    pub run_attempt: u64,
    /// Exact commit on trusted main from which GitHub loaded the workflow.
    pub workflow_sha: String,
}

impl HostedReceipt {
    pub fn url(&self) -> String {
        format!(
            "https://github.com/{REPO}/actions/runs/{}/attempts/{}",
            self.run_id, self.run_attempt
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostedError {
    InvalidRequest,
    State,
    Busy,
    Unavailable,
    UntrustedWorkflow,
    WorkflowHeadChanged,
    InvalidReceipt,
    TestFailed(HostedReceipt),
    RunUnsuccessful,
    TimedOut,
    Interrupted,
}

impl fmt::Display for HostedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidRequest => "invalid hosted verification candidate SHA or ref",
            Self::State => "cannot safely access hosted verification state",
            Self::Busy => "another controller owns this hosted verification",
            Self::Unavailable => "GitHub Actions controller API unavailable",
            Self::UntrustedWorkflow => "approved workflow is not active on trusted GitHub main",
            Self::WorkflowHeadChanged => "correlated GitHub Actions run loaded a different main SHA than the approved workflow snapshot",
            Self::InvalidReceipt => "GitHub Actions run does not match the trusted verification receipt",
            Self::TestFailed(_) => "matched GitHub Actions verification failed",
            Self::RunUnsuccessful => "matched GitHub Actions verification did not complete with a usable verdict",
            Self::TimedOut => "hosted verification deadline exceeded; dispatch was not retried",
            Self::Interrupted => "hosted verification interrupted by controller heartbeat",
        })
    }
}

impl std::error::Error for HostedError {}

type Result<T> = std::result::Result<T, HostedError>;

/// Dispatch at most once per journal, then discover/poll only. A failed or
/// lost dispatch response is indeterminate; even a crash between journaling
/// and sending the POST must not authorize another POST. Keep the journal.
/// Heartbeat errors suspend observation without losing the dispatch identity.
pub fn verify(
    request: &HostedRequest<'_>,
    heartbeat: impl FnMut() -> anyhow::Result<()>,
) -> Result<HostedReceipt> {
    run(request, &mut Gh, heartbeat)
}

/// For a promotion retry, independently recheck the exact delivered pass.
/// Requires an existing terminal successful journal and checks GitHub's run
/// and attempt-specific jobs again. Never creates state or dispatches a run.
pub(crate) fn revalidate(
    request: &HostedRequest<'_>,
    receipt: &HostedReceipt,
    heartbeat: impl FnMut() -> anyhow::Result<()>,
) -> Result<CheckProfile> {
    revalidate_with(request, receipt, &mut Gh, heartbeat)?;
    Ok(CheckProfile::PandaemonMacosRustSwiftV1)
}

fn revalidate_with(
    request: &HostedRequest<'_>,
    receipt: &HostedReceipt,
    api: &mut impl Api,
    mut heartbeat: impl FnMut() -> anyhow::Result<()>,
) -> Result<()> {
    let path = journal_path(request)?;
    let journal = load(&path, request)?.ok_or(HostedError::State)?;
    if !matches!(journal.outcome, Some(Outcome::Passed)) || journal.receipt()? != *receipt {
        return Err(HostedError::InvalidReceipt);
    }
    let mut budget = Budget {
        until: Instant::now() + CALL_TIMEOUT * 2 + Duration::from_secs(1),
        heartbeat: &mut heartbeat,
        last: None,
    };
    let run = authenticated_run(api, &mut budget, &journal, receipt.run_id)?;
    if run.head_sha != journal.workflow_sha {
        return Err(HostedError::WorkflowHeadChanged);
    }
    if run.status != "completed" || run.conclusion.as_deref() != Some("success") {
        return Err(HostedError::InvalidReceipt);
    }
    check_jobs(api, &mut budget, &journal, receipt.run_id)?;
    budget.pulse()
}

/// Prompt-only facts. Deliberately not a HostedReceipt and not serializable.
#[derive(Debug)]
pub(crate) struct AuditEvidence {
    integration_oid: String,
    run_id: u64,
}

impl AuditEvidence {
    pub(crate) fn prompt_facts(&self) -> String {
        format!(
            "\nController-verified diagnostic test facts (read-only GitHub metadata): run {}, attempt 1, passed the pinned macOS 15 workflow for exact candidate {}. The locked serial Rust workspace suite (`cargo test --locked --workspace -- --test-threads=1`) and Swift Mac client suite (`swift test --package-path mac`) passed. These facts establish only those executions, not which acceptance criteria they exercise. Inspect committed behavior and targeted verification independently; report any gaps. Do not claim additional tests ran. Any required hosted_ci_dependencies binding still applies: execution for the develop pipeline is pending; this diagnostic run cannot satisfy it.",
            self.run_id, self.integration_oid,
        )
    }
}

/// Observe an explicitly selected diagnostic run. Never dispatch, create a
/// journal, or return anything that can be adopted as a pipeline receipt.
pub(crate) fn audit_evidence(base: &str, oid: &str, run_id: u64) -> Result<AuditEvidence> {
    audit_evidence_with(base, oid, run_id, &mut Gh)
}

fn audit_evidence_with(
    base: &str,
    oid: &str,
    run_id: u64,
    api: &mut impl Api,
) -> Result<AuditEvidence> {
    if run_id == 0 || !hex_string(base, 40) || !hex_string(oid, 40) || base == oid {
        return Err(HostedError::InvalidRequest);
    }
    let mut budget = Budget {
        until: Instant::now() + CALL_TIMEOUT * 6 + Duration::from_secs(1),
        heartbeat: &mut || Ok(()),
        last: None,
    };
    check_repo(api, &mut budget)?;
    check_workflow_bytes(api, &mut budget, base)?;
    let workflow_id = active_workflow_id(api, &mut budget)?;
    let run = read_run(api, &mut budget, workflow_id, run_id)?;
    require_success_on_base(&run, base)?;
    let correlation = run
        .display_title
        .strip_prefix(&format!("Verify {oid} "))
        .filter(|value| hex_string(value, 32))
        .ok_or(HostedError::InvalidReceipt)?;
    let candidate_branch = format!("{CANDIDATE_PREFIX}{oid}");
    validate_jobs(
        fetch_jobs(api, &mut budget, run_id)?,
        &Verification {
            integration_oid: oid,
            workflow_sha: base,
            correlation,
            candidate_branch: &candidate_branch,
        },
        run_id,
        false,
    )?;
    // The jobs endpoint is attempt-specific. Check the current run again so
    // a rerun observed while reading jobs cannot make attempt 1 look current.
    let current = read_run(api, &mut budget, workflow_id, run_id)?;
    require_success_on_base(&current, base)?;
    if current.display_title != run.display_title {
        return Err(HostedError::InvalidReceipt);
    }
    budget.pulse()?;
    Ok(AuditEvidence {
        integration_oid: oid.to_owned(),
        run_id,
    })
}

fn require_success_on_base(run: &Run, base: &str) -> Result<()> {
    if run.head_sha != base {
        return Err(HostedError::WorkflowHeadChanged);
    }
    if run.status != "completed" || run.conclusion.as_deref() != Some("success") {
        return Err(HostedError::RunUnsuccessful);
    }
    Ok(())
}

struct Verification<'a> {
    integration_oid: &'a str,
    workflow_sha: &'a str,
    correlation: &'a str,
    candidate_branch: &'a str,
}

#[derive(Debug, Serialize, Deserialize)]
struct Journal {
    integration_oid: String,
    candidate_branch: String,
    correlation: String,
    workflow_sha: String,
    workflow_id: u64,
    expires: u64,
    run_id: Option<u64>,
    observed_workflow_sha: Option<String>,
    outcome: Option<Outcome>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum Outcome {
    Passed,
    Failed,
    RunUnsuccessful,
    Invalid,
    WorkflowHeadChanged,
    Expired,
}

impl Journal {
    fn verification(&self) -> Verification<'_> {
        Verification {
            integration_oid: &self.integration_oid,
            workflow_sha: &self.workflow_sha,
            correlation: &self.correlation,
            candidate_branch: &self.candidate_branch,
        }
    }

    fn receipt(&self) -> Result<HostedReceipt> {
        Ok(HostedReceipt {
            integration_oid: self.integration_oid.clone(),
            candidate_branch: self.candidate_branch.clone(),
            correlation: self.correlation.clone(),
            workflow_sha: self.workflow_sha.clone(),
            run_id: self.run_id.ok_or(HostedError::State)?,
            run_attempt: 1,
        })
    }

    fn title(&self) -> String {
        format!("Verify {} {}", self.integration_oid, self.correlation)
    }
}

fn hex_string(text: &str, len: usize) -> bool {
    text.len() == len
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn journal_path(request: &HostedRequest<'_>) -> Result<std::path::PathBuf> {
    if !hex_string(request.integration_oid, 40)
        || request.candidate_branch.strip_prefix(CANDIDATE_PREFIX) != Some(request.integration_oid)
    {
        return Err(HostedError::InvalidRequest);
    }
    Ok(request
        .state_dir
        .join(format!("{}.json", request.integration_oid)))
}

fn load(path: &Path, request: &HostedRequest<'_>) -> Result<Option<Journal>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(HostedError::State),
    };
    let mut bytes = Vec::new();
    file.take(8193)
        .read_to_end(&mut bytes)
        .map_err(|_| HostedError::State)?;
    if bytes.len() > 8192 {
        return Err(HostedError::State);
    }
    let journal: Journal = serde_json::from_slice(&bytes).map_err(|_| HostedError::State)?;
    if journal.integration_oid != request.integration_oid
        || journal.candidate_branch != request.candidate_branch
        || !hex_string(&journal.workflow_sha, 40)
        || !hex_string(&journal.correlation, 32)
        || journal.workflow_id == 0
        || journal.run_id == Some(0)
    {
        return Err(HostedError::State);
    }
    Ok(Some(journal))
}

struct JournalLock(fs::File);

impl JournalLock {
    fn acquire(request: &HostedRequest<'_>) -> Result<Self> {
        let state_io = |_| HostedError::State;
        fs::create_dir_all(request.state_dir).map_err(state_io)?;
        let file = fs::File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(
                request
                    .state_dir
                    .join(format!("{}.lock", request.integration_oid)),
            )
            .map_err(state_io)?;
        match file.try_lock() {
            Ok(()) => Ok(Self(file)),
            Err(fs::TryLockError::WouldBlock) => Err(HostedError::Busy),
            Err(_) => Err(HostedError::State),
        }
    }
}

impl Drop for JournalLock {
    fn drop(&mut self) {
        // On macOS a forked child can retain the open file description until
        // exec, even with close-on-exec set. Unlock after the journal work
        // is done but before closing our descriptor, rather than relying on
        // the last reference to close.
        let _ = self.0.unlock();
    }
}

fn run(
    request: &HostedRequest<'_>,
    api: &mut impl Api,
    mut heartbeat: impl FnMut() -> anyhow::Result<()>,
) -> Result<HostedReceipt> {
    let path = journal_path(request)?;
    let _lock = JournalLock::acquire(request)?;
    let now = api.now()?;
    let mut budget = Budget {
        until: Instant::now() + DEADLINE,
        heartbeat: &mut heartbeat,
        last: None,
    };
    let mut journal = match load(&path, request)? {
        Some(journal) => journal,
        None => {
            let (workflow_id, workflow_sha) = preflight(api, &mut budget)?;
            let mut nonce = [0; 16];
            ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut nonce)
                .map_err(|_| HostedError::Unavailable)?;
            let journal = Journal {
                integration_oid: request.integration_oid.into(),
                candidate_branch: request.candidate_branch.into(),
                correlation: hex::encode(nonce),
                workflow_sha,
                workflow_id,
                expires: now + DEADLINE.as_secs(),
                run_id: None,
                observed_workflow_sha: None,
                outcome: None,
            };
            // This record is a dispatch intent, not proof that POST succeeded.
            // After it exists no observer (even after a crash) may redispatch.
            budget.pulse()?;
            save(&path, &journal)?;
            let target = format!("{REPO_API}/actions/workflows/{WORKFLOW_FILE}/dispatches");
            match api.call(&target, Some(&journal), &mut budget) {
                Ok(_) | Err(HostedError::Unavailable) => {}
                Err(e) => return Err(e),
            }
            journal
        }
    };
    if let Some(outcome) = journal.outcome {
        return match outcome {
            Outcome::Passed => journal.receipt(),
            Outcome::Failed => Err(HostedError::TestFailed(journal.receipt()?)),
            Outcome::RunUnsuccessful => Err(HostedError::RunUnsuccessful),
            Outcome::Invalid => Err(HostedError::InvalidReceipt),
            Outcome::WorkflowHeadChanged => Err(HostedError::WorkflowHeadChanged),
            Outcome::Expired => Err(HostedError::TimedOut),
        };
    }
    let remaining = journal.expires.saturating_sub(api.now()?);
    budget.until = budget
        .until
        .min(Instant::now() + Duration::from_secs(remaining.min(DEADLINE.as_secs())));
    let result = observe(api, &mut budget, &path, &mut journal);
    journal.outcome = match &result {
        Ok(_) => Some(Outcome::Passed),
        Err(HostedError::TestFailed(_)) => Some(Outcome::Failed),
        Err(HostedError::RunUnsuccessful) => Some(Outcome::RunUnsuccessful),
        Err(HostedError::InvalidReceipt) => Some(Outcome::Invalid),
        Err(HostedError::WorkflowHeadChanged) => Some(Outcome::WorkflowHeadChanged),
        Err(HostedError::TimedOut) => Some(Outcome::Expired),
        _ => None,
    };
    if journal.outcome.is_some() {
        save(&path, &journal)?;
    }
    result
}

fn save(path: &Path, journal: &Journal) -> Result<()> {
    let state_io = |_| HostedError::State;
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(state_io)?;
    serde_json::to_writer(&mut temp, journal).map_err(|_| HostedError::State)?;
    temp.flush().map_err(state_io)?;
    temp.as_file().sync_all().map_err(state_io)?;
    temp.persist(path).map_err(|_| HostedError::State)?;
    fs::File::open(dir)
        .and_then(|f| f.sync_all())
        .map_err(state_io)
}

struct Budget<'a> {
    until: Instant,
    heartbeat: &'a mut dyn FnMut() -> anyhow::Result<()>,
    last: Option<Instant>,
}

impl Budget<'_> {
    fn pulse(&mut self) -> Result<()> {
        let now = Instant::now();
        if now >= self.until {
            return Err(HostedError::TimedOut);
        }
        if self
            .last
            .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(1))
        {
            (self.heartbeat)().map_err(|_| HostedError::Interrupted)?;
            self.last = Some(now);
        }
        Ok(())
    }
}

trait Api {
    fn now(&self) -> Result<u64>;
    fn wait(&mut self, budget: &mut Budget<'_>) -> Result<()>;
    fn call(
        &mut self,
        target: &str,
        dispatch: Option<&Journal>,
        budget: &mut Budget<'_>,
    ) -> Result<Vec<u8>>;
}

fn get<T: DeserializeOwned>(
    api: &mut impl Api,
    target: &str,
    budget: &mut Budget<'_>,
    malformed: HostedError,
) -> Result<T> {
    let bytes = api.call(target, None, budget)?;
    serde_json::from_slice(&bytes).map_err(|_| malformed)
}

#[derive(Deserialize)]
struct Repo {
    full_name: String,
    private: bool,
}

#[derive(Deserialize)]
struct Reference {
    #[serde(rename = "ref")]
    name: String,
    object: CommitObject,
}

#[derive(Deserialize)]
struct CommitObject {
    sha: String,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct Content {
    path: String,
    encoding: String,
    content: String,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct Workflow {
    id: u64,
    path: String,
    name: String,
    state: String,
}

fn get_main(api: &mut impl Api, budget: &mut Budget<'_>) -> Result<String> {
    let main: Reference = get(
        api,
        &format!("{REPO_API}/git/ref/heads/main"),
        budget,
        HostedError::UntrustedWorkflow,
    )?;
    if main.name != "refs/heads/main"
        || main.object.kind != "commit"
        || !hex_string(&main.object.sha, 40)
    {
        return Err(HostedError::UntrustedWorkflow);
    }
    Ok(main.object.sha)
}

fn check_repo(api: &mut impl Api, budget: &mut Budget<'_>) -> Result<()> {
    const ERROR: HostedError = HostedError::UntrustedWorkflow;
    let repo: Repo = get(api, REPO_API, budget, ERROR)?;
    if repo.full_name != REPO || repo.private {
        return Err(ERROR);
    }
    Ok(())
}

fn check_workflow_bytes(api: &mut impl Api, budget: &mut Budget<'_>, sha: &str) -> Result<()> {
    const ERROR: HostedError = HostedError::UntrustedWorkflow;
    let content: Content = get(
        api,
        &format!("{REPO_API}/contents/{WORKFLOW_PATH}?ref={sha}"),
        budget,
        ERROR,
    )?;
    if content.path != WORKFLOW_PATH || content.kind != "file" || content.encoding != "base64" {
        return Err(ERROR);
    }
    let compact: String = content.content.lines().collect();
    let bytes = STANDARD.decode(compact).map_err(|_| ERROR)?;
    if bytes != WORKFLOW_BYTES {
        return Err(ERROR);
    }
    Ok(())
}

fn active_workflow_id(api: &mut impl Api, budget: &mut Budget<'_>) -> Result<u64> {
    const ERROR: HostedError = HostedError::UntrustedWorkflow;
    let workflow: Workflow = get(
        api,
        &format!("{REPO_API}/actions/workflows/{WORKFLOW_FILE}"),
        budget,
        ERROR,
    )?;
    if workflow.id == 0
        || workflow.path != WORKFLOW_PATH
        || workflow.name != WORKFLOW_NAME
        || workflow.state != "active"
    {
        return Err(ERROR);
    }
    Ok(workflow.id)
}

fn preflight(api: &mut impl Api, budget: &mut Budget<'_>) -> Result<(u64, String)> {
    check_repo(api, budget)?;
    let main = get_main(api, budget)?;
    check_workflow_bytes(api, budget, &main)?;
    let workflow_id = active_workflow_id(api, budget)?;
    // workflow_dispatch only accepts a branch/tag name. Refuse a known move
    // before dispatch, and require the same validated head SHA in the receipt
    // to catch a race after this check.
    if get_main(api, budget)? != main {
        return Err(HostedError::UntrustedWorkflow);
    }
    Ok((workflow_id, main))
}

#[derive(Deserialize)]
struct Runs {
    workflow_runs: Vec<ListedRun>,
}

#[derive(Deserialize)]
struct ListedRun {
    id: u64,
    display_title: String,
}

#[derive(Deserialize)]
struct Run {
    id: u64,
    workflow_id: u64,
    repository: Repo,
    head_repository: Repo,
    path: String,
    event: String,
    head_branch: String,
    head_sha: String,
    display_title: String,
    run_attempt: u64,
    status: String,
    conclusion: Option<String>,
}

#[derive(Deserialize)]
struct Jobs {
    total_count: usize,
    jobs: Vec<Job>,
}

#[derive(Deserialize)]
struct Job {
    id: u64,
    run_id: u64,
    run_attempt: u64,
    name: String,
    head_sha: String,
    status: String,
    conclusion: Option<String>,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
struct Step {
    name: String,
    status: String,
    conclusion: Option<String>,
}

fn observe(
    api: &mut impl Api,
    budget: &mut Budget<'_>,
    path: &Path,
    journal: &mut Journal,
) -> Result<HostedReceipt> {
    loop {
        budget.pulse()?;
        if api.now()? >= journal.expires {
            return Err(HostedError::TimedOut);
        }
        match observe_once(api, budget, path, journal) {
            Ok(Some(receipt)) => {
                budget.pulse()?;
                if api.now()? >= journal.expires {
                    return Err(HostedError::TimedOut);
                }
                return Ok(receipt);
            }
            Ok(None) | Err(HostedError::Unavailable) => api.wait(budget)?,
            Err(e) => return Err(e),
        }
    }
}

fn observe_once(
    api: &mut impl Api,
    budget: &mut Budget<'_>,
    path: &Path,
    journal: &mut Journal,
) -> Result<Option<HostedReceipt>> {
    let id = match journal.run_id {
        Some(id) => id,
        None => {
            let Some(id) = discover(api, budget, journal)? else {
                return Ok(None);
            };
            id
        }
    };
    let run = authenticated_run(api, budget, journal, id)?;
    if run.head_sha != journal.workflow_sha {
        // Store the correlated run and both workflow SHAs together with the
        // terminal reason. Neither SHA is substituted for the candidate SHA.
        journal.run_id = Some(id);
        journal.observed_workflow_sha = Some(run.head_sha);
        return Err(HostedError::WorkflowHeadChanged);
    }
    if journal.run_id.is_none() {
        journal.run_id = Some(id);
        save(path, journal)?;
    }
    if run.status != "completed" {
        return Ok(None);
    }
    match run.conclusion.as_deref() {
        Some("success") => {
            check_jobs(api, budget, journal, id)?;
            Ok(Some(journal.receipt()?))
        }
        Some("failure") => {
            validate_jobs(
                fetch_jobs(api, budget, id)?,
                &journal.verification(),
                id,
                true,
            )?;
            Err(HostedError::TestFailed(journal.receipt()?))
        }
        Some(
            "cancelled" | "timed_out" | "action_required" | "neutral" | "skipped" | "stale"
            | "startup_failure",
        ) => Err(HostedError::RunUnsuccessful),
        _ => Err(HostedError::InvalidReceipt),
    }
}

fn authenticated_run(
    api: &mut impl Api,
    budget: &mut Budget<'_>,
    journal: &Journal,
    id: u64,
) -> Result<Run> {
    let run = read_run(api, budget, journal.workflow_id, id)?;
    if run.display_title != journal.title() {
        return Err(HostedError::InvalidReceipt);
    }
    Ok(run)
}

fn read_run(api: &mut impl Api, budget: &mut Budget<'_>, workflow_id: u64, id: u64) -> Result<Run> {
    let error = HostedError::InvalidReceipt;
    let endpoint = format!("{REPO_API}/actions/runs/{id}");
    let run: Run = get(api, &endpoint, budget, error.clone())?;
    if run.id != id
        || run.id == 0
        || run.workflow_id != workflow_id
        || run.repository.full_name != REPO
        || run.repository.private
        || run.head_repository.full_name != REPO
        || run.head_repository.private
        || !matches!(
            run.path.as_str(),
            WORKFLOW_PATH
                | ".github/workflows/verify-integration.yml@main"
                | ".github/workflows/verify-integration.yml@refs/heads/main"
        )
        || run.event != "workflow_dispatch"
        || run.head_branch != "main"
        || !hex_string(&run.head_sha, 40)
        || run.run_attempt != 1
    {
        return Err(error);
    }
    Ok(run)
}

fn fetch_jobs(api: &mut impl Api, budget: &mut Budget<'_>, id: u64) -> Result<Jobs> {
    get(
        api,
        &format!("{REPO_API}/actions/runs/{id}/attempts/1/jobs?per_page=100"),
        budget,
        HostedError::InvalidReceipt,
    )
}

fn check_jobs(
    api: &mut impl Api,
    budget: &mut Budget<'_>,
    journal: &Journal,
    id: u64,
) -> Result<()> {
    validate_jobs(
        fetch_jobs(api, budget, id)?,
        &journal.verification(),
        id,
        false,
    )
}

fn discovery_start(journal: &Journal) -> Result<String> {
    // Filter old runs out of GitHub's 1000-result search window. Include an
    // extra day so modest clock skew cannot hide this dispatch.
    let since = journal.expires.saturating_sub(DEADLINE.as_secs() + 86_400);
    let timestamp = libc::time_t::try_from(since).map_err(|_| HostedError::State)?;
    let mut utc = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: both pointers are valid; gmtime_r initializes utc on success.
    let utc = unsafe {
        if libc::gmtime_r(&timestamp, utc.as_mut_ptr()).is_null() {
            return Err(HostedError::State);
        }
        utc.assume_init()
    };
    Ok(format!(
        "{:04}-{:02}-{:02}",
        i64::from(utc.tm_year) + 1900,
        utc.tm_mon + 1,
        utc.tm_mday
    ))
}

fn discover(api: &mut impl Api, budget: &mut Budget<'_>, journal: &Journal) -> Result<Option<u64>> {
    // The random run title is the dispatch key; never pick the latest run or
    // match solely on the workflow execution SHA (which is main, not the candidate).
    let title = journal.title();
    let mut found = None;
    let since = discovery_start(journal)?;
    for page in 1..=10 {
        let target = format!(
            "{REPO_API}/actions/workflows/{}/runs?event=workflow_dispatch&branch=main&created=%3E%3D{since}&per_page=100&page={page}",
            journal.workflow_id
        );
        let runs: Runs = get(api, &target, budget, HostedError::InvalidReceipt)?;
        let len = runs.workflow_runs.len();
        for run in runs.workflow_runs {
            if run.display_title == title
                && (run.id == 0
                    || found
                        .replace(run.id)
                        .is_some_and(|previous| previous != run.id))
            {
                return Err(HostedError::InvalidReceipt);
            }
        }
        if len < 100 {
            return Ok(found);
        }
    }
    // GitHub caps searches at 1000 results. Do not use a truncated listing to
    // assert uniqueness; a bounded stall expires instead of guessing.
    Ok(None)
}

fn validate_jobs(jobs: Jobs, verification: &Verification<'_>, id: u64, failed: bool) -> Result<()> {
    let error = HostedError::InvalidReceipt;
    if jobs.total_count != jobs.jobs.len() || !matches!(jobs.total_count, 2 | 3) {
        return Err(error);
    }
    let receipt_name = format!(
        "Receipt {} {}",
        verification.integration_oid, verification.correlation
    );
    let receipt_step = format!(
        "Confirm trusted verification completed for {}",
        verification.candidate_branch
    );
    let mut ids = std::collections::HashSet::new();
    let mut suites = std::collections::HashSet::new();
    let mut failed_step = false;
    for job in &jobs.jobs {
        if job.id == 0
            || !ids.insert(job.id)
            || !suites.insert(job.name.as_str())
            || job.run_id != id
            || job.run_attempt != 1
            || job.head_sha != verification.workflow_sha
            || job.status != "completed"
        {
            return Err(error);
        }
        let step_concluded = |name, conclusion| {
            let mut steps = job.steps.iter().filter(|step| step.name == name);
            steps.next().is_some_and(|step| {
                step.status == "completed" && step.conclusion.as_deref() == Some(conclusion)
            }) && steps.next().is_none()
        };
        match job.name.as_str() {
            "Verify Rust" | "Verify Swift" => {
                let command = if job.name == "Verify Rust" {
                    "Rust workspace including process and recovery tests"
                } else {
                    "Mac client"
                };
                if !step_concluded("Fetch exact public revision without credentials", "success") {
                    return Err(if failed {
                        HostedError::RunUnsuccessful
                    } else {
                        error
                    });
                }
                if failed
                    && job.conclusion.as_deref() == Some("failure")
                    && step_concluded(command, "failure")
                {
                    failed_step = true;
                } else if job.conclusion.as_deref() != Some("success")
                    || !step_concluded(command, "success")
                    || !step_concluded(
                        "Confirm integration revision and clean tracked sources",
                        "success",
                    )
                {
                    return Err(if failed {
                        HostedError::RunUnsuccessful
                    } else {
                        error
                    });
                }
            }
            name if name == receipt_name => {
                if failed {
                    if job.conclusion.as_deref() != Some("skipped") {
                        return Err(error);
                    }
                } else if job.conclusion.as_deref() != Some("success")
                    || !step_concluded(receipt_step.as_str(), "success")
                {
                    return Err(error);
                }
            }
            _ => return Err(error),
        }
    }
    if !suites.contains("Verify Rust")
        || !suites.contains("Verify Swift")
        || (!failed && !suites.contains(receipt_name.as_str()))
    {
        return Err(error);
    }
    if failed && !failed_step {
        return Err(HostedError::RunUnsuccessful);
    }
    Ok(())
}

struct Gh;

// Reap on errors, timeout and unwind (including a heartbeat panic). No child
// output is surfaced in an error, persisted in state, or used as a test verdict.
struct ApiChild(Child);

impl Drop for ApiChild {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

impl Api for Gh {
    fn now(&self) -> Result<u64> {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .map_err(|_| HostedError::State)
    }

    fn wait(&mut self, budget: &mut Budget<'_>) -> Result<()> {
        let until = Instant::now() + POLL;
        while Instant::now() < until {
            budget.pulse()?;
            thread::sleep(Duration::from_millis(200));
        }
        Ok(())
    }

    fn call(
        &mut self,
        target: &str,
        dispatch: Option<&Journal>,
        budget: &mut Budget<'_>,
    ) -> Result<Vec<u8>> {
        budget.pulse()?;
        let io = |_| HostedError::Unavailable;
        let mut output = tempfile::tempfile().map_err(io)?;
        let path = env::var_os("PATH").ok_or(HostedError::Unavailable)?;
        let path = env::join_paths(env::split_paths(&path).filter(|p| p.is_absolute()))
            .map_err(|_| HostedError::Unavailable)?;
        let home = env::var_os("HOME")
            .filter(|h| Path::new(h).is_absolute())
            .ok_or(HostedError::Unavailable)?;
        let mut gh = Command::new("gh");
        gh.current_dir("/")
            .env_clear()
            .env("HOME", home)
            .env("PATH", path)
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::from(output.try_clone().map_err(io)?))
            .stderr(Stdio::null())
            .args([
                "api",
                "--hostname",
                "github.com",
                "-H",
                "X-GitHub-Api-Version: 2022-11-28",
                "-H",
                "Accept: application/vnd.github+json",
            ]);
        if let Some(journal) = dispatch {
            gh.args(["--method", "POST", "-f", "ref=main"])
                .arg("-f")
                .arg(format!(
                    "inputs[integration_oid]={}",
                    journal.integration_oid
                ))
                .arg("-f")
                .arg(format!(
                    "inputs[candidate_branch]={}",
                    journal.candidate_branch
                ))
                .arg("-f")
                .arg(format!("inputs[correlation]={}", journal.correlation));
        } else {
            gh.args(["--method", "GET"]);
        }
        let mut child = ApiChild(gh.arg(target).spawn().map_err(io)?);
        let until = Instant::now() + CALL_TIMEOUT;
        loop {
            budget.pulse()?;
            if output.metadata().map_err(io)?.len() > MAX_JSON || Instant::now() >= until {
                return Err(HostedError::Unavailable);
            }
            if let Some(status) = child.0.try_wait().map_err(io)? {
                if !status.success() {
                    return Err(HostedError::Unavailable);
                }
                let mut bytes = Vec::new();
                use std::io::{Seek, SeekFrom};
                output.seek(SeekFrom::Start(0)).map_err(io)?;
                output
                    .take(MAX_JSON + 1)
                    .read_to_end(&mut bytes)
                    .map_err(io)?;
                return if bytes.len() as u64 <= MAX_JSON {
                    Ok(bytes)
                } else {
                    Err(HostedError::Unavailable)
                };
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

#[cfg(test)]
pub(crate) use tests::fixture_audit_evidence;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const OID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const MAIN: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const NEW_MAIN: &str = "cccccccccccccccccccccccccccccccccccccccc";
    const REF: &str = "refs/heads/pandaemon/candidate/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const RUN: u64 = 987;
    const WORKFLOW: u64 = 345;

    #[derive(Default)]
    struct Sim {
        now: u64,
        posts: usize,
        lookups: usize,
        run_fetches: usize,
        job_fetches: usize,
        wait_seconds: u64,
        title: Option<String>,
        correlation: Option<String>,
        uncertain: bool,
        invisible: bool,
        interrupt_on_wait: bool,
        in_progress: bool,
        duplicate: bool,
        wrong_pin: bool,
        diagnostic_oid: Option<String>,
        rerun_after_jobs: bool,
        unavailable_run: bool,
        bad_run: Option<(&'static str, Value)>,
        bad_receipt: Option<(&'static str, Value)>,
        failed_rust_step: Option<usize>,
        swift_test_conclusion: Option<&'static str>,
    }

    fn repo() -> Value {
        json!({"full_name": REPO, "private": false})
    }

    fn step(name: &str) -> Value {
        json!({"name": name, "status": "completed", "conclusion": "success"})
    }

    fn job(id: u64, name: &str, steps: Vec<Value>) -> Value {
        json!({"id": id, "run_id": RUN, "run_attempt": 1, "head_sha": MAIN, "name": name,
                "status": "completed", "conclusion": "success", "steps": steps})
    }

    fn verification_steps(name: &str) -> Vec<Value> {
        vec![
            step("Fetch exact public revision without credentials"),
            step(name),
            step("Confirm integration revision and clean tracked sources"),
        ]
    }

    impl Api for Sim {
        fn now(&self) -> Result<u64> {
            Ok(self.now)
        }

        fn wait(&mut self, budget: &mut Budget<'_>) -> Result<()> {
            self.now += self.wait_seconds.max(1);
            // Simulate passage of time between pulses without sleeping.
            budget.last = None;
            budget.pulse()?;
            if self.interrupt_on_wait {
                return Err(HostedError::Interrupted);
            }
            Ok(())
        }

        fn call(
            &mut self,
            target: &str,
            dispatch: Option<&Journal>,
            budget: &mut Budget<'_>,
        ) -> Result<Vec<u8>> {
            budget.pulse()?;
            if let Some(journal) = dispatch {
                assert_eq!(
                    target,
                    format!("{REPO_API}/actions/workflows/{WORKFLOW_FILE}/dispatches")
                );
                assert_eq!(journal.integration_oid, OID);
                assert_eq!(journal.candidate_branch, REF);
                assert_eq!(journal.workflow_sha, MAIN);
                self.posts += 1;
                self.title = Some(journal.title());
                self.correlation = Some(journal.correlation.clone());
                return if self.uncertain {
                    Err(HostedError::Unavailable)
                } else {
                    Ok(vec![])
                };
            }
            let response = if target == REPO_API {
                repo()
            } else if target == format!("{REPO_API}/git/ref/heads/main") {
                json!({"ref":"refs/heads/main", "object":{"sha": MAIN, "type":"commit"}})
            } else if target == format!("{REPO_API}/contents/{WORKFLOW_PATH}?ref={MAIN}") {
                let content = if self.wrong_pin {
                    b"name: forgery\n"
                } else {
                    WORKFLOW_BYTES
                };
                json!({"path": WORKFLOW_PATH, "type": "file", "encoding": "base64", "content": STANDARD.encode(content)})
            } else if target == format!("{REPO_API}/actions/workflows/{WORKFLOW_FILE}") {
                json!({"id": WORKFLOW, "path": WORKFLOW_PATH, "name": WORKFLOW_NAME, "state": "active"})
            } else if target.starts_with(&format!(
                "{REPO_API}/actions/workflows/{WORKFLOW}/runs?event=workflow_dispatch&branch=main&"
            )) {
                self.lookups += 1;
                let mut runs =
                    vec![json!({"id": 2, "display_title": format!("Verify {OID} unrelated")})];
                if !self.invisible {
                    runs.push(json!({"id": RUN, "display_title": self.title}));
                    if self.duplicate {
                        runs.push(json!({"id": RUN+1, "display_title": self.title}));
                    }
                }
                json!({"workflow_runs": runs})
            } else if target == format!("{REPO_API}/actions/runs/{RUN}") {
                self.run_fetches += 1;
                if self.unavailable_run {
                    return Err(HostedError::Unavailable);
                }
                let mut run = json!({
                    "id": RUN, "workflow_id": WORKFLOW, "path": format!("{WORKFLOW_PATH}@refs/heads/main"),
                    "repository": repo(), "head_repository": repo(), "event": "workflow_dispatch", "head_branch": "main",
                    "head_sha": MAIN, "display_title": self.title, "run_attempt": 1,
                    "status": if self.in_progress {"in_progress"} else {"completed"},
                    "conclusion": (!self.in_progress).then_some("success"),
                });
                if self.rerun_after_jobs && self.job_fetches != 0 {
                    run["run_attempt"] = json!(2);
                }
                if let Some((key, value)) = &self.bad_run {
                    run[*key] = value.clone();
                }
                run
            } else if target
                == format!("{REPO_API}/actions/runs/{RUN}/attempts/1/jobs?per_page=100")
            {
                self.job_fetches += 1;
                let oid = self.diagnostic_oid.as_deref().unwrap_or(OID);
                let branch = format!("{CANDIDATE_PREFIX}{oid}");
                let mut receipt = job(
                    3,
                    &format!("Receipt {oid} {}", self.correlation.as_ref().unwrap()),
                    vec![step(&format!(
                        "Confirm trusted verification completed for {branch}"
                    ))],
                );
                if let Some((key, value)) = &self.bad_receipt {
                    receipt[*key] = value.clone();
                }
                let mut rust = job(
                    1,
                    "Verify Rust",
                    verification_steps("Rust workspace including process and recovery tests"),
                );
                if let Some(index) = self.failed_rust_step {
                    rust["conclusion"] = json!("failure");
                    rust["steps"][index]["conclusion"] = json!("failure");
                    for i in (index + 1)..3 {
                        rust["steps"][i]["conclusion"] = json!("skipped");
                    }
                    receipt["conclusion"] = json!("skipped");
                    receipt["steps"] = json!([]);
                }
                let mut swift = job(2, "Verify Swift", verification_steps("Mac client"));
                if let Some(conclusion) = self.swift_test_conclusion {
                    swift["steps"][1]["conclusion"] = json!(conclusion);
                    if conclusion == "failure" {
                        swift["conclusion"] = json!("failure");
                        swift["steps"][2]["conclusion"] = json!("skipped");
                        receipt["conclusion"] = json!("skipped");
                        receipt["steps"] = json!([]);
                    }
                }
                json!({"total_count": 3, "jobs": [rust, swift, receipt]})
            } else {
                panic!("unexpected simulated endpoint: {target}");
            };
            Ok(serde_json::to_vec(&response).unwrap())
        }
    }

    fn diagnostic(oid: &str) -> Sim {
        let correlation = "0123456789abcdef0123456789abcdef";
        Sim {
            title: Some(format!("Verify {oid} {correlation}")),
            correlation: Some(correlation.into()),
            diagnostic_oid: Some(oid.into()),
            ..Sim::default()
        }
    }

    pub(crate) fn fixture_audit_evidence(oid: &str) -> AuditEvidence {
        audit_evidence_with(MAIN, oid, RUN, &mut diagnostic(oid)).unwrap()
    }

    #[test]
    fn diagnostic_evidence_is_get_only_and_carries_only_fixed_test_facts() {
        let mut api = diagnostic(OID);
        let facts = audit_evidence_with(MAIN, OID, RUN, &mut api)
            .unwrap()
            .prompt_facts();
        assert_eq!(
            (api.posts, api.lookups, api.run_fetches, api.job_fetches),
            (0, 0, 2, 1)
        );
        assert_eq!(api.now, 0);
        assert!(facts.contains(&format!("run {RUN}, attempt 1")));
        assert!(facts.contains(OID));
        assert!(facts.contains("cargo test --locked --workspace -- --test-threads=1"));
        assert!(facts.contains("swift test --package-path mac"));
        assert!(facts.contains("execution for the develop pipeline is pending"));
        assert!(!facts.contains(api.correlation.as_ref().unwrap()));
        assert!(!facts.contains(REF));
    }

    #[test]
    fn diagnostic_evidence_rejects_untrusted_run_or_inexact_correlation() {
        for (field, value, expected) in [
            (
                "head_sha",
                json!(NEW_MAIN),
                HostedError::WorkflowHeadChanged,
            ),
            ("id", json!(RUN + 1), HostedError::InvalidReceipt),
            (
                "workflow_id",
                json!(WORKFLOW + 1),
                HostedError::InvalidReceipt,
            ),
            ("head_branch", json!("other"), HostedError::InvalidReceipt),
            (
                "head_repository",
                json!({"full_name":"fork/Pandaemon", "private":false}),
                HostedError::InvalidReceipt,
            ),
            (
                "path",
                json!(".github/workflows/other.yml"),
                HostedError::InvalidReceipt,
            ),
            ("event", json!("push"), HostedError::InvalidReceipt),
            ("run_attempt", json!(2), HostedError::InvalidReceipt),
            (
                "display_title",
                json!(format!("Verify {NEW_MAIN} {}", "a".repeat(32))),
                HostedError::InvalidReceipt,
            ),
            (
                "display_title",
                json!(format!("Verify {OID} {}", "A".repeat(32))),
                HostedError::InvalidReceipt,
            ),
            (
                "display_title",
                json!(format!("Verify {OID} {} extra", "a".repeat(32))),
                HostedError::InvalidReceipt,
            ),
            ("conclusion", json!("failure"), HostedError::RunUnsuccessful),
            ("status", json!("in_progress"), HostedError::RunUnsuccessful),
        ] {
            let mut api = diagnostic(OID);
            api.bad_run = Some((field, value));
            assert_eq!(
                audit_evidence_with(MAIN, OID, RUN, &mut api).unwrap_err(),
                expected,
                "{field}"
            );
            assert_eq!((api.posts, api.lookups, api.job_fetches), (0, 0, 0));
        }
        let mut api = diagnostic(OID);
        api.wrong_pin = true;
        assert_eq!(
            audit_evidence_with(MAIN, OID, RUN, &mut api).unwrap_err(),
            HostedError::UntrustedWorkflow
        );
        assert_eq!(api.run_fetches, 0);
        api.wrong_pin = false;
        api.unavailable_run = true;
        assert_eq!(
            audit_evidence_with(MAIN, OID, RUN, &mut api).unwrap_err(),
            HostedError::Unavailable
        );
        assert_eq!(api.job_fetches, 0);
    }

    #[test]
    fn diagnostic_evidence_rejects_inexact_jobs_and_attempt_changes() {
        for (field, value) in [
            (
                "steps",
                json!([step(
                    "Confirm trusted verification completed for refs/heads/other"
                )]),
            ),
            ("name", json!(format!("Receipt {OID} {}", "f".repeat(32)))),
            ("run_attempt", json!(2)),
            ("head_sha", json!(NEW_MAIN)),
        ] {
            let mut api = diagnostic(OID);
            api.bad_receipt = Some((field, value));
            assert_eq!(
                audit_evidence_with(MAIN, OID, RUN, &mut api).unwrap_err(),
                HostedError::InvalidReceipt
            );
        }
        let mut api = diagnostic(OID);
        api.swift_test_conclusion = Some("skipped");
        assert_eq!(
            audit_evidence_with(MAIN, OID, RUN, &mut api).unwrap_err(),
            HostedError::InvalidReceipt
        );
        let mut api = diagnostic(OID);
        api.rerun_after_jobs = true;
        assert_eq!(
            audit_evidence_with(MAIN, OID, RUN, &mut api).unwrap_err(),
            HostedError::InvalidReceipt
        );
        assert_eq!(
            (api.posts, api.lookups, api.run_fetches, api.job_fetches),
            (0, 0, 2, 1)
        );
    }

    fn request(dir: &Path) -> HostedRequest<'_> {
        HostedRequest {
            state_dir: dir,
            integration_oid: OID,
            candidate_branch: REF,
        }
    }

    fn journal(dir: &Path) -> Journal {
        serde_json::from_slice(&fs::read(dir.join(format!("{OID}.json"))).unwrap()).unwrap()
    }

    #[test]
    fn uncertain_dispatch_is_recovered_then_receipt_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let request = request(dir.path());
        let mut api = Sim {
            uncertain: true,
            invisible: true,
            ..Default::default()
        };
        let mut beats = 0;
        assert_eq!(
            run(&request, &mut api, || {
                beats += 1;
                if beats > 1 {
                    anyhow::bail!("simulated sensitive diagnostic")
                }
                Ok(())
            }),
            Err(HostedError::Interrupted)
        );
        assert!(!HostedError::Interrupted.to_string().contains("sensitive"));
        let intent = journal(dir.path());
        assert_eq!(intent.run_id, None);
        assert_eq!(
            intent.correlation,
            api.correlation.as_ref().unwrap().as_str()
        );
        api.invisible = false;
        api.in_progress = true;
        api.interrupt_on_wait = true;
        assert_eq!(
            run(&request, &mut api, || Ok(())),
            Err(HostedError::Interrupted)
        );
        assert_eq!(journal(dir.path()).run_id, Some(RUN));
        assert_eq!(api.lookups, 2);
        api.in_progress = false;
        let receipt = run(&request, &mut api, || Ok(())).unwrap();
        assert_eq!(receipt.run_id, RUN);
        assert_eq!(receipt.run_attempt, 1);
        assert_eq!(receipt.integration_oid, OID);
        assert_eq!(receipt.workflow_sha, MAIN);
        assert_eq!(receipt.correlation, intent.correlation);
        assert_eq!(receipt, run(&request, &mut api, || Ok(())).unwrap());
        assert_eq!(
            (api.posts, api.lookups, api.run_fetches, api.job_fetches),
            (1, 2, 2, 1)
        );
    }

    #[test]
    fn main_moved_after_dispatch_is_terminal_with_run_and_both_workflow_shas() {
        let dir = tempfile::tempdir().unwrap();
        let request = request(dir.path());
        let mut api = Sim {
            bad_run: Some(("head_sha", json!(NEW_MAIN))),
            ..Default::default()
        };
        for _ in 0..2 {
            assert_eq!(
                run(&request, &mut api, || Ok(())),
                Err(HostedError::WorkflowHeadChanged)
            );
        }
        let state = journal(dir.path());
        assert!(matches!(state.outcome, Some(Outcome::WorkflowHeadChanged)));
        assert_eq!(state.run_id, Some(RUN));
        assert_eq!(state.workflow_sha, MAIN);
        assert_eq!(state.observed_workflow_sha.as_deref(), Some(NEW_MAIN));
        assert_eq!(state.integration_oid, OID);
        assert_eq!((api.posts, api.run_fetches, api.job_fetches), (1, 1, 0));
    }

    #[test]
    fn rejects_wrong_workflow_sha_run_event_attempt_or_repository() {
        for (key, value, error) in [
            ("workflow_id", json!(12), HostedError::InvalidReceipt),
            (
                "path",
                json!(".github/workflows/other.yml"),
                HostedError::InvalidReceipt,
            ),
            ("head_sha", json!(OID), HostedError::WorkflowHeadChanged),
            ("id", json!(RUN + 1), HostedError::InvalidReceipt),
            ("event", json!("push"), HostedError::InvalidReceipt),
            ("head_branch", json!("topic"), HostedError::InvalidReceipt),
            (
                "display_title",
                json!("unrelated"),
                HostedError::InvalidReceipt,
            ),
            ("run_attempt", json!(2), HostedError::InvalidReceipt),
            (
                "repository",
                json!({"full_name": "other/Pandaemon", "private": false}),
                HostedError::InvalidReceipt,
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut api = Sim {
                bad_run: Some((key, value)),
                ..Default::default()
            };
            assert_eq!(
                run(&request(dir.path()), &mut api, || Ok(())),
                Err(error),
                "{key}"
            );
            assert_eq!(api.job_fetches, 0);
        }
    }

    #[test]
    fn successful_run_must_have_matching_successful_receipt_job_and_candidate_ref() {
        for tamper in [
            ("id", json!(2)),
            ("head_sha", json!(OID)),
            ("name", json!("receipt for a different candidate")),
            ("run_id", json!(RUN + 1)),
            ("run_attempt", json!(2)),
            ("conclusion", json!("failure")),
            (
                "steps",
                json!([step(
                    "Confirm trusted verification completed for refs/heads/wrong"
                )]),
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut api = Sim {
                bad_receipt: Some(tamper.clone()),
                ..Default::default()
            };
            assert_eq!(
                run(&request(dir.path()), &mut api, || Ok(())),
                Err(HostedError::InvalidReceipt),
                "{}",
                tamper.0
            );
        }
    }

    #[test]
    fn matched_test_failure_returns_same_bound_receipt_on_resume() {
        let dir = tempfile::tempdir().unwrap();
        let request = request(dir.path());
        let mut api = Sim {
            bad_run: Some(("conclusion", json!("failure"))),
            failed_rust_step: Some(1),
            ..Default::default()
        };
        let Err(HostedError::TestFailed(receipt)) = run(&request, &mut api, || Ok(())) else {
            panic!("expected matched failure");
        };
        assert_eq!(receipt.run_id, RUN);
        assert_eq!(receipt.integration_oid, OID);
        assert_eq!(receipt.workflow_sha, MAIN);
        assert_eq!(
            receipt.url(),
            format!("https://github.com/{REPO}/actions/runs/{RUN}/attempts/1")
        );
        assert_eq!(
            run(&request, &mut api, || Ok(())),
            Err(HostedError::TestFailed(receipt.clone()))
        );
        assert_eq!(
            revalidate_with(&request, &receipt, &mut api, || Ok(())),
            Err(HostedError::InvalidReceipt)
        );
        assert_eq!((api.posts, api.run_fetches, api.job_fetches), (1, 1, 1));
    }

    #[test]
    fn infrastructure_failures_and_cancellation_are_not_test_failures() {
        for (conclusion, failed_rust_step) in [
            ("cancelled", None),
            ("startup_failure", None),
            ("failure", Some(0)),
            ("failure", Some(2)),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut api = Sim {
                bad_run: Some(("conclusion", json!(conclusion))),
                failed_rust_step,
                ..Default::default()
            };
            assert_eq!(
                run(&request(dir.path()), &mut api, || Ok(())),
                Err(HostedError::RunUnsuccessful)
            );
        }
    }

    #[test]
    fn promotion_revalidation_is_read_only_and_requires_exact_delivered_pass() {
        let dir = tempfile::tempdir().unwrap();
        let request = request(dir.path());
        let mut api = Sim::default();
        let receipt = run(&request, &mut api, || Ok(())).unwrap();
        assert_eq!(
            revalidate_with(&request, &receipt, &mut api, || Ok(())),
            Ok(())
        );
        let wrong = HostedReceipt {
            run_id: RUN + 1,
            ..receipt.clone()
        };
        assert_eq!(
            revalidate_with(&request, &wrong, &mut api, || Ok(())),
            Err(HostedError::InvalidReceipt)
        );
        fs::remove_file(journal_path(&request).unwrap()).unwrap();
        assert_eq!(
            revalidate_with(&request, &receipt, &mut api, || Ok(())),
            Err(HostedError::State)
        );
        assert!(!journal_path(&request).unwrap().exists());
        assert_eq!(
            (api.posts, api.lookups, api.run_fetches, api.job_fetches),
            (1, 1, 2, 2)
        );
    }

    #[test]
    fn promotion_revalidation_rejects_changed_remote_identity_or_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let request = request(dir.path());
        let mut api = Sim::default();
        let receipt = run(&request, &mut api, || Ok(())).unwrap();
        api.bad_run = Some(("run_attempt", json!(2)));
        assert_eq!(
            revalidate_with(&request, &receipt, &mut api, || Ok(())),
            Err(HostedError::InvalidReceipt)
        );
        api.bad_run = Some(("head_sha", json!(NEW_MAIN)));
        assert_eq!(
            revalidate_with(&request, &receipt, &mut api, || Ok(())),
            Err(HostedError::WorkflowHeadChanged)
        );
        api.bad_run = None;
        api.bad_receipt = Some(("run_id", json!(RUN + 1)));
        assert_eq!(
            revalidate_with(&request, &receipt, &mut api, || Ok(())),
            Err(HostedError::InvalidReceipt)
        );
        assert_eq!(
            (api.posts, api.lookups, api.run_fetches, api.job_fetches),
            (1, 1, 4, 2)
        );
    }

    #[test]
    fn failed_or_skipped_swift_cannot_establish_a_hosted_pass() {
        let dir = tempfile::tempdir().unwrap();
        let failing_request = request(dir.path());
        let mut api = Sim {
            bad_run: Some(("conclusion", json!("failure"))),
            swift_test_conclusion: Some("failure"),
            ..Sim::default()
        };
        let Err(HostedError::TestFailed(receipt)) = run(&failing_request, &mut api, || Ok(()))
        else {
            panic!("expected a conclusive Swift test failure");
        };
        assert_eq!(
            revalidate_with(&failing_request, &receipt, &mut api, || Ok(())),
            Err(HostedError::InvalidReceipt)
        );

        let dir = tempfile::tempdir().unwrap();
        let request = request(dir.path());
        let mut api = Sim::default();
        let passed = run(&request, &mut api, || Ok(())).unwrap();
        api.swift_test_conclusion = Some("skipped");
        assert_eq!(
            revalidate_with(&request, &passed, &mut api, || Ok(())),
            Err(HostedError::InvalidReceipt)
        );
    }

    #[test]
    fn wrong_pin_or_candidate_ref_never_dispatches() {
        let dir = tempfile::tempdir().unwrap();
        let mut api = Sim {
            wrong_pin: true,
            ..Default::default()
        };
        assert_eq!(
            run(&request(dir.path()), &mut api, || Ok(())),
            Err(HostedError::UntrustedWorkflow)
        );
        let bad = HostedRequest {
            candidate_branch: "refs/heads/main",
            ..request(dir.path())
        };
        assert_eq!(
            run(&bad, &mut api, || Ok(())),
            Err(HostedError::InvalidRequest)
        );
        assert_eq!(api.posts, 0);
        assert!(!dir.path().join(format!("{OID}.json")).exists());
    }

    #[test]
    fn ambiguous_dispatch_expires_without_retry_and_duplicate_titles_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        let mut api = Sim {
            uncertain: true,
            invisible: true,
            wait_seconds: DEADLINE.as_secs(),
            ..Default::default()
        };
        for _ in 0..2 {
            assert_eq!(
                run(&request(dir.path()), &mut api, || Ok(())),
                Err(HostedError::TimedOut)
            );
        }
        assert_eq!((api.posts, api.lookups), (1, 1));
        let dir = tempfile::tempdir().unwrap();
        let mut api = Sim {
            duplicate: true,
            ..Default::default()
        };
        assert_eq!(
            run(&request(dir.path()), &mut api, || Ok(())),
            Err(HostedError::InvalidReceipt)
        );
        assert_eq!(api.run_fetches, 0);
    }

    #[cfg(unix)]
    #[test]
    fn interrupted_run_releases_lock_while_fork_child_still_holds_fd() {
        const FORK_TEST: &str = "PANDA_TEST_HOSTED_FORK_LOCK";
        if env::var_os(FORK_TEST).is_none() {
            // Isolate the fork from parallel tests so the parked child cannot
            // retain other tests' file descriptors.
            let output = Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "hosted::tests::interrupted_run_releases_lock_while_fork_child_still_holds_fd",
                ])
                .env_clear()
                .env(FORK_TEST, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "isolated fork regression: {stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        struct ForkChild(libc::pid_t);

        impl Drop for ForkChild {
            fn drop(&mut self) {
                // SAFETY: The positive PID is our unreaped child. Retry waitpid
                // if the test process receives a signal while reaping it.
                unsafe {
                    libc::kill(self.0, libc::SIGKILL);
                    while libc::waitpid(self.0, std::ptr::null_mut(), 0) == -1
                        && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                    {
                    }
                }
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let request = request(dir.path());
        let mut api = Sim {
            uncertain: true,
            invisible: true,
            ..Default::default()
        };
        let mut beats = 0;
        let mut child = None;
        assert_eq!(
            run(&request, &mut api, || {
                beats += 1;
                if beats == 1 {
                    return Ok(());
                }
                assert_eq!(
                    run(&request, &mut Sim::default(), || Ok(())),
                    Err(HostedError::Busy)
                );
                // SAFETY: In the child, use only the async-signal-safe pause;
                // do not run Rust code that could use locks held at fork.
                let pid = unsafe {
                    let pid = libc::fork();
                    if pid == 0 {
                        loop {
                            libc::pause();
                        }
                    }
                    pid
                };
                assert!(pid > 0, "fork failed: {}", std::io::Error::last_os_error());
                child = Some(ForkChild(pid));
                anyhow::bail!("interrupt after fork")
            }),
            Err(HostedError::Interrupted)
        );
        // The child has not exec'd or exited, so its inherited descriptor
        // still refers to the original open file description.
        let intent = journal(dir.path());
        api.invisible = false;
        let result = run(&request, &mut api, || Ok(()));
        drop(child.unwrap());
        let receipt = result.expect("resume with a fork child retaining the descriptor");
        assert_eq!(receipt.correlation, intent.correlation);
        assert_eq!(api.posts, 1);
    }

    #[test]
    fn lock_contention_and_damaged_journal_are_not_dispatch_authority() {
        let dir = tempfile::tempdir().unwrap();
        let lock = fs::File::create(dir.path().join(format!("{OID}.lock"))).unwrap();
        lock.try_lock().unwrap();
        let mut api = Sim::default();
        assert_eq!(
            run(&request(dir.path()), &mut api, || Ok(())),
            Err(HostedError::Busy)
        );
        lock.unlock().unwrap();
        drop(lock);
        fs::write(dir.path().join(format!("{OID}.json")), b"corrupted").unwrap();
        assert_eq!(
            run(&request(dir.path()), &mut api, || Ok(())),
            Err(HostedError::State)
        );
        assert_eq!(api.posts, 0);
    }
}
