use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use pandaemon::{auth, local, protocol::Request, releases, runtime::GUARDED_FEATURE_OP};
use serde_json::{Value, json};

#[path = "panda/spec_cli.rs"]
mod spec_cli;
#[path = "panda_spec_wire/mod.rs"]
mod spec_wire;
#[path = "panda/web.rs"]
mod web;
#[path = "panda/web_auth.rs"]
mod web_auth;
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

#[derive(Parser)]
#[command(about = "Pandaemon local recovery, board and agent controls")]
struct Cli {
    /// Defaults to PANDA_SOCKET, PANDAEMON_HOME, or ~/Library/Application Support/Pandaemon.
    #[arg(long, global = true)]
    home: Option<PathBuf>,
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Return the local journal even if the server and supervisor are offline.
    Status,
    /// Check local credential readiness, without network traffic or token refresh.
    Providers,
    /// Manage Pandaemon's own provider credentials.
    #[command(subcommand)]
    Auth(AuthAction),
    /// Make a single explicit provider call with a JSON object from stdin.
    Invoke {
        #[arg(value_parser=["openai","deepseek","jev"])]
        provider: String,
    },
    /// Build and deploy the exact integration consumed by a successful verification.
    Ship {
        #[arg(long)]
        repo: PathBuf,
        #[arg(long)]
        card: i64,
        #[arg(long)]
        wait: bool,
    },
    /// Stage an executable and enqueue a supervised trial. Repeat an ID to retrieve its receipt.
    Deploy {
        binary: PathBuf,
        #[arg(long)]
        id: String,
        /// Exact source revision of the staged binary.
        #[arg(long)]
        source: String,
        #[arg(long)]
        card: Option<String>,
        #[arg(long)]
        sha256: Option<String>,
        /// Explicitly retry a quarantined digest with a new ID.
        #[arg(long)]
        retry: bool,
    },
    /// Try the retained fallback through the supervised deployment path.
    Rollback {
        #[arg(long)]
        id: String,
    },
    /// Inspect the built-in project on the running test server.
    Show,
    /// Change the built-in project's title and pause setting at a specific revision.
    Edit {
        #[arg(long)]
        revision: i64,
        #[arg(long)]
        title: String,
        #[arg(long, action = clap::ArgAction::Set)]
        paused: bool,
        #[arg(long)]
        actor: String,
    },
    /// Open the bound card's own worktree or perform a local worker operation.
    Workspace(LocalWorkspace),
    /// Show the board.
    Board,
    /// Manage top-level projects on this board (operator only).
    #[command(subcommand)]
    Project(ProjectAction),
    /// Serve a private, loopback-only board and card editor until stopped.
    Web {
        /// Serve the stable macOS LaunchAgent endpoint at http://127.0.0.1:17451/.
        #[arg(long, conflicts_with_all = ["list_devices", "revoke_device"])]
        hosted: bool,
        /// List remembered browser device IDs for this home, without starting a listener.
        #[arg(long, conflicts_with = "revoke_device")]
        list_devices: bool,
        /// Revoke a remembered browser device and its sessions, without starting a listener.
        #[arg(long, value_name = "DEVICE_ID")]
        revoke_device: Option<String>,
    },
    /// Plan a new reviewed feature. Reuse its ID to retrieve the same cards.
    Feature {
        #[arg(long)]
        id: String,
        #[arg(long)]
        title: String,
        #[arg(long)]
        actor: String,
        /// An original acceptance check. Repeat for additional checks.
        #[arg(long = "acceptance-check")]
        acceptance_checks: Vec<String>,
        /// Include a supervised release after integration and passing verification.
        #[arg(long)]
        release: bool,
    },
    /// Add a child card.
    #[command(
        after_help = "Content sets are limited independently to 128,000 JSON-encoded bytes per field. A content write returns an id/revision receipt. Board and history return complete content when it fits; bounded reads may truncate the card list or fail. After a timeout check state and revision before retrying."
    )]
    Add {
        parent: i64,
        #[arg(long)]
        title: String,
        #[arg(long)]
        actor: String,
        #[arg(long, default_value = "backlog", value_parser = ["backlog", "ideas"])]
        column: String,
        #[command(flatten)]
        content: ContentArgs,
    },
    /// Edit a card at an expected revision.
    #[command(
        after_help = "Content sets are limited independently to 128,000 JSON-encoded bytes per field. Omitted fields are preserved; supplied checks replace the list. A stale revision rejects the whole edit. Content writes return an id/revision receipt; board and history return complete content when it fits. After a timeout check state and revision before retrying."
    )]
    Update {
        id: i64,
        #[arg(long)]
        revision: i64,
        #[arg(long)]
        pause: Option<String>,
        #[arg(long)]
        column: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        actor: String,
        #[command(flatten)]
        content: ContentArgs,
    },
    /// Prepare, inspect, or explicitly approve a spec operation on the local board.
    #[command(subcommand)]
    Spec(spec_cli::SpecAction),
    /// Outline a pinned Markdown spec or prepare reviewed input offline.
    SpecIntake(pandaemon::spec_intake::SpecIntakeArgs),
    /// Show a card's history.
    History { id: i64 },
    /// Start or continue a card discussion.
    Ask {
        id: i64,
        #[arg(long)]
        message: String,
    },
    /// Create the built-in Pandaemon development graph.
    Bootstrap,
    /// Claim work and store its session in a new private ticket outside the worktree.
    Next {
        #[arg(long)]
        worker: String,
        #[arg(long)]
        card: Option<i64>,
        /// New file for a bearer credential; protect it from other users and agents.
        #[arg(long)]
        ticket: PathBuf,
    },
    /// Submit a result JSON file for a claimed attempt.
    Deliver {
        #[arg(long)]
        ticket: PathBuf,
        #[arg(long)]
        file: PathBuf,
    },
    /// Renew a claimed attempt.
    Heartbeat {
        #[arg(long)]
        ticket: PathBuf,
    },
    /// Release a claimed attempt with a reason.
    Release {
        #[arg(long)]
        ticket: PathBuf,
        #[arg(long)]
        reason: String,
        #[arg(long)]
        blocked: bool,
    },
    /// Discover tools available to the session.
    Tools {
        #[arg(long)]
        ticket: Option<PathBuf>,
    },
    /// Invoke a tool available to the session.
    Call {
        name: String,
        #[arg(long, default_value = "{}")]
        args: String,
        #[arg(long)]
        ticket: Option<PathBuf>,
    },
    /// Run one feature through native work and hosted verification, without deploying.
    Develop {
        #[arg(long, value_parser = clap::value_parser!(i64).range(2..))]
        feature_card: i64,
        #[arg(long)]
        repo: PathBuf,
        /// Exact local GitHub base commit (full 40-character SHA).
        #[arg(long)]
        base: String,
        /// Native model for this run only (default: gpt-6.3-astra, always xhigh).
        #[arg(long, value_name = "MODEL")]
        model: Option<pandaemon::marten::OpenAiModel>,
        /// Fast-forward main only after successful hosted verification.
        #[arg(long)]
        promote: bool,
    },
    /// Audit and deliver one interrupted integration from its retained checkout. Never promotes.
    ResumeIntegration {
        #[arg(long, value_parser = clap::value_parser!(i64).range(2..))]
        card: i64,
        #[arg(long, value_parser = clap::value_parser!(i64).range(2..))]
        feature_card: i64,
        #[arg(long)]
        repo: PathBuf,
        /// Exact parent of both the implementation and the integration (full SHA).
        #[arg(long)]
        base: String,
        /// Exact retained integration revision (full SHA).
        #[arg(long)]
        commit: String,
        /// Require an explicit hosted CI binding for this original criterion ID (repeatable).
        #[arg(long, value_name = "CRITERION_ID")]
        require_hosted_ci: Vec<String>,
        /// Verify this existing GitHub Actions run for audit context only; never adopts a pipeline receipt.
        #[arg(long, value_name = "RUN_ID", value_parser = clap::value_parser!(u64).range(1..))]
        evidence_run: Option<u64>,
    },
    /// Deliver one operator-reviewed implementation commit after supervised interruption.
    ResumeImplementation {
        #[arg(long, value_parser = clap::value_parser!(i64).range(2..))]
        card: i64,
        #[arg(long, value_parser = clap::value_parser!(i64).range(2..))]
        feature_card: i64,
        #[arg(long)]
        repo: PathBuf,
        /// Exact full Git SHA used to open the original native workspace.
        #[arg(long)]
        base: String,
        /// Exact full SHA of the reviewed commit in the retained checkout.
        #[arg(long)]
        commit: String,
        /// Operator's evidence and limitations, without claiming unrun checks.
        #[arg(long)]
        summary: String,
        /// Consent to deliver the exact reviewed commit as this implementation.
        #[arg(long, required = true, action = clap::ArgAction::SetTrue)]
        confirm_reviewed: bool,
    },
    /// Run the native worker with Pandaemon credentials.
    Run {
        /// Submit a verified release through the local supervisor when all active work drains.
        #[arg(long)]
        self_deploy: bool,
        #[arg(long)]
        repo: PathBuf,
        #[arg(long, default_value = "HEAD")]
        base: String,
        /// Explicit legacy adapter for compatibility tests. Never selected automatically.
        #[arg(long)]
        codex: Option<PathBuf>,
        #[arg(long)]
        once: bool,
        /// Run only direct children of this feature card, without verification or release.
        #[arg(long, requires = "once", conflicts_with_all = ["self_deploy", "codex"],
              value_parser = clap::value_parser!(i64).range(1..))]
        feature_card: Option<i64>,
        /// Native model for scoped --once work only (default: gpt-6.3-astra, always xhigh).
        #[arg(long, value_name = "MODEL", requires_all = ["feature_card", "once"],
              conflicts_with_all = ["self_deploy", "codex"])]
        model: Option<pandaemon::marten::OpenAiModel>,
    },
}

/// Ordinary content is replaced exactly. Omitted options preserve fields on update.
#[derive(clap::Args)]
struct ContentArgs {
    /// Replace the description (quote multiline shell arguments).
    #[arg(long, conflicts_with = "clear_description")]
    description: Option<String>,
    /// Replace the ordered list; repeat for each check. An empty value stores one empty check.
    #[arg(long = "acceptance-check", conflicts_with = "clear_acceptance_checks")]
    acceptance_checks: Vec<String>,
    /// Clear the description independently of the checks.
    #[arg(long)]
    clear_description: bool,
    /// Clear the list (different from --acceptance-check '').
    #[arg(long)]
    clear_acceptance_checks: bool,
}
impl ContentArgs {
    fn patch(self) -> Option<Value> {
        let mut patch = serde_json::Map::new();
        if self.clear_description {
            patch.insert("description".into(), Value::Null);
        } else if let Some(value) = self.description {
            patch.insert("description".into(), json!(value));
        }
        if self.clear_acceptance_checks {
            patch.insert("acceptance_checks".into(), Value::Null);
        } else if !self.acceptance_checks.is_empty() {
            patch.insert("acceptance_checks".into(), json!(self.acceptance_checks));
        }
        if patch.is_empty() {
            None
        } else {
            Some(Value::Object(patch))
        }
    }
}

#[derive(Subcommand)]
enum AuthAction {
    /// Check local readiness without network traffic or token refresh.
    Status,
    /// Save a key read only from raw stdin (not a command-line argument).
    Set {
        #[arg(value_parser = ["jev", "deepseek"])]
        provider: String,
    },
    /// Forget this provider's credentials locally.
    Logout {
        #[arg(value_parser = ["openai", "jev", "deepseek"])]
        provider: String,
    },
    /// Start browser authorization and wait for the loopback callback.
    Login {
        #[arg(value_parser = ["openai"])]
        provider: String,
    },
}

#[derive(clap::Args)]
struct LocalWorkspace {
    #[arg(long)]
    ticket: PathBuf,
    #[arg(long)]
    repo: PathBuf,
    #[arg(long, default_value = "HEAD")]
    base: String,
    #[command(subcommand)]
    command: Option<WorkspaceAction>,
}

#[derive(Subcommand)]
enum WorkspaceAction {
    /// Read a trusted Bash program from stdin and run it once under an operation ID.
    Bash {
        #[arg(long)]
        operation: String,
    },
    /// Commit the card's changes to its durable local ref.
    Commit {
        #[arg(long)]
        message: String,
    },
    /// Cherry-pick the exact input revision into this integration worktree.
    Integrate,
}

impl LocalWorkspace {
    fn execute(self, home: &Path) -> Result<Value> {
        use panda_worker::{SessionBinding, Workspace};
        use std::io::Read;
        let token = session(Some(&self.ticket))?;
        let assignment = agent(
            home,
            json!({"op":"call_tool","session":token,"name":"assignment","args":{}}),
        )?;
        let id = assignment["card"]["id"].as_i64().context("missing card")?;
        let kind = assignment["job"]["kind"]
            .as_str()
            .context("missing card type")?;
        let input_commit = |name: &str| -> Result<String> {
            let product = assignment["inputs"]
                .as_array()
                .context("missing inputs")?
                .iter()
                .find(|p| p["name"] == name)
                .context("missing product")?;
            let result: Value =
                serde_json::from_str(product["payload"].as_str().context("missing payload")?)?;
            let sha = result["commit"].as_str().context("missing commit")?;
            ensure!(
                matches!(sha.len(), 40 | 64) && sha.bytes().all(|c| c.is_ascii_hexdigit()),
                "invalid commit"
            );
            Ok(sha.to_string())
        };
        let base = if kind == "verification" {
            input_commit("integrated-revision")?
        } else {
            self.base
        };
        let open = if kind == "verification" {
            Workspace::open_pinned
        } else {
            Workspace::open
        };
        let workspace = open(&home.join("workspaces"), &self.repo, id, &base)?;
        match self.command {
            None => Ok(json!({"card":id, "path":workspace.path(), "base":base})),
            Some(WorkspaceAction::Bash { operation }) => {
                let mut script = String::new();
                std::io::stdin().read_to_string(&mut script)?;
                let binding = SessionBinding {
                    panda: std::env::current_exe()?,
                    socket: home.to_path_buf(),
                    session: token,
                };
                let result = workspace.bash_with_session(&operation, &script, &binding)?;
                Ok(
                    json!({"exit_code":result.exit_code,"stdout":String::from_utf8_lossy(&result.stdout),
                    "stderr":String::from_utf8_lossy(&result.stderr),"stdout_truncated":result.stdout_truncated,
                    "stderr_truncated":result.stderr_truncated}),
                )
            }
            Some(WorkspaceAction::Commit { message }) => {
                ensure!(kind == "implementation", "requires an implementation card");
                Ok(json!({"commit":workspace.commit(&message)?}))
            }
            Some(WorkspaceAction::Integrate) => {
                ensure!(kind == "integration", "requires an integration card");
                Ok(json!({"commit":workspace.cherry_pick(&input_commit("implementation")?)?}))
            }
        }
    }
}

fn session(ticket: Option<&Path>) -> Result<String> {
    if let Some(value) = std::env::var_os("PANDA_SESSION") {
        ensure!(
            ticket.is_none(),
            "a nested session cannot select a different ticket"
        );
        let value = value
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid session environment"))?;
        ensure!(!value.is_empty(), "empty session environment");
        return Ok(value);
    }
    let path = ticket.context("supply --ticket or PANDA_SESSION")?;
    let metadata = fs::symlink_metadata(path).context("read ticket metadata")?;
    ensure!(
        metadata.file_type().is_file(),
        "ticket must be a regular file"
    );
    use std::os::unix::fs::PermissionsExt;
    ensure!(
        metadata.permissions().mode() & 0o077 == 0,
        "ticket must be private (mode 0600)"
    );
    let token = fs::read_to_string(path).context("read ticket")?;
    ensure!(!token.is_empty(), "ticket is empty");
    Ok(token)
}

fn agent(home: &Path, request: Value) -> Result<Value> {
    local::board(home, Request::Agent(request))
}

fn content_operation(home: &Path, request: Value) -> Result<Value> {
    let result = agent(home, request).context("content operation failed (requires a server that supports ordinary card content; no legacy fallback). After a timeout or transport failure, check card state and revision before retrying")?;
    ensure!(
        result.as_object().is_some_and(|o| o.len() == 2)
            && result["id"].as_i64().is_some()
            && result["revision"].as_i64().is_some(),
        "invalid content operation receipt; check card state and revision before retrying"
    );
    Ok(result)
}

fn claim(home: &Path, worker: String, card: Option<i64>, ticket: &Path) -> Result<Value> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(ticket)
        .context("create private ticket")?;
    let outcome = (|| -> Result<Option<Value>> {
        let mut result = agent(home, json!({"op": "claim", "worker": worker, "card": card}))?;
        if result.is_null() {
            return Ok(None);
        }
        let object = result.as_object_mut().context("invalid claim response")?;
        let secret = object
            .remove("session")
            .context("claim response missing session")?;
        let secret = secret.as_str().context("invalid claim session")?;
        ensure!(!secret.is_empty(), "empty claim session");
        file.write_all(secret.as_bytes())
            .context("write claim ticket")?;
        file.sync_all().context("flush claim ticket")?;
        let parent = ticket
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        File::open(parent)?
            .sync_all()
            .context("flush ticket directory")?;
        Ok(Some(result))
    })();
    drop(file);
    match outcome {
        Ok(Some(result)) => Ok(result),
        Ok(None) => {
            fs::remove_file(ticket).context("remove unused ticket")?;
            Ok(Value::Null)
        }
        Err(error) => {
            fs::remove_file(ticket)
                .with_context(|| format!("failed to remove ticket after claim error: {error:#}"))?;
            Err(error.context("claim failed; its outcome may require reconciliation"))
        }
    }
}

#[derive(Subcommand)]
enum ProjectAction {
    /// Create an independent, paused Backlog project without seeding work.
    Create {
        #[arg(long)]
        title: String,
        #[arg(long)]
        actor: String,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if std::env::var_os("PANDA_SESSION").is_some()
        && !matches!(cli.command, Action::Tools { .. } | Action::Call { .. })
    {
        bail!("nested sessions may only use tools and call");
    }
    if let Action::SpecIntake(args) = cli.command {
        return args.run();
    }
    let home = releases::open_home(
        std::env::var_os("PANDA_SOCKET")
            .map(PathBuf::from)
            .or(cli.home),
    )?;
    let result = match cli.command {
        Action::Workspace(options) => options.execute(&home)?,
        Action::Auth(action) => match action {
            AuthAction::Status => auth::status(&home)?,
            AuthAction::Set { provider } => {
                auth::set_key(&home, &provider, std::io::stdin().lock())?;
                return Ok(());
            }
            AuthAction::Logout { provider } => {
                auth::logout(&home, &provider)?;
                return Ok(());
            }
            AuthAction::Login { provider: _ } => {
                return auth::login_openai(&home, std::io::stdout().lock());
            }
        },
        Action::Providers => auth::status(&home)?,
        Action::Invoke { provider } => {
            let input: Value =
                serde_json::from_reader(std::io::stdin().lock()).context("expected JSON input")?;
            if provider == "openai" {
                auth::refresh(&home)?;
            } else {
                auth::status(&home)?;
            }
            pandaemon::marten::request(&pandaemon::auth::secrets(&home), &provider, &input)?
        }
        Action::Status => {
            let mut status = serde_json::to_value(releases::read(&home)?)?;
            status["supervisor_running"] = releases::supervisor_running(&home)?.into();
            status
        }
        Action::Ship { repo, card, wait } => {
            serde_json::to_value(pandaemon::self_deploy::verified(&home, &repo, card, wait)?)?
        }
        Action::Deploy {
            binary,
            id,
            source,
            card,
            retry,
            sha256,
        } => {
            let receipt = match releases::read(&home)?.deployments.remove(&id) {
                Some(receipt) => receipt,
                None => {
                    let release = releases::stage(&home, &binary, source, sha256.as_deref())?;
                    releases::submit(&home, id, Some(release), card, retry)?
                }
            };
            serde_json::to_value(receipt)?
        }
        Action::Rollback { id } => {
            serde_json::to_value(releases::submit(&home, id, None, None, false)?)?
        }
        Action::Show => local::board(&home, Request::Show)?,
        Action::Edit {
            revision,
            title,
            paused,
            actor,
        } => local::board(
            &home,
            Request::Edit {
                expected_revision: revision,
                title,
                paused,
                actor,
            },
        )?,
        Action::Board => local::board(&home, Request::Board)?,
        Action::Project(ProjectAction::Create { title, actor }) => agent(
            &home,
            json!({"op": pandaemon::protocol::PROJECT_CREATE_OP, "title": title, "actor": actor}),
        )?,
        Action::Web {
            hosted,
            list_devices,
            revoke_device,
        } => {
            if let Some(id) = revoke_device {
                web_auth::revoke_device(&home, &id)?
            } else if list_devices {
                web_auth::list_devices(&home)?
            } else if hosted {
                return web::serve_hosted(&home);
            } else {
                return web::serve(&home);
            }
        }
        Action::Feature {
            id,
            title,
            actor,
            release,
            acceptance_checks,
        } => agent(
            &home,
            json!({"op":GUARDED_FEATURE_OP,"id":id,"title":title,"actor":actor,"release":release,
                "acceptance_checks":acceptance_checks}),
        )
        .context(
            "guarded feature creation requires an updated Pandaemon server (no legacy fallback)",
        )?,
        Action::Add {
            parent,
            title,
            actor,
            column,
            content,
        } => {
            if let Some(content) = content.patch() {
                content_operation(
                    &home,
                    json!({"op":"ordinary-card-add-v1", "parent":parent, "title":title, "actor":actor, "column":column, "content":content}),
                )?
            } else {
                local::board(
                    &home,
                    Request::Add {
                        parent,
                        title,
                        actor,
                        column,
                    },
                )?
            }
        }
        Action::Update {
            id,
            revision,
            pause,
            column,
            title,
            actor,
            content,
        } => {
            if let Some(content) = content.patch() {
                content_operation(
                    &home,
                    json!({"op":"ordinary-card-update-v1", "id":id, "expected_revision":revision, "pause":pause, "column":column, "title":title, "actor":actor, "content":content}),
                )?
            } else {
                local::board(
                    &home,
                    Request::Update {
                        id,
                        expected_revision: revision,
                        title,
                        pause,
                        column,
                        actor,
                    },
                )?
            }
        }
        Action::Spec(action) => return spec_cli::run(&home, action),
        Action::SpecIntake(_) => unreachable!("offline intake returns before opening home"),
        Action::History { id } => local::board(&home, Request::History { id })?,
        Action::Ask { id, message } => local::board(&home, Request::Ask { id, message })?,
        Action::Bootstrap => local::board(&home, Request::Bootstrap)?,
        Action::Next {
            worker,
            card,
            ticket,
        } => claim(&home, worker, card, &ticket)?,
        Action::Deliver { ticket, file } => {
            let session = session(Some(&ticket))?;
            let result: Value =
                serde_json::from_reader(File::open(file).context("open result JSON")?)
                    .context("parse result JSON")?;
            agent(
                &home,
                json!({"op":"deliver", "session":session, "result":result}),
            )?
        }
        Action::Heartbeat { ticket } => agent(
            &home,
            json!({"op":"heartbeat", "session":session(Some(&ticket))?}),
        )?,
        Action::Release {
            ticket,
            reason,
            blocked,
        } => agent(
            &home,
            json!({"op":"release", "session":session(Some(&ticket))?, "reason":reason, "blocked":blocked}),
        )?,
        Action::Tools { ticket } => agent(
            &home,
            json!({"op":"tool_search", "session":session(ticket.as_deref())?}),
        )?,
        Action::Call { name, args, ticket } => {
            let args: Value = serde_json::from_str(&args).context("parse tool arguments JSON")?;
            agent(
                &home,
                json!({"op":"call_tool", "session":session(ticket.as_deref())?, "name":name, "args":args}),
            )?
        }
        Action::Develop {
            feature_card,
            repo,
            base,
            promote,
            model,
        } => {
            let report = match model {
                None => pandaemon::pipeline::run(&home, &repo, &base, feature_card, promote),
                Some(model) => pandaemon::pipeline::run_with_model(
                    &home,
                    &repo,
                    &base,
                    feature_card,
                    promote,
                    model,
                ),
            }?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            ensure!(
                report.passed(),
                "hosted verification failed; nothing was promoted"
            );
            return Ok(());
        }
        Action::ResumeIntegration {
            card,
            feature_card,
            repo,
            base,
            commit,
            require_hosted_ci,
            evidence_run,
        } => {
            let delivery = pandaemon::resume_integration::run(
                &home,
                &repo,
                card,
                feature_card,
                &base,
                &commit,
                pandaemon::resume_integration::ResumeOptions {
                    required_ci: &require_hosted_ci,
                    evidence_run,
                },
            )?;
            json!({"card":card,"feature_card":feature_card,"commit":commit,
                "product_id":delivery.id,"product_revision":delivery.revision,"promoted":false})
        }
        Action::ResumeImplementation {
            card,
            feature_card,
            repo,
            base,
            commit,
            summary,
            confirm_reviewed,
        } => {
            let delivery = pandaemon::resume_integration::implementation::run(
                &home,
                &repo,
                card,
                feature_card,
                &base,
                &commit,
                &summary,
                confirm_reviewed,
            )?;
            json!({"card":card,"feature_card":feature_card,"commit":commit,
                "product_id":delivery.id,"product_revision":delivery.revision})
        }
        Action::Run {
            self_deploy,
            repo,
            base,
            codex,
            once,
            feature_card,
            model,
        } => {
            if let Some(parent) = feature_card {
                return match model {
                    None => pandaemon::runner::run_feature_once(&home, &repo, &base, parent),
                    Some(model) => pandaemon::runner::run_feature_once_with_model(
                        &home, &repo, &base, parent, model,
                    ),
                };
            }
            let codex = codex
                .map(|path| {
                    path.canonicalize()
                        .context("resolve explicit Codex executable")
                })
                .transpose()?;
            pandaemon::runner::run(&home, &repo, &base, codex.as_deref(), once, self_deploy)?;
            return Ok(());
        }
    };
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_claim_removes_ticket_without_overwriting_existing_files() -> Result<()> {
        let home = tempfile::tempdir()?;
        let ticket = home.path().join("ticket");
        assert!(claim(home.path(), "test".into(), None, &ticket).is_err());
        assert!(!ticket.exists());
        fs::write(&ticket, "existing")?;
        assert!(claim(home.path(), "test".into(), None, &ticket).is_err());
        assert_eq!(fs::read_to_string(ticket)?, "existing");
        Ok(())
    }

    #[test]
    fn feature_card_requires_positive_id_and_native_once_without_deploy() {
        let run = ["panda", "run", "--repo", ".", "--feature-card"];
        for extra in [
            &["7"][..],
            &["0", "--once"],
            &["-7", "--once"],
            &["7", "--once", "--self-deploy"],
            &["7", "--once", "--codex", "codex"],
        ] {
            assert!(Cli::try_parse_from(run.into_iter().chain(extra.iter().copied())).is_err());
        }
        let cli = Cli::try_parse_from(run.into_iter().chain(["7", "--once"])).unwrap();
        assert!(matches!(
            cli.command,
            Action::Run {
                feature_card: Some(7),
                once: true,
                ..
            }
        ));
    }

    #[test]
    fn develop_requires_explicit_feature_repo_and_base_and_defaults_to_no_promotion() {
        let args = [
            "panda",
            "develop",
            "--feature-card",
            "77",
            "--repo",
            ".",
            "--base",
            "aaa",
        ];
        assert!(matches!(
            Cli::try_parse_from(args).unwrap().command,
            Action::Develop {
                feature_card: 77,
                promote: false,
                ..
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(args.into_iter().chain(["--promote"]))
                .unwrap()
                .command,
            Action::Develop { promote: true, .. }
        ));
        assert!(Cli::try_parse_from(&args[..6]).is_err());
        assert!(Cli::try_parse_from(args.into_iter().chain(["--self-deploy"])).is_err());
    }

    #[test]
    fn model_override_is_native_feature_scoped() {
        use pandaemon::marten::OpenAiModel;
        let develop = [
            "panda",
            "develop",
            "--feature-card",
            "7",
            "--repo",
            ".",
            "--base",
            "aaa",
        ];
        let run = [
            "panda",
            "run",
            "--repo",
            ".",
            "--once",
            "--feature-card",
            "7",
        ];
        assert!(matches!(
            Cli::try_parse_from(develop).unwrap().command,
            Action::Develop { model: None, .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(run).unwrap().command,
            Action::Run { model: None, .. }
        ));
        for model in [OpenAiModel::Astra, OpenAiModel::Terra] {
            let extra = ["--model", model.as_str()];
            assert!(
                matches!(Cli::try_parse_from(develop.into_iter().chain(extra)).unwrap().command, Action::Develop {model: Some(got), ..} if got == model)
            );
            assert!(
                matches!(Cli::try_parse_from(run.into_iter().chain(extra)).unwrap().command, Action::Run {model: Some(got), ..} if got == model)
            );
        }
        assert!(
            Cli::try_parse_from(develop.into_iter().chain(["--model", "deepseek-flash"])).is_err()
        );
        assert!(Cli::try_parse_from(run.into_iter().chain(["--model", "unknown"])).is_err());
        let model = ["--model", "gpt-6.3-astra"];
        for flags in [
            &[][..],
            &["--once"],
            &["--feature-card", "7"],
            &["--once", "--feature-card", "7", "--codex", "codex"],
            &["--once", "--feature-card", "7", "--self-deploy"],
        ] {
            assert!(
                Cli::try_parse_from(
                    run[..4]
                        .iter()
                        .copied()
                        .chain(model)
                        .chain(flags.iter().copied())
                )
                .is_err()
            );
        }
    }

    #[test]
    fn resume_integration_evidence_run_is_optional_and_requires_a_positive_id() {
        let args = [
            "panda",
            "resume-integration",
            "--card",
            "17",
            "--feature-card",
            "12",
            "--repo",
            ".",
            "--base",
            "base",
            "--commit",
            "candidate",
        ];
        assert!(matches!(
            Cli::try_parse_from(args).unwrap().command,
            Action::ResumeIntegration {
                evidence_run: None,
                ..
            }
        ));
        assert!(
            matches!(Cli::try_parse_from(args.into_iter().chain(["--evidence-run", "40000000001", "--require-hosted-ci", "plan-3"])).unwrap().command,
            Action::ResumeIntegration { evidence_run: Some(40000000001), require_hosted_ci, .. }
                if require_hosted_ci == ["plan-3"])
        );
        for invalid in ["0", "-1", "not-a-run", "18446744073709551616"] {
            assert!(
                Cli::try_parse_from(args.into_iter().chain(["--evidence-run", invalid])).is_err()
            );
        }
    }

    #[test]
    fn command_line_parses_worker_and_board_controls() {
        for args in [
            vec!["panda", "add", "1", "--title", "work", "--actor", "human"],
            vec![
                "panda",
                "next",
                "--worker",
                "w",
                "--card",
                "2",
                "--ticket",
                "/tmp/ticket",
            ],
            vec![
                "panda",
                "call",
                "card",
                "--args",
                "{}",
                "--ticket",
                "/tmp/ticket",
            ],
            vec!["panda", "run", "--repo", ".", "--once"],
            vec!["panda", "auth", "status"],
            vec!["panda", "auth", "set", "jev"],
            vec!["panda", "auth", "set", "deepseek"],
            vec!["panda", "auth", "login", "openai"],
            vec!["panda", "auth", "logout", "openai"],
        ] {
            assert!(Cli::try_parse_from(args).is_ok());
        }
    }
}
