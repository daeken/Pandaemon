use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use pandaemon::{local, protocol::Request, releases};
use serde_json::{Value, json};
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
    /// Show the board.
    Board,
    /// Add a child card.
    Add {
        parent: i64,
        #[arg(long)]
        title: String,
        #[arg(long)]
        actor: String,
        #[arg(long, default_value = "backlog", value_parser = ["backlog", "ideas"])]
        column: String,
    },
    /// Edit a card at an expected revision.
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
    },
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
    /// Run the local Codex worker loop.
    Run {
        #[arg(long)]
        repo: PathBuf,
        #[arg(long, default_value = "HEAD")]
        base: String,
        #[arg(long)]
        codex: Option<PathBuf>,
        #[arg(long)]
        once: bool,
    },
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

fn claim(home: &Path, worker: String, card: Option<i64>, ticket: &Path) -> Result<Value> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(ticket)
        .context("create private ticket")?;
    let mut result = agent(home, json!({"op": "claim", "worker": worker, "card": card}))?;
    if result.is_null() {
        drop(file);
        fs::remove_file(ticket).context("remove unused ticket")?;
        return Ok(result);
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
    Ok(result)
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if std::env::var_os("PANDA_SESSION").is_some()
        && !matches!(cli.command, Action::Tools { .. } | Action::Call { .. })
    {
        bail!("nested sessions may only use tools and call");
    }
    let home = releases::open_home(
        std::env::var_os("PANDA_SOCKET")
            .map(PathBuf::from)
            .or(cli.home),
    )?;
    let result = match cli.command {
        Action::Status => {
            let mut status = serde_json::to_value(releases::read(&home)?)?;
            status["supervisor_running"] = releases::supervisor_running(&home)?.into();
            status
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
        Action::Add {
            parent,
            title,
            actor,
            column,
        } => local::board(
            &home,
            Request::Add {
                parent,
                title,
                actor,
                column,
            },
        )?,
        Action::Update {
            id,
            revision,
            pause,
            column,
            title,
            actor,
        } => local::board(
            &home,
            Request::Update {
                id,
                expected_revision: revision,
                title,
                pause,
                column,
                actor,
            },
        )?,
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
        Action::Run {
            repo,
            base,
            codex,
            once,
        } => {
            let codex = codex
                .or_else(|| std::env::var_os("PANDAEMON_CODEX").map(PathBuf::from))
                .unwrap_or_else(|| {
                    let bundled = PathBuf::from(
                        "/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex",
                    );
                    if bundled.is_file() {
                        bundled
                    } else {
                        PathBuf::from("codex")
                    }
                });
            pandaemon::runner::run(&home, &repo, &base, &codex, once)?;
            return Ok(());
        }
    };
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}
