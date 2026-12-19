//! Explicit, bounded board-only turns. These reservations are not worker leases.
use super::*;

pub const OP: &str = "card-action-v1";
pub const TURN_TTL_SECONDS: i64 = 300;

#[derive(Debug)]
pub struct Rejection(pub &'static str, pub &'static str);
impl std::fmt::Display for Rejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.1)
    }
}
impl std::error::Error for Rejection {}

fn require(ok: bool, code: &'static str, message: &'static str) -> Result<()> {
    if !ok {
        return Err(Rejection(code, message).into());
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Read {
        id: Id,
        #[serde(rename = "op")]
        _op: String,
    },
    Move {
        id: Id,
        revision: i64,
        actor: String,
        column: String,
        #[serde(rename = "op")]
        _op: String,
    },
    Begin {
        id: Id,
        revision: i64,
        actor: String,
        allow_paused: bool,
        #[serde(rename = "op")]
        _op: String,
    },
    Finish {
        id: Id,
        revision: i64,
        actor: String,
        attempt_id: Id,
        summary: String,
        children: Vec<Child>,
        blocked: bool,
        #[serde(rename = "op")]
        _op: String,
    },
    Interrupt {
        id: Id,
        revision: i64,
        actor: String,
        attempt_id: Id,
        #[serde(rename = "op")]
        _op: String,
    },
}
impl Request {
    fn id(&self) -> Id {
        match self {
            Self::Read { id, .. }
            | Self::Move { id, .. }
            | Self::Begin { id, .. }
            | Self::Finish { id, .. }
            | Self::Interrupt { id, .. } => *id,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Child {
    title: String,
    description: String,
    acceptance_checks: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct Snapshot {
    card: ActionCard,
    attempt: Option<Attempt>,
}

#[derive(Debug, Serialize)]
struct ActionCard {
    id: Id,
    parent_id: Id,
    revision: i64,
    title: String,
    column: &'static str,
    pause: &'static str,
    #[serde(flatten)]
    content: CardContent,
}

#[derive(Debug, Serialize)]
struct Attempt {
    id: Id,
    card_id: Id,
    base_revision: i64,
    reserved_revision: i64,
    expires_at: i64,
    status: String,
    summary: Option<String>,
    children: Vec<Id>,
    blocked: Option<bool>,
    #[serde(skip)]
    root_id: Id,
    #[serde(skip)]
    allow_paused: bool,
    #[serde(skip)]
    actor: String,
    #[serde(skip)]
    inputs: Vec<Input>,
}

const SCHEMA: &str = "
CREATE TABLE runtime_board_card_actions (
    id INTEGER PRIMARY KEY,
    card_id INTEGER NOT NULL REFERENCES cards(id),
    base_revision INTEGER NOT NULL,
    reserved_revision INTEGER NOT NULL CHECK(reserved_revision = base_revision + 1),
    expires_at INTEGER NOT NULL,
    status TEXT NOT NULL CHECK(status IN ('running','finished','expired','interrupted')),
    root_id INTEGER NOT NULL REFERENCES cards(id),
    allow_paused INTEGER NOT NULL CHECK(allow_paused IN (0,1)),
    actor TEXT NOT NULL,
    inputs TEXT NOT NULL,
    summary TEXT,
    children TEXT NOT NULL DEFAULT '[]',
    blocked INTEGER CHECK(blocked IN (0,1)),
    CHECK((status='finished') = (summary IS NOT NULL AND blocked IS NOT NULL)),
    UNIQUE(card_id, base_revision)
);
CREATE UNIQUE INDEX runtime_board_card_actions_running
    ON runtime_board_card_actions(card_id) WHERE status='running';";

pub(super) fn initialize_schema(tx: &Transaction<'_>) -> Result<()> {
    fn definitions(conn: &Connection) -> Result<Vec<(String, String)>> {
        let mut stmt = conn.prepare("SELECT name,sql FROM sqlite_schema WHERE name GLOB 'runtime_board_card_actions*' ORDER BY name")?;
        Ok(stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }
    let actual = definitions(tx)?;
    if actual.is_empty() {
        tx.execute_batch(SCHEMA)?;
    } else {
        let reference = Connection::open_in_memory()?;
        reference.execute_batch(SCHEMA)?;
        ensure!(
            actual == definitions(&reference)?,
            "incompatible card action schema"
        );
    }
    Ok(())
}

impl Board {
    /// The trusted single writer supplies the clock. No model work occurs under a DB lock.
    pub fn card_action(&mut self, request: Request, now: i64) -> Result<Snapshot> {
        let id = request.id();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (card, root) = scope(&tx, id)?;
        if let Some(attempt) = latest(&tx, id)? {
            if recover(&tx, &card, &attempt, now)? {
                // Recovery is durable even if the submitted revision is now stale.
                tx.commit()?;
                let tx = self
                    .conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)?;
                return perform(tx, request, now);
            }
        }
        apply(tx, card, root, request, now)
    }

    /// Expire interrupted work when the board is opened/refreshed, without claiming work.
    pub fn recover_card_actions(&mut self, now: i64) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ids = {
            let mut stmt = tx.prepare("SELECT card_id FROM runtime_board_card_actions WHERE status='running' ORDER BY card_id")?;
            stmt.query_map([], |row| row.get::<_, Id>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        for id in ids {
            if let Some(attempt) = latest(&tx, id)? {
                match scope(&tx, id) {
                    Ok((card, _)) => {
                        recover(&tx, &card, &attempt, now)?;
                    }
                    Err(err) if err.is::<Rejection>() => {
                        end(&tx, attempt.id, "interrupted")?;
                    }
                    Err(err) => return Err(err),
                }
            }
        }
        tx.commit()?;
        Ok(())
    }
}

fn perform(tx: Transaction<'_>, request: Request, now: i64) -> Result<Snapshot> {
    let (card, root) = scope(&tx, request.id())?;
    apply(tx, card, root, request, now)
}

fn scope(conn: &Connection, id: Id) -> Result<(Card, Card)> {
    require(
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM cards WHERE id=?1)",
            [id],
            |row| row.get(0),
        )?,
        "not_found",
        "card does not exist",
    )?;
    let card = get_card(conn, id)?;
    require(
        card.parent_id.is_some(),
        "protected_card",
        "project roots are not ordinary cards",
    )?;
    let metadata: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='runtime_meta')",
        [],
        |row| row.get(0),
    )?;
    let mut node = card.clone();
    loop {
        // The primary project has implicit development jobs even without a metadata row.
        require(
            node.id != 1
                && !spec_cards::is_operation(conn, node.id)?
                && (!metadata
                    || !conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM runtime_meta WHERE card_id=?1)",
                        [node.id],
                        |row| row.get::<_, bool>(0),
                    )?),
            "protected_card",
            "development jobs and spec operations are not ordinary cards",
        )?;
        match node.parent_id {
            Some(parent) => node = get_card(conn, parent)?,
            None => return Ok((card, node)),
        }
    }
}

fn running(conn: &Connection, id: Id) -> Result<bool> {
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM runtime_board_card_actions WHERE card_id=?1 AND status='running')", [id], |row| row.get(0))?)
}

pub(super) fn has_reservation(conn: &Connection, id: Id) -> Result<bool> {
    running(conn, id)
}

fn latest(conn: &Connection, id: Id) -> Result<Option<Attempt>> {
    let mut stmt = conn.prepare("SELECT id,base_revision,reserved_revision,expires_at,status,summary,children,blocked,root_id,allow_paused,actor,inputs FROM runtime_board_card_actions WHERE card_id=?1 ORDER BY base_revision DESC LIMIT 1")?;
    let mut rows = stmt.query([id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    Ok(Some(Attempt {
        id: row.get(0)?,
        card_id: id,
        base_revision: row.get(1)?,
        reserved_revision: row.get(2)?,
        expires_at: row.get(3)?,
        status: row.get(4)?,
        summary: row.get(5)?,
        children: serde_json::from_str(&row.get::<_, String>(6)?)?,
        blocked: row.get(7)?,
        root_id: row.get(8)?,
        allow_paused: row.get(9)?,
        actor: row.get(10)?,
        inputs: serde_json::from_str(&row.get::<_, String>(11)?)?,
    }))
}

fn lease(conn: &Connection, id: Id, now: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM claims WHERE card_id=?1 AND ended=0 AND expires_at>?2)",
        params![id, now],
        |row| row.get(0),
    )?)
}

fn end(tx: &Transaction<'_>, attempt: Id, status: &str) -> Result<()> {
    ensure!(
        tx.execute(
            "UPDATE runtime_board_card_actions SET status=?1 WHERE id=?2 AND status='running'",
            params![status, attempt]
        )? == 1,
        "missing running card action"
    );
    Ok(())
}

fn recover(tx: &Transaction<'_>, card: &Card, attempt: &Attempt, now: i64) -> Result<bool> {
    if attempt.status != "running" {
        return Ok(false);
    }
    let leased = lease(tx, card.id, now)?;
    let expired = now >= attempt.expires_at;
    let interrupted =
        card.revision != attempt.reserved_revision || card.column != Column::InProgress || leased;
    if !expired && !interrupted {
        return Ok(false);
    }
    if card.column == Column::InProgress && !leased {
        transition(
            tx,
            card,
            Column::Blocked,
            &attempt.actor,
            "recover interrupted card turn",
        )?;
    }
    end(
        tx,
        attempt.id,
        if expired { "expired" } else { "interrupted" },
    )?;
    Ok(true)
}

fn transition(
    tx: &Transaction<'_>,
    card: &Card,
    column: Column,
    actor: &str,
    reason: &str,
) -> Result<Card> {
    let next = card
        .revision
        .checked_add(1)
        .context("card revision overflow")?;
    ensure!(
        tx.execute(
            "UPDATE cards SET column_name=?1,revision=?2 WHERE id=?3 AND revision=?4",
            params![column.as_str(), next, card.id, card.revision]
        )? == 1,
        "card action revision conflict"
    );
    let card = get_card(tx, card.id)?;
    save_revision(
        tx,
        &card,
        &Attribution {
            actor: actor.into(),
            reason: Some(reason.into()),
            origin: Some(OP.into()),
        },
    )?;
    Ok(card)
}

fn text(value: &str, limit: usize, required: bool) -> bool {
    value.len() <= limit && !value.contains('\0') && (!required || !value.trim().is_empty())
}

fn check_start(card: &Card, attempt: Option<&Attempt>) -> Result<()> {
    require(
        !attempt.is_some_and(|a| a.status == "running"),
        "active_attempt",
        "card already has a running turn",
    )?;
    require(
        matches!(
            card.column,
            Column::Ideas | Column::Backlog | Column::Blocked | Column::Ready
        ),
        "invalid_column",
        "only inactive ordinary cards can be moved or started",
    )
}

fn gates(conn: &Connection, card: &Card, root: &Card, allow_paused: bool) -> Result<()> {
    let mut node = card.clone();
    loop {
        require(
            node.pause != Pause::Paused || (node.id == root.id && allow_paused),
            "paused",
            "card or its project is paused",
        )?;
        let Some(parent) = node.parent_id else { break };
        node = get_card(conn, parent)?;
    }
    let mut reasons = Vec::new();
    dependency_reasons(conn, card.id, &mut reasons)?;
    require(
        reasons.is_empty(),
        "dependencies",
        "card has unsatisfied dependencies",
    )
}

fn edit_gates(
    tx: &Transaction<'_>,
    card: &Card,
    revision: i64,
    actor: &str,
    now: i64,
) -> Result<()> {
    require(text(actor, 256, true), "invalid_input", "invalid actor")?;
    require(
        card.revision == revision,
        "stale_revision",
        "card changed; read again before retrying",
    )?;
    require(
        !lease(tx, card.id, now)?,
        "active_lease",
        "card has an active worker lease",
    )
}

fn reservation(
    attempt: Option<Attempt>,
    card: &Card,
    root: &Card,
    actor: &str,
    attempt_id: Id,
    now: i64,
) -> Result<Attempt> {
    attempt
        .filter(|a| {
            a.id == attempt_id
                && a.status == "running"
                && a.reserved_revision == card.revision
                && now < a.expires_at
                && a.actor == actor
                && a.root_id == root.id
                && card.column == Column::InProgress
        })
        .ok_or_else(|| {
            Rejection(
                "invalid_attempt",
                "turn is not the current reservation for this card and actor",
            )
            .into()
        })
}

fn apply(
    tx: Transaction<'_>,
    mut card: Card,
    root: Card,
    request: Request,
    now: i64,
) -> Result<Snapshot> {
    let id = card.id;
    let attempt = latest(&tx, id)?;
    match request {
        Request::Read { .. } => {}
        Request::Move {
            revision,
            actor,
            column,
            ..
        } => {
            edit_gates(&tx, &card, revision, &actor, now)?;
            check_start(&card, attempt.as_ref())?;
            let column = Column::parse(&column)
                .ok()
                .filter(|c| {
                    matches!(
                        c,
                        Column::Ideas | Column::Backlog | Column::Blocked | Column::Ready
                    )
                })
                .ok_or(Rejection(
                    "invalid_column",
                    "destination must be ideas, backlog, blocked, or ready",
                ))?;
            if column == Column::Ready {
                gates(&tx, &card, &root, false)?;
            }
            card = transition(&tx, &card, column, &actor, "move ordinary card")?;
        }
        Request::Begin {
            revision,
            actor,
            allow_paused,
            ..
        } => {
            edit_gates(&tx, &card, revision, &actor, now)?;
            check_start(&card, attempt.as_ref())?;
            gates(&tx, &card, &root, allow_paused)?;
            let expires = now
                .checked_add(TURN_TTL_SECONDS)
                .context("card action expiry overflow")?;
            let inputs = serde_json::to_string(&resolved_inputs(&tx, id)?)?;
            card = transition(
                &tx,
                &card,
                Column::InProgress,
                &actor,
                "reserve one ordinary card turn",
            )?;
            tx.execute("INSERT INTO runtime_board_card_actions(card_id,base_revision,reserved_revision,expires_at,status,root_id,allow_paused,actor,inputs) VALUES(?1,?2,?3,?4,'running',?5,?6,?7,?8)", params![id, revision, card.revision, expires, root.id, allow_paused && root.pause == Pause::Paused, actor, inputs])?;
        }
        Request::Finish {
            revision,
            actor,
            attempt_id,
            summary,
            children,
            blocked,
            ..
        } => {
            edit_gates(&tx, &card, revision, &actor, now)?;
            let attempt = reservation(attempt, &card, &root, &actor, attempt_id, now)?;
            gates(&tx, &card, &root, attempt.allow_paused)?;
            require(
                attempt.inputs == resolved_inputs(&tx, id)?,
                "dependencies",
                "a dependency delivery changed during this turn",
            )?;
            validate_result(&summary, &children)?;
            let a = Attribution {
                actor: actor.clone(),
                reason: Some("propose child idea for human review".into()),
                origin: Some(OP.into()),
            };
            let mut child_ids = Vec::new();
            for child in children {
                let patch = ContentPatch {
                    description: ContentUpdate::Set(child.description),
                    acceptance_checks: ContentUpdate::Set(child.acceptance_checks),
                };
                child_ids.push(
                    create_in(
                        &tx,
                        Some(id),
                        &child.title,
                        Column::Ideas,
                        Pause::Inherit,
                        &patch,
                        &a,
                    )?
                    .id,
                );
            }
            card = transition(
                &tx,
                &card,
                if blocked {
                    Column::Blocked
                } else {
                    Column::Ideas
                },
                &actor,
                "record ordinary card turn for human review",
            )?;
            ensure!(tx.execute("UPDATE runtime_board_card_actions SET status='finished',summary=?1,children=?2,blocked=?3 WHERE id=?4 AND status='running'", params![summary, serde_json::to_string(&child_ids)?, blocked, attempt_id])? == 1, "missing running card action");
        }
        Request::Interrupt {
            revision,
            actor,
            attempt_id,
            ..
        } => {
            edit_gates(&tx, &card, revision, &actor, now)?;
            reservation(attempt, &card, &root, &actor, attempt_id, now)?;
            card = transition(
                &tx,
                &card,
                Column::Blocked,
                &actor,
                "interrupt ordinary card turn; review before retrying",
            )?;
            end(&tx, attempt_id, "interrupted")?;
        }
    }
    let snapshot = Snapshot {
        card: ActionCard {
            id,
            parent_id: card.parent_id.context("ordinary card must have a parent")?,
            revision: card.revision,
            title: card.title,
            column: card.column.as_str(),
            pause: card.pause.as_str(),
            content: read_content(&tx, id)?,
        },
        attempt: latest(&tx, id)?,
    };
    tx.commit()?;
    Ok(snapshot)
}

fn validate_result(summary: &str, children: &[Child]) -> Result<()> {
    require(
        text(summary, 8192, true) && children.len() <= 12,
        "invalid_input",
        "result requires a bounded summary and at most 12 child ideas",
    )?;
    for child in children {
        let mut seen = HashSet::new();
        require(
            text(&child.title, 512, true)
                && text(&child.description, 4096, false)
                && (1..=16).contains(&child.acceptance_checks.len())
                && child
                    .acceptance_checks
                    .iter()
                    .all(|check| text(check, 1024, true) && seen.insert(check.trim())),
            "invalid_input",
            "child ideas require a bounded title, description, and 1 to 16 distinct acceptance checks",
        )?;
    }
    Ok(())
}
