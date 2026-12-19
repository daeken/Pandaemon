use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use panda_board::{
    Attribution, Board, Card, CardContent, Column, ContentPatch, ContentUpdate, Dependency, Edit,
    PartialEdit, Pause,
};
use panda_transcript::{EventInput, Operation, OperationPhase, Transcript};
use pandaemon::protocol::{BOARD_CHAT_OP, PROJECT_CREATE_OP, Reply, Request, VERSION};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, OpenOptions},
    io::{self, Write},
    path::Path,
    sync::mpsc::{self, Sender},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[path = "panda_server/board_chat_rpc.rs"]
mod board_chat_rpc;
#[path = "panda_server/card_action_rpc.rs"]
mod card_action_rpc;
#[path = "panda_server/spec_rpc.rs"]
mod spec_rpc;
#[path = "panda_spec_wire/mod.rs"]
mod spec_wire;

#[cfg(test)]
#[path = "../../tests/fixtures/scheduler_stop.rs"]
mod scheduler_stop;

const MAX_REPLY_BYTES: usize = 900_000;
const MAX_HISTORY_BYTES: usize = 384_000;
const MAX_HISTORY_ITEMS: usize = 24;

fn limit_history(value: &mut Value) -> Result<()> {
    let fields = [
        "events",
        "revisions",
        "products",
        "input_products",
        "attempts",
        "dependencies",
    ];
    let mut omitted = value["truncated"].as_object().cloned().unwrap_or_default();
    for field in fields {
        if let Some(items) = value[field].as_array_mut() {
            let n = items.len().saturating_sub(MAX_HISTORY_ITEMS);
            if n > 0 {
                items.drain(..n);
                let previous = omitted.get(field).and_then(Value::as_u64).unwrap_or(0);
                omitted.insert(field.into(), json!(previous + n as u64));
            }
        }
    }
    loop {
        value["truncated"] = Value::Object(omitted.clone());
        if serde_json::to_vec(value)?.len() <= MAX_HISTORY_BYTES {
            break;
        }
        let field = fields
            .iter()
            .copied()
            .find(|field| value[*field].as_array().is_some_and(|a| !a.is_empty()));
        let Some(field) = field else {
            bail!("card evidence exceeds the response limit");
        };
        value[field].as_array_mut().unwrap().remove(0);
        let n = omitted.get(field).and_then(Value::as_u64).unwrap_or(0) + 1;
        omitted.insert(field.into(), json!(n));
    }
    value["truncated"] = Value::Object(omitted);
    Ok(())
}

const MAX_CONTENT_FIELD_BYTES: usize = 128_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectCreate {
    #[serde(rename = "op")]
    _op: String,
    title: String,
    actor: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContentAdd {
    op: String,
    parent: i64,
    title: String,
    actor: String,
    column: String,
    content: Value,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContentEdit {
    op: String,
    id: i64,
    expected_revision: i64,
    actor: String,
    title: Option<String>,
    pause: Option<String>,
    column: Option<String>,
    content: Value,
}
fn content_patch(value: Value) -> Result<ContentPatch> {
    let object = value.as_object().context("content must be an object")?;
    ensure!(
        object
            .keys()
            .all(|key| key == "description" || key == "acceptance_checks"),
        "unknown content field"
    );
    fn field<T: serde::de::DeserializeOwned>(
        object: &serde_json::Map<String, Value>,
        key: &str,
    ) -> Result<ContentUpdate<T>> {
        match object.get(key) {
            None => Ok(ContentUpdate::Keep),
            Some(Value::Null) => Ok(ContentUpdate::Clear),
            Some(value) => {
                ensure!(
                    serde_json::to_vec(value)?.len() <= MAX_CONTENT_FIELD_BYTES,
                    "{key} exceeds the content size limit"
                );
                Ok(ContentUpdate::Set(
                    serde_json::from_value(value.clone())
                        .with_context(|| format!("invalid {key}"))?,
                ))
            }
        }
    }
    Ok(ContentPatch {
        description: field(object, "description")?,
        acceptance_checks: field(object, "acceptance_checks")?,
    })
}

fn validate_text(value: &str, name: &str, max: usize) -> Result<()> {
    ensure!(!value.trim().is_empty(), "{name} is required");
    ensure!(value.len() <= max, "{name} exceeds {max} bytes");
    Ok(())
}

#[derive(Parser)]
struct Args {
    #[arg(long)]
    generation: u64,
    #[arg(long)]
    rehearse: bool,
}

struct Server {
    board: Board,
    generation: u64,
    digest: String,
    admitted: bool,
    rehearse: bool,
    rehearsed: bool,
    tick: u64,
    scheduler: Sender<Sender<u64>>,
}

fn card_value(card: &Card) -> Result<Value> {
    let mut value = serde_json::to_value(card)?;
    value["paused"] = json!(card.pause == Pause::Paused);
    Ok(value)
}

// Build from the collected vector only: neither the total nor the omitted count
// may observe a later database state. The closure preserves existing per-card
// derived-state and error behavior.
fn board_snapshot(
    all: &[Card],
    mut render: impl FnMut(&Card, (usize, usize)) -> Result<Value>,
) -> Result<Value> {
    let mut counts: HashMap<i64, (usize, usize)> = HashMap::new();
    for child in all {
        if let Some(parent) = child.parent_id
            && child.column != Column::Ideas
        {
            let count = counts.entry(parent).or_default();
            count.1 += 1;
            if child.column == Column::Done {
                count.0 += 1;
            }
        }
    }
    let mut cards = Vec::new();
    let mut bytes = 0;
    for card in all {
        let item = render(card, counts.get(&card.id).copied().unwrap_or_default())?;
        let size = serde_json::to_vec(&item)?.len() + 1;
        ensure!(size < MAX_HISTORY_BYTES, "card exceeds the response limit");
        if bytes + size > MAX_HISTORY_BYTES {
            break;
        }
        bytes += size;
        cards.push(item);
    }
    let total_cards = all.len();
    let returned_cards = cards.len();
    let omitted = total_cards - returned_cards;
    Ok(
        json!({"cards": cards, "returned_cards": returned_cards, "truncated": omitted, "total_cards": total_cards}),
    )
}

fn now_seconds() -> Result<i64> {
    Ok(i64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
    )?)
}

fn parse_column(value: &str, allow_blocked: bool) -> Result<Column> {
    match value.to_ascii_lowercase().as_str() {
        "ideas" => Ok(Column::Ideas),
        "backlog" => Ok(Column::Backlog),
        "blocked" if allow_blocked => Ok(Column::Blocked),
        _ => bail!("unsupported column: {value}"),
    }
}

fn parse_pause(value: &str) -> Result<Pause> {
    match value.to_ascii_lowercase().as_str() {
        "inherit" => Ok(Pause::Inherit),
        "paused" => Ok(Pause::Paused),
        "normal" => Ok(Pause::Normal),
        "high" => Ok(Pause::High),
        _ => bail!("unsupported pause setting: {value}"),
    }
}

impl Server {
    fn require_admitted(&self) -> Result<()> {
        ensure!(self.admitted, "server is not admitting edits");
        Ok(())
    }

    fn counted_card(&self, card: &Card, counts: (usize, usize)) -> Result<Value> {
        let mut value = card_value(card)?;
        value["completed_children"] = json!(counts.0);
        value["total_children"] = json!(counts.1);
        Ok(value)
    }

    fn board_card(&self, card: &Card, now: i64, counts: (usize, usize)) -> Result<Value> {
        let mut value = self.counted_card(card, counts)?;
        value["blocked_descendants"] = json!(self.board.blocked_descendants(card.id)?);
        value["reasons"] = json!(self.board.eligibility(card.id, now)?.reasons);
        if let Some(summary) = spec_rpc::summary(&self.board, card.id)? {
            value["spec_operation"] = summary;
        }
        let metadata = pandaemon::runtime::metadata(&self.board, card)?;
        if metadata["key"] == "verify"
            && metadata["kind"] == "verification"
            && metadata["feature"].is_object()
            && let Some(outcome) = pandaemon::runtime::verification_outcome(&self.board, card)?
        {
            value["verification_outcome"] = json!(outcome);
        }
        let destination = value.as_object_mut().context("card is not an object")?;
        for (key, value) in metadata
            .as_object()
            .context("card metadata is not an object")?
        {
            destination
                .entry(key.clone())
                .or_insert_with(|| value.clone());
        }
        Ok(value)
    }

    fn content_card(
        &self,
        card: &Card,
        content: &CardContent,
        now: i64,
        counts: (usize, usize),
    ) -> Result<Value> {
        let mut value = self.board_card(card, now, counts)?;
        value["ordinary_content"] = serde_json::to_value(content)?;
        Ok(value)
    }

    fn transcript(&self, id: i64) -> Result<Transcript> {
        self.board.get_card(id)?;
        fs::create_dir_all("transcripts")?;
        Transcript::open("transcripts", &id.to_string())
    }

    fn events(&self, id: i64) -> Result<Vec<panda_transcript::Event>> {
        self.board.get_card(id)?;
        let path = Path::new("transcripts")
            .join(id.to_string())
            .join("transcript.jsonl");
        if path.exists() {
            Ok(Transcript::open("transcripts", &id.to_string())?.events()?)
        } else {
            Ok(Vec::new())
        }
    }

    fn history(&self, id: i64) -> Result<Value> {
        let (card, content) = self.board.card_with_content(id)?;
        let attempts = self.board.attempts(id)?;
        let products = self.board.products(id)?;
        let mut pending: Vec<_> = attempts
            .iter()
            .flat_map(|attempt| attempt.inputs.iter().cloned())
            .chain(
                products
                    .iter()
                    .flat_map(|product| product.inputs.iter().cloned()),
            )
            .collect();
        let mut seen = BTreeSet::new();
        let mut input_products = Vec::new();
        while let Some(input) = pending.pop() {
            if !seen.insert((input.product_id, input.revision)) {
                continue;
            }
            let product = self.board.get_product(input.product_id)?;
            ensure!(
                product.revision == input.revision,
                "recorded input revision does not match its product"
            );
            pending.extend(product.inputs.iter().cloned());
            input_products.push(product);
        }
        let mut result = json!({
            "card": self.content_card(&card, &content, now_seconds()?, self.board.child_counts(card.id)?)?,
            "events": self.events(id)?,
            "revisions": self.board.history(id)?,
            "products": products,
            "input_products": input_products,
            "attempts": attempts,
            "dependencies": self.board.dependencies(id)?,
        });
        limit_history(&mut result)?;
        Ok(result)
    }

    fn ask(&mut self, id: i64, message: String) -> Result<Value> {
        self.require_admitted()?;
        validate_text(&message, "question", 8192)?;
        // Build the bounded, published-evidence-only answer before writing the
        // fork; a corrupt provenance link must not leave a half-written turn.
        let payload = pandaemon::runtime::answers::explain(&self.board, id)?;
        let transcript = self.transcript(id)?;
        let events = transcript.events()?;
        let parent = events
            .iter()
            .rev()
            .find(|event| event.input.conversation_id == "execution")
            .map(|event| event.input.event_id.clone());
        let mut number = events.len() + 1;
        let (conversation, question_id, answer_id) = loop {
            let conversation = format!("fork:{number}");
            let question_id = format!("{conversation}:question");
            let answer_id = format!("{conversation}:answer");
            if !events.iter().any(|event| {
                event.input.event_id == question_id || event.input.event_id == answer_id
            }) {
                break (conversation, question_id, answer_id);
            }
            number += 1;
        };
        let timestamp = format!("unix:{}", now_seconds()?);
        let question = transcript.append(EventInput {
            event_id: question_id.clone(),
            timestamp: timestamp.clone(),
            conversation_id: conversation.clone(),
            parent_event_id: parent,
            attempt_id: None,
            actor: "human".into(),
            kind: "message".into(),
            operation: None,
            payload: json!({"question": message}),
            extra: BTreeMap::new(),
        })?;
        let answer = transcript.append(EventInput {
            event_id: answer_id,
            timestamp,
            conversation_id: conversation,
            parent_event_id: Some(question_id),
            attempt_id: None,
            actor: "system".into(),
            kind: "message".into(),
            operation: None,
            payload,
            extra: BTreeMap::new(),
        })?;
        Ok(json!({"question": question, "answer": answer}))
    }

    fn release_result(&mut self, card: i64, deployment: String, evidence: Value) -> Result<Value> {
        self.require_admitted()?;
        validate_text(&deployment, "deployment ID", 256)?;
        ensure!(
            serde_json::to_vec(&evidence)?.len() <= 128_000,
            "release evidence exceeds the size limit"
        );
        pandaemon::runtime::recovery::confirm(
            &mut self.board,
            card,
            &deployment,
            &evidence,
            now_seconds()?,
        )?;
        let transcript = self.transcript(card)?;
        let id = format!(
            "release-result:{}",
            hex::encode(Sha256::digest(deployment.as_bytes()))
        );
        let payload = json!({"deployment": deployment, "evidence": evidence});
        let events = transcript.events()?;
        if let Some(existing) = events.iter().find(|event| event.input.event_id == id) {
            ensure!(
                existing.input.kind == "release_result" && existing.input.payload == payload,
                "deployment result conflicts with recorded evidence"
            );
            return Ok(serde_json::to_value(
                transcript.append(existing.input.clone())?,
            )?);
        }
        let event = transcript.append(EventInput {
            event_id: id,
            timestamp: format!("unix:{}", now_seconds()?),
            conversation_id: "release".into(),
            parent_event_id: None,
            attempt_id: None,
            actor: "supervisor".into(),
            kind: "release_result".into(),
            operation: None,
            payload,
            extra: BTreeMap::new(),
        })?;
        Ok(serde_json::to_value(event)?)
    }

    fn start(args: Args) -> Result<Self> {
        let mut board = Board::open("board.sqlite")?;
        match board.get_card(1) {
            Ok(card) => ensure!(card.parent_id.is_none(), "card 1 is not a project"),
            Err(e)
                if matches!(
                    e.downcast_ref::<rusqlite::Error>(),
                    Some(rusqlite::Error::QueryReturnedNoRows)
                ) =>
            {
                let root = board.create_project("Pandaemon", &Attribution::new("system"))?;
                ensure!(root.id == 1, "built-in project did not receive card ID 1");
            }
            Err(e) => return Err(e).context("read built-in project"),
        }
        let digest = pandaemon::digest(&std::env::current_exe()?)?;
        let (send, recv) = mpsc::channel::<Sender<u64>>();
        thread::Builder::new()
            .name("synthetic-scheduler".into())
            .spawn(move || {
                let mut tick = 0u64;
                while let Ok(reply) = recv.recv() {
                    #[cfg(test)]
                    if scheduler_stop::armed() {
                        // Close the scheduler's inbox before the fault gate's reply
                        // sender drops, so the next real probe cannot enqueue work.
                        drop(recv);
                        break;
                    }
                    let Some(next) = tick.checked_add(1) else {
                        break;
                    };
                    tick = next;
                    let _ = reply.send(tick);
                }
            })?;
        Ok(Self {
            board,
            generation: args.generation,
            digest,
            admitted: false,
            rehearse: args.rehearse,
            rehearsed: false,
            tick: 0,
            scheduler: send,
        })
    }

    fn probe(&mut self) -> Result<Reply> {
        let root = self.board.get_card(1)?;
        ensure!(root.parent_id.is_none(), "built-in project is not a root");
        if self.rehearse && !self.rehearsed {
            self.rehearsal()?;
            self.rehearsed = true;
        }
        let (send, recv) = mpsc::channel();
        self.scheduler
            .send(send)
            .context("synthetic scheduler is unavailable")?;
        let tick = recv
            .recv_timeout(Duration::from_secs(2))
            .context("synthetic scheduler did not respond")?;
        ensure!(tick > self.tick, "synthetic scheduler did not advance");
        self.tick = tick;
        Ok(Reply::Health {
            sha256: self.digest.clone(),
            generation: self.generation,
            tick,
            protocol: VERSION,
        })
    }

    fn rehearsal(&mut self) -> Result<()> {
        let actor = Attribution::new("rehearsal");
        // Include the additive session metadata in the fallback check.
        pandaemon::runtime::metadata(&self.board, &self.board.get_card(1)?)?;
        let now = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())?;
        // A separate root ensures a copied production pause cannot affect this test.
        let project = self.board.create_project("Rehearsal", &actor)?;
        let prerequisite = self.board.create_card(
            project.id,
            "Synthetic prerequisite",
            Column::Backlog,
            &actor,
        )?;
        let dependent =
            self.board
                .create_card(project.id, "Synthetic dependent", Column::Backlog, &actor)?;
        let dependent = self.board.edit_card(
            dependent.id,
            dependent.revision,
            &Edit {
                title: "Edited synthetic dependent".into(),
                column: dependent.column,
                pause: dependent.pause,
                parent_id: dependent.parent_id,
            },
            &actor,
        )?;
        let dependent = self.board.add_dependency(
            dependent.id,
            dependent.revision,
            Dependency::Completion(prerequisite.id),
            &actor,
        )?;
        ensure!(
            !self.board.eligibility(dependent.id, now)?.eligible,
            "dependency did not block synthetic job"
        );
        let prerequisite_claim = self
            .board
            .claim(prerequisite.id, "rehearsal-worker", now, 100)?;
        self.board.complete(&prerequisite_claim, now)?;
        ensure!(
            self.board.eligibility(dependent.id, now)?.eligible,
            "completion did not wake synthetic job"
        );
        let claim = self
            .board
            .claim(dependent.id, "rehearsal-worker", now, 100)?;
        self.board.complete(&claim, now)?;

        fs::create_dir_all("transcripts")?;
        let transcript = Transcript::open("transcripts", &dependent.id.to_string())?;
        let event = |event_id: &str, kind: &str, phase| EventInput {
            event_id: event_id.into(),
            timestamp: format!("unix:{now}"),
            conversation_id: "rehearsal".into(),
            parent_event_id: None,
            attempt_id: Some(format!("{}:{}", claim.card_id, claim.generation)),
            actor: "rehearsal-worker".into(),
            kind: kind.into(),
            operation: Some(Operation {
                id: "synthetic-tool".into(),
                phase,
            }),
            payload: json!({"synthetic": true, "ok": true, "output": "synthetic tool completed"}),
            extra: BTreeMap::new(),
        };
        transcript.append(event(
            "synthetic-request",
            "tool_request",
            OperationPhase::Started,
        ))?;
        transcript.append(event(
            "synthetic-result",
            "tool_result",
            OperationPhase::Finished,
        ))?;
        let reopened = Transcript::open("transcripts", &dependent.id.to_string())?;
        ensure!(
            reopened.events()?.len() == 2 && reopened.pending_operations()?.is_empty(),
            "synthetic transcript did not persist"
        );
        Ok(())
    }

    fn handle(&mut self, request: Request) -> Result<Reply> {
        match request {
            Request::Probe => self.probe(),
            Request::Admit => {
                ensure!(!self.rehearse, "cannot admit a rehearsal");
                pandaemon::runtime::recovery::admit(
                    &mut self.board,
                    self.generation,
                    now_seconds()?,
                )?;
                self.admitted = true;
                Ok(Reply::Ok)
            }
            Request::Drain => {
                pandaemon::runtime::recovery::drain(&self.board, now_seconds()?)?;
                self.admitted = false;
                Ok(Reply::Ok)
            }
            Request::Show => {
                let card = self.board.get_card(1)?;
                Ok(Reply::Card(
                    self.counted_card(&card, self.board.child_counts(card.id)?)?,
                ))
            }
            Request::Board => {
                #[cfg(test)]
                if self.admitted {
                    scheduler_stop::before_board(&self.scheduler)?;
                }
                let now = now_seconds()?;
                if self.admitted && !self.rehearse {
                    self.board.recover_card_actions(now)?;
                }
                let pairs = self.board.cards_with_content()?;
                let all: Vec<_> = pairs.iter().map(|(card, _)| card.clone()).collect();
                let content: HashMap<_, _> = pairs
                    .iter()
                    .map(|(card, content)| (card.id, content))
                    .collect();
                Ok(Reply::Card(board_snapshot(&all, |card, counts| {
                    self.content_card(card, content[&card.id], now, counts)
                })?))
            }
            Request::Add {
                parent,
                title,
                actor,
                column,
            } => {
                self.require_admitted()?;
                validate_text(&title, "title", 4096)?;
                validate_text(&actor, "actor", 256)?;
                let column = parse_column(&column, false)?;
                let card =
                    self.board
                        .create_card(parent, &title, column, &Attribution::new(actor))?;
                Ok(Reply::Card(self.board_card(
                    &card,
                    now_seconds()?,
                    self.board.child_counts(card.id)?,
                )?))
            }
            Request::Update {
                id,
                expected_revision,
                title,
                pause,
                column,
                actor,
            } => {
                self.require_admitted()?;
                if let Some(title) = &title {
                    validate_text(title, "title", 4096)?;
                }
                validate_text(&actor, "actor", 256)?;
                let old = self.board.get_card(id)?;
                let edit = Edit {
                    title: title.unwrap_or(old.title),
                    pause: pause
                        .as_deref()
                        .map(parse_pause)
                        .transpose()?
                        .unwrap_or(old.pause),
                    column: column
                        .as_deref()
                        .map(|value| parse_column(value, true))
                        .transpose()?
                        .unwrap_or(old.column),
                    parent_id: old.parent_id,
                };
                let card =
                    self.board
                        .edit_card(id, expected_revision, &edit, &Attribution::new(actor))?;
                Ok(Reply::Card(self.board_card(
                    &card,
                    now_seconds()?,
                    self.board.child_counts(card.id)?,
                )?))
            }
            Request::History { id } => Ok(Reply::Card(self.history(id)?)),
            Request::Ask { id, message } => Ok(Reply::Card(self.ask(id, message)?)),
            Request::Bootstrap => {
                self.require_admitted()?;
                ensure!(!self.rehearse, "bootstrap is unavailable during rehearsal");
                Ok(Reply::Card(pandaemon::runtime::bootstrap(&mut self.board)?))
            }
            Request::Agent(payload) => {
                if payload["op"] == panda_board::card_action::OP {
                    return Ok(Reply::Card(card_action_rpc::run(
                        &mut self.board,
                        self.admitted && !self.rehearse,
                        payload,
                        now_seconds()?,
                    )));
                }
                if payload["op"] == BOARD_CHAT_OP {
                    return Ok(Reply::Card(board_chat_rpc::run(
                        &mut self.board,
                        self.admitted && !self.rehearse,
                        payload,
                    )));
                }
                if let Some(reply) =
                    spec_rpc::dispatch(&mut self.board, self.admitted && !self.rehearse, &payload)
                {
                    return Ok(Reply::Card(reply));
                }
                self.require_admitted()?;
                ensure!(!self.rehearse, "agents are unavailable during rehearsal");
                if payload["op"] == PROJECT_CREATE_OP {
                    ensure!(
                        payload.get("session").is_none(),
                        "expected an operator request"
                    );
                    let request: ProjectCreate = serde_json::from_value(payload)?;
                    validate_text(&request.title, "title", 4096)?;
                    validate_text(&request.actor, "actor", 256)?;
                    let card = self
                        .board
                        .create_paused_project(&request.title, &Attribution::new(request.actor))?;
                    return Ok(Reply::Card(card_value(&card)?));
                }
                if payload["op"] == "ordinary-card-add-v1" {
                    let request: ContentAdd = serde_json::from_value(payload)?;
                    ensure!(request.op == "ordinary-card-add-v1", "invalid operation");
                    validate_text(&request.title, "title", 4096)?;
                    validate_text(&request.actor, "actor", 256)?;
                    let column = parse_column(&request.column, false)?;
                    let patch = content_patch(request.content)?;
                    let card = self.board.create_card_with_content(
                        request.parent,
                        &request.title,
                        column,
                        &patch,
                        &Attribution::new(request.actor),
                    )?;
                    return Ok(Reply::Card(
                        json!({"id": card.id, "revision": card.revision}),
                    ));
                }
                if payload["op"] == "ordinary-card-update-v1" {
                    let request: ContentEdit = serde_json::from_value(payload)?;
                    ensure!(request.op == "ordinary-card-update-v1", "invalid operation");
                    if let Some(title) = &request.title {
                        validate_text(title, "title", 4096)?;
                    }
                    validate_text(&request.actor, "actor", 256)?;
                    let patch = content_patch(request.content)?;
                    let edit = PartialEdit {
                        title: request.title,
                        pause: request.pause.as_deref().map(parse_pause).transpose()?,
                        column: request
                            .column
                            .as_deref()
                            .map(|v| parse_column(v, true))
                            .transpose()?,
                        parent_id: None,
                    };
                    let card = self.board.edit_card_with_content(
                        request.id,
                        request.expected_revision,
                        &edit,
                        &patch,
                        &Attribution::new(request.actor),
                    )?;
                    return Ok(Reply::Card(
                        json!({"id": card.id, "revision": card.revision}),
                    ));
                }
                // Keep the request in the existing Agent envelope so the
                // stable supervisor can forward it without a protocol update.
                if payload["op"] == pandaemon::runtime::release::EVIDENCE_OP {
                    ensure!(
                        payload.get("session").is_none(),
                        "expected an operator request"
                    );
                    let id = payload["card"]
                        .as_i64()
                        .context("release card is required")?;
                    let evidence = pandaemon::runtime::release::evidence(&self.board, id)?;
                    let card = self.board.get_card(id)?;
                    return Ok(Reply::Card(
                        json!({"evidence": evidence, "card": self.board_card(
                        &card, now_seconds()?, self.board.child_counts(id)?,
                    )?}),
                    ));
                }
                Ok(Reply::Card(pandaemon::runtime::agent(
                    &mut self.board,
                    payload,
                    self.generation,
                )?))
            }
            Request::ReleaseResult {
                card,
                deployment,
                evidence,
            } => Ok(Reply::Card(
                self.release_result(card, deployment, evidence)?,
            )),
            Request::Edit {
                expected_revision,
                title,
                paused,
                actor,
            } => {
                self.require_admitted()?;
                validate_text(&title, "title", 4096)?;
                validate_text(&actor, "actor", 256)?;
                let old = self.board.get_card(1)?;
                let card = self.board.edit_card(
                    1,
                    expected_revision,
                    &Edit {
                        title,
                        column: old.column,
                        pause: if paused { Pause::Paused } else { Pause::Normal },
                        parent_id: old.parent_id,
                    },
                    &Attribution::new(actor),
                )?;
                Ok(Reply::Card(
                    self.counted_card(&card, self.board.child_counts(card.id)?)?,
                ))
            }
        }
    }
}

fn main() -> Result<()> {
    let args = Args::try_parse()?;
    // The lock is acquired before opening any board or transcript state and
    // remains held through shutdown, including while the input loop waits.
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(Path::new("writer.lock"))?;
    lock.try_lock()
        .context("another server owns the writer lock")?;
    let mut server = Server::start(args)?;
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut input = stdin.lock();
    let mut line = Vec::new();
    while let Some(oversized) = spec_rpc::request_frame(&mut input, &mut line)? {
        let reply = if oversized {
            Reply::Error("request exceeds the size limit".into())
        } else {
            match serde_json::from_slice::<Request>(&line) {
                Ok(request) => server
                    .handle(request)
                    .unwrap_or_else(|e| Reply::Error(format!("{e:#}"))),
                Err(e) => Reply::Error(format!("invalid request: {e}")),
            }
        };
        let mut bytes = serde_json::to_vec(&reply)?;
        if bytes.len() > MAX_REPLY_BYTES {
            bytes = serde_json::to_vec(&Reply::Error("response exceeds the size limit".into()))?;
        }
        out.write_all(&bytes)?;
        writeln!(out)?;
        out.flush()?;
    }
    drop(server);
    drop(lock);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(id: i64) -> Card {
        Card {
            id,
            parent_id: None,
            title: format!("{id}"),
            column: Column::Backlog,
            pause: Pause::Normal,
            revision: 1,
        }
    }

    // A JSON string with exactly `size` bytes under the existing +1 accounting.
    fn sized(size: usize) -> Value {
        json!("x".repeat(size - 3))
    }

    fn assert_snapshot_counts(result: &Value, returned: u64, total: u64, truncated: u64) {
        assert_eq!(result["cards"].as_array().unwrap().len() as u64, returned);
        assert_eq!(result["returned_cards"].as_u64(), Some(returned));
        assert_eq!(result["total_cards"].as_u64(), Some(total));
        assert_eq!(result["truncated"].as_u64(), Some(truncated));
        assert_eq!(total - returned, truncated);
    }

    #[test]
    fn empty_snapshot_uses_real_builder() -> Result<()> {
        let result = board_snapshot(&[], |_, _| unreachable!())?;
        assert_eq!(result["cards"], json!([]));
        assert_snapshot_counts(&result, 0, 0, 0);
        Ok(())
    }

    #[test]
    fn complete_snapshot_reports_returned_count() -> Result<()> {
        let all = vec![card(1), card(2)];
        let result = board_snapshot(&all, |c, _| Ok(json!(c.id)))?;
        assert_eq!(result["cards"], json!([1, 2]));
        assert_snapshot_counts(&result, 2, 2, 0);
        Ok(())
    }

    #[test]
    fn byte_boundaries_and_errors_keep_original_prefix() -> Result<()> {
        let all = vec![card(1), card(2), card(3)];
        let exact = board_snapshot(&all, |c, _| {
            Ok(match c.id {
                1 => sized(MAX_HISTORY_BYTES - 5),
                2 => json!(true), // four serialized bytes plus one
                _ => Value::Null,
            })
        })?;
        assert_eq!(exact["cards"], json!([sized(MAX_HISTORY_BYTES - 5), true]));
        assert_snapshot_counts(&exact, 2, 3, 1);
        let short = board_snapshot(&all, |c, _| {
            Ok(if c.id == 1 {
                sized(MAX_HISTORY_BYTES - 4)
            } else {
                Value::Null
            })
        })?;
        assert_eq!(short["cards"], json!([sized(MAX_HISTORY_BYTES - 4)]));
        assert_snapshot_counts(&short, 1, 3, 2);
        let err = board_snapshot(&all, |_, _| Ok(sized(MAX_HISTORY_BYTES))).unwrap_err();
        assert!(err.to_string().contains("card exceeds the response limit"));
        let err =
            board_snapshot(&all, |_, _| -> Result<Value> { bail!("render failed") }).unwrap_err();
        assert!(err.to_string().contains("render failed"));
        Ok(())
    }

    #[test]
    fn board_request_serialized_reply_contains_returned_count() -> Result<()> {
        // board_card's runtime metadata uses a relative database path. Run the
        // real handler in a child test process with an isolated working directory
        // rather than changing the process-wide cwd in the parallel test harness.
        const CHILD: &str = "PANDA_BOARD_REPLY_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let dir = tempfile::tempdir()?;
            let output = std::process::Command::new(std::env::current_exe()?)
                .current_dir(dir.path())
                .env(CHILD, "1")
                .args([
                    "--exact",
                    "tests::board_request_serialized_reply_contains_returned_count",
                    "--nocapture",
                ])
                .output()?;
            assert!(
                output.status.success(),
                "isolated board request test failed: stdout={} stderr={}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return Ok(());
        }

        let mut server = Server::start(Args {
            generation: 1,
            rehearse: false,
        })?;
        server
            .board
            .create_card(1, "second", Column::Backlog, &Attribution::new("test"))?;
        let request = serde_json::to_vec(&Request::Board)?;
        let reply = server.handle(serde_json::from_slice(&request)?)?;
        let wire = serde_json::to_vec(&reply)?;
        assert!(wire.len() <= MAX_REPLY_BYTES);
        let decoded: Reply = serde_json::from_slice(&wire)?;
        let Reply::Card(payload) = decoded else {
            bail!("board request did not return a card payload");
        };
        assert_snapshot_counts(&payload, 2, 2, 0);
        Ok(())
    }

    #[test]
    fn insertion_after_collection_does_not_change_snapshot_count() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut board = Board::open(dir.path().join("board.sqlite"))?;
        let actor = Attribution::new("test");
        let root = board.create_project("root", &actor)?;
        let all = board.cards()?;
        board.create_card(root.id, "later", Column::Backlog, &actor)?;
        assert_eq!(board.cards()?.len(), 2);
        let result = board_snapshot(&all, |c, _| card_value(c))?;
        assert_eq!(result["cards"][0]["id"], root.id);
        assert_snapshot_counts(&result, 1, 1, 0);
        Ok(())
    }
}
