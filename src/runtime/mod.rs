//! Attempt-scoped local dispatch. A session is a bearer capability returned to
//! the worker once. Only its digest is stored. No caller-supplied card, worker,
//! model or generation participates in authorization after the claim.
pub mod answers;
mod case_evidence;
mod feature;
pub use feature::verification_outcome;
mod plan;
pub mod recovery;
pub mod release;
pub(crate) mod scope;
pub use scope::CREATE_OP as GUARDED_FEATURE_OP;

use crate::marten::{OPENAI_EFFORT, OpenAiModel};
use anyhow::{Context, Result, bail, ensure};
use panda_board::{Attribution, Board, Claim, Column, Edit, Pause};
use panda_skills::Resolved;
use panda_transcript::{EventInput, Transcript};
use plan::Job;
pub use plan::bootstrap;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::Read,
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) const IMPLEMENTATION_RECOVERY_CLAIM: &str = "claim-implementation-recovery-v1";
// Older servers must reject this op rather than silently issue a Terra lease.
pub(crate) const NATIVE_FEATURE_CLAIM: &str = "claim-native-feature-v1";

pub(crate) fn native_feature_kind(kind: &str) -> bool {
    matches!(
        kind,
        "planning" | "specification" | "revision" | "review" | "implementation" | "integration"
    )
}

// The single writer reserves card 1 as the built-in Pandaemon root. Names
// are editable and never confer development authority.
const BUILTIN_ROOT: i64 = 1;
const TTL: i64 = 600;

fn database() -> Result<Connection> {
    let db = Connection::open("board.sqlite")?;
    db.execute_batch(
        "PRAGMA synchronous=FULL;
        CREATE TABLE IF NOT EXISTS runtime_meta(
            card_id INTEGER PRIMARY KEY, job_key TEXT UNIQUE NOT NULL, job TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS runtime_sessions(
            digest TEXT PRIMARY KEY, card_id INTEGER NOT NULL, activation INTEGER NOT NULL,
            lease TEXT NOT NULL, snapshot TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS runtime_queue(
            card_id INTEGER PRIMARY KEY, retry_at INTEGER NOT NULL, reason TEXT NOT NULL
        );",
    )?;
    Ok(db)
}

fn job(db: &Connection, id: i64) -> Result<Job> {
    let encoded: Option<String> = db
        .query_row(
            "SELECT job FROM runtime_meta WHERE card_id=?1",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    match encoded {
        Some(s) => Ok(serde_json::from_str(&s)?),
        None => Ok(Job {
            feature: None,
            key: format!("card-{id}"),
            kind: if id == BUILTIN_ROOT {
                "project"
            } else {
                "implementation"
            }
            .into(),
            description: if id == BUILTIN_ROOT {
                "Built-in Pandaemon development board"
            } else {
                "Use the current written card requirements."
            }
            .into(),
            output: "implementation".into(),
        }),
    }
}

fn in_builtin_project(board: &Board, mut id: i64) -> Result<bool> {
    loop {
        match board.get_card(id)?.parent_id {
            Some(parent) => id = parent,
            None => return Ok(id == BUILTIN_ROOT),
        }
    }
}

fn require_builtin_project(board: &Board, id: i64) -> Result<()> {
    ensure!(
        in_builtin_project(board, id)?,
        "outside the built-in development project"
    );
    Ok(())
}

pub fn metadata(board: &Board, card: &panda_board::Card) -> Result<Value> {
    let id = card.id;
    if !in_builtin_project(board, id)? {
        return Ok(if card.parent_id.is_none() {
            json!({"kind":"project"})
        } else {
            json!({})
        });
    }
    let db = database()?;
    let task = job(&db, id)?;
    let mut value = serde_json::to_value(&task)?;
    if task.kind == "implementation" && task.feature.is_some() {
        value["implementation_recovery_cas"] = json!(1);
    }
    if let Some((retry, reason)) = db
        .query_row(
            "SELECT retry_at,reason FROM runtime_queue WHERE card_id=?1",
            [id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    {
        value["waiting"] = json!({"reason":reason, "retry_at":retry});
    }
    Ok(value)
}

fn transcript(id: i64) -> Result<Transcript> {
    fs::create_dir_all("transcripts")?;
    Transcript::open("transcripts", &id.to_string())
}

fn event(claim: &Claim, kind: &str, payload: Value, now: i64) -> Result<()> {
    let attempt = format!("{}:{}", claim.card_id, claim.generation);
    transcript(claim.card_id)?.append(EventInput {
        event_id: format!("run:{attempt}:{kind}"),
        timestamp: format!("unix:{now}"),
        conversation_id: "execution".into(),
        parent_event_id: None,
        attempt_id: Some(attempt),
        actor: claim.worker.clone(),
        kind: kind.into(),
        operation: None,
        payload,
        extra: Default::default(),
    })?;
    Ok(())
}

fn digest(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

fn available(board: &Board, id: i64) -> Result<bool> {
    let mut next = Some(id);
    while let Some(card_id) = next {
        let card = board.get_card(card_id)?;
        if card.pause == Pause::Paused {
            return Ok(false);
        }
        next = card.parent_id;
    }
    Ok(true)
}

fn claim(
    board: &mut Board,
    db: &Connection,
    msg: &Value,
    activation: u64,
    now: i64,
) -> Result<Value> {
    let native = msg["op"] == NATIVE_FEATURE_CLAIM;
    let requested = msg
        .get("card")
        .map(|value| {
            value
                .as_i64()
                .filter(|id| *id > 0)
                .context("invalid card ID")
        })
        .transpose()?;
    let (model, worker, feature) = if native {
        ensure!(msg.get("session").is_none(), "expected an operator request");
        ensure!(
            requested.is_some_and(|id| id > 0),
            "native claim requires an exact card"
        );
        let feature = msg["feature"]
            .as_i64()
            .filter(|&id| id > 1)
            .context("native claim requires a feature parent")?;
        let parent = board.get_card(feature)?;
        let parent_job = job(db, feature)?;
        ensure!(
            parent.parent_id == Some(BUILTIN_ROOT)
                && parent_job.kind == "project"
                && parent_job.key == "feature",
            "not a feature parent"
        );
        let model: OpenAiModel = msg["model"]
            .as_str()
            .context("native claim requires a model")?
            .parse()
            .map_err(anyhow::Error::msg)?;
        (model, model.worker(), Some(feature))
    } else {
        ensure!(
            msg.get("model").is_none(),
            "model selection requires a native feature claim"
        );
        (
            OpenAiModel::default(),
            msg["worker"].as_str().context("worker is required")?,
            None,
        )
    };
    ensure!(
        worker.len() <= 128 && !worker.trim().is_empty(),
        "invalid worker"
    );
    // Optional comparison for an exact operator reclaim; never turn malformed
    // preconditions into a generic claim. The admitted writer serializes this
    // comparison and the normal transactional Board::claim below.
    let expected = if msg["op"] == IMPLEMENTATION_RECOVERY_CLAIM {
        ensure!(msg.get("session").is_none(), "expected an operator request");
        ensure!(
            requested.is_some_and(|id| id > 0),
            "conditional claim requires a card"
        );
        Some((
            msg["expected_revision"]
                .as_i64()
                .filter(|v| *v > 0)
                .context("expected card revision required")?,
            msg["previous_generation"]
                .as_i64()
                .filter(|v| *v > 0)
                .context("previous generation required")?,
        ))
    } else {
        None
    };
    // Apply the same scope gate to automatic and exact claims before resolving
    // a job or reading its execution transcript.
    for card in board.cards()? {
        if requested.is_some_and(|id| id != card.id)
            || !in_builtin_project(board, card.id)?
            || !board.eligibility(card.id, now)?.eligible
        {
            continue;
        }
        if let Some((revision, generation)) = expected
            && (card.revision != revision
                || card.column != Column::Backlog
                || !board
                    .attempts(card.id)?
                    .last()
                    .is_some_and(|a| a.generation == generation && a.ended))
        {
            continue;
        }
        let task = job(db, card.id)?;
        if let Some(parent) = feature
            && (card.parent_id != Some(parent) || !native_feature_kind(&task.kind))
        {
            continue;
        }
        if expected.is_some() && (task.kind != "implementation" || task.feature.is_none()) {
            continue;
        }
        if task.kind == "project" || (task.kind == "release" && requested.is_none()) {
            continue;
        }
        let retry_at = db
            .query_row(
                "SELECT retry_at FROM runtime_queue WHERE card_id=?1",
                [card.id],
                |r| r.get::<_, i64>(0),
            )
            .optional()?;
        if retry_at.is_some_and(|t| t > now) && requested.is_none() {
            continue;
        }
        if !transcript(card.id)?.pending_operations()?.is_empty() {
            continue;
        }
        let skill = panda_skills::builtin(&format!("system/{}", task.kind))?;
        let mut entropy = [0u8; 32];
        File::open("/dev/urandom")?.read_exact(&mut entropy)?;
        let session = hex::encode(entropy);
        let lease = board.claim(card.id, worker, now, TTL)?;
        let assignment = (|| -> Result<Value> {
            let inputs = scoped_inputs(board, &lease.inputs)?;
            let mut context: Vec<_> = transcript(card.id)?
                .events()?
                .into_iter()
                .rev()
                .filter(|e| e.input.conversation_id == "execution")
                .take(6)
                .collect();
            context.reverse();
            feature::check_pair(&task, &inputs)?;
            let feature_criteria = feature::contract(&task, &inputs)?;
            let snapshot = json!({"skill":skill, "job":task, "card":card, "inputs":inputs,
                "feature_criteria":feature_criteria,
                "model":model.as_str(),"effort":OPENAI_EFFORT,"generation":lease.generation});
            db.execute("DELETE FROM runtime_sessions WHERE card_id=?1", [card.id])?;
            db.execute(
                "INSERT INTO runtime_sessions VALUES(?1,?2,?3,?4,?5)",
                params![
                    digest(&session),
                    card.id,
                    i64::try_from(activation)?,
                    serde_json::to_string(&lease)?,
                    snapshot.to_string()
                ],
            )?;
            db.execute("DELETE FROM runtime_queue WHERE card_id=?1", [card.id])?;
            event(&lease, "assignment", snapshot.clone(), now)?;
            let mut response = snapshot;
            response["session"] = session.into();
            response["context"] = serde_json::to_value(context)?;
            ensure!(
                serde_json::to_vec(&response)?.len() < 800_000,
                "assignment exceeds local transport capacity"
            );
            Ok(response)
        })();
        if assignment.is_err() {
            board.relinquish(&lease, now)?;
        }
        return assignment;
    }
    Ok(Value::Null)
}

fn pinned_product(board: &Board, input: &panda_board::Input) -> Result<panda_board::Product> {
    let product = board.get_product(input.product_id)?;
    ensure!(
        product.revision == input.revision,
        "input revision mismatch"
    );
    Ok(product)
}

fn scoped_inputs(
    board: &Board,
    inputs: &[panda_board::Input],
) -> Result<Vec<panda_board::Product>> {
    let products = inputs
        .iter()
        .map(|input| pinned_product(board, input))
        .collect::<Result<Vec<_>>>()?;
    check_input_scope(board, &products)?;
    Ok(products)
}

// Do not hand a worker (or the release path) a product derived from an
// unrelated root, even if the immediate producer belongs to Pandaemon.
fn check_input_scope(board: &Board, products: &[panda_board::Product]) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    let mut pending = Vec::new();
    for product in products {
        require_builtin_project(board, product.card_id)?;
        seen.insert((product.id, product.revision));
        pending.extend(product.inputs.iter().cloned());
    }
    while let Some(input) = pending.pop() {
        if seen.insert((input.product_id, input.revision)) {
            let product = pinned_product(board, &input)?;
            require_builtin_project(board, product.card_id)?;
            pending.extend(product.inputs);
        }
    }
    Ok(())
}

fn finish(
    board: &mut Board,
    lease: &Claim,
    snapshot: &Value,
    mut result: Value,
    now: i64,
) -> Result<Value> {
    let job: Job = serde_json::from_value(snapshot["job"].clone())?;
    let skill: Resolved = serde_json::from_value(snapshot["skill"].clone())?;
    let summary = result["summary"]
        .as_str()
        .context("result needs a summary")?;
    ensure!(
        !summary.trim().is_empty() && summary.len() <= 32768 && result.to_string().len() <= 65536,
        "empty or oversized result"
    );
    let verdict_value = result["verdict"].clone();
    let verdict = verdict_value.as_str().unwrap_or("delivered");
    let mut output = job.output.as_str();
    let commit = result["commit"].as_str().unwrap_or_default();
    if matches!(
        job.kind.as_str(),
        "implementation" | "integration" | "verification" | "release"
    ) {
        ensure!(
            matches!(commit.len(), 40 | 64) && commit.bytes().all(|c| c.is_ascii_hexdigit()),
            "a full Git commit is required"
        );
    }
    if matches!(job.kind.as_str(), "verification" | "release") {
        let integrated = snapshot["inputs"]
            .as_array()
            .context("missing inputs")?
            .iter()
            .find(|v| v["name"] == "integrated-revision")
            .context("missing integrated revision")?;
        let expected: Value =
            serde_json::from_str(integrated["payload"].as_str().context("missing commit")?)?;
        ensure!(
            expected["commit"] == commit,
            "evidence does not match integrated commit"
        );
    }
    feature::check_delivery(&job, snapshot, &mut result, verdict)?;
    match job.key.as_str() {
        "challenge" => ensure!(
            verdict == "changes_requested",
            "this exercise requires a revision request"
        ),
        "approval" if verdict == "changes_requested" => output = "review",
        "approval" => ensure!(
            verdict == "approved",
            "review requires approved or changes_requested"
        ),
        "verify" if verdict == "failed" => output = "failed-verification",
        "verify" => ensure!(
            verdict == "passed",
            "verification requires passed or failed"
        ),
        _ => {}
    }
    case_evidence::check_delivery(board, &lease.inputs, &job.kind, output, &result)?;
    if job.key == "plan" {
        result["created_cards"] = json!(plan::materialize(board, lease.card_id)?);
    }
    if let Some(flow) = &job.feature
        && let Some(ids) = feature::advance(board, lease, &job, flow, verdict)?
    {
        result["created_cards"] = json!(ids);
    }
    let criteria = serde_json::to_string(&skill)?;
    let product = board.finish(
        lease,
        output,
        &job.kind,
        &result.to_string(),
        &criteria,
        now,
    )?;
    event(
        lease,
        "delivery",
        json!({"id":product.id,"revision":product.revision,"name":product.name,"result":result}),
        now,
    )?;
    Ok(serde_json::to_value(product)?)
}

/// Called only by the admitted process holding the data-directory writer lock.
/// The local human control plane may issue a session, while nested tools can
/// only use the narrowly scoped operations below.
pub fn agent(board: &mut Board, msg: Value, activation: u64) -> Result<Value> {
    let now = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())?;
    let db = database()?;
    let op = msg["op"].as_str().context("operation required")?;
    ensure!(
        op != "feature",
        "guarded feature creation requires a matching updated client"
    );
    if op == GUARDED_FEATURE_OP {
        ensure!(
            msg.get("session").is_none(),
            "worker cannot start a project feature"
        );
        return feature::start(board, &msg);
    }
    if matches!(
        op,
        "claim" | IMPLEMENTATION_RECOVERY_CLAIM | NATIVE_FEATURE_CLAIM
    ) {
        return claim(board, &db, &msg, activation, now);
    }
    let key = digest(msg["session"].as_str().context("session required")?);
    let (lease, snapshot): (String, String) = db
        .query_row(
            "SELECT lease,snapshot FROM runtime_sessions WHERE digest=?1 AND activation=?2",
            params![key, i64::try_from(activation)?],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context("unknown or fenced session")?;
    let lease: Claim = serde_json::from_str(&lease)?;
    let snapshot: Value = serde_json::from_str(&snapshot)?;
    let card = board.get_card(lease.card_id)?;
    require_builtin_project(board, card.id)?;
    if op == "release" {
        let reason = msg["reason"].as_str().unwrap_or("waiting for worker");
        ensure!(reason.len() <= 1024, "oversized waiting reason");
        board.relinquish(&lease, now)?;
        if msg["blocked"] == true && card.column == Column::InProgress {
            let mut actor = Attribution::new(&lease.worker);
            actor.reason = Some(reason.into());
            board.edit_card(
                card.id,
                card.revision,
                &Edit {
                    title: card.title,
                    column: Column::Blocked,
                    pause: card.pause,
                    parent_id: card.parent_id,
                },
                &actor,
            )?;
        }
        db.execute(
            "INSERT OR REPLACE INTO runtime_queue VALUES(?1,?2,?3)",
            params![card.id, now + 60, reason],
        )?;
        db.execute("DELETE FROM runtime_sessions WHERE digest=?1", [key])?;
        event(&lease, "waiting", json!({"reason":reason}), now)?;
        return Ok(json!({"waiting":reason}));
    }
    ensure!(
        available(board, card.id)?,
        "paused; suspend at this boundary"
    );
    // Re-check the live board revision, generation and expiry on every call,
    // not just when the server originally issued the session.
    if matches!(op, "call_tool" | "deliver") {
        scoped_inputs(board, &lease.inputs)?;
    }
    let current = board.heartbeat(&lease, now, TTL, op == "deliver")?;
    match op {
        "heartbeat" => Ok(json!({"expires_at":current.expires_at})),
        "tool_search" => Ok(json!([
            {"name":"assignment","description":"Read your pinned assignment and inputs","parameters":{"type":"object","additionalProperties":false}},
            {"name":"card","description":"Read your current written requirements","parameters":{"type":"object","additionalProperties":false}}
        ])),
        "call_tool" => {
            ensure!(
                msg["args"].is_null() || msg["args"] == json!({}),
                "this tool takes no parameters"
            );
            match msg["name"].as_str() {
                Some("assignment") => Ok(snapshot),
                Some("card") => Ok(serde_json::to_value(card)?),
                _ => bail!("tool unavailable to this session"),
            }
        }
        "deliver" => {
            ensure!(
                snapshot["job"]["kind"] != "release",
                "only a confirmed supervisor receipt can close a release"
            );
            let value = finish(board, &lease, &snapshot, msg["result"].clone(), now)?;
            db.execute("DELETE FROM runtime_sessions WHERE digest=?1", [key])?;
            Ok(value)
        }
        _ => bail!("unknown operation"),
    }
}
