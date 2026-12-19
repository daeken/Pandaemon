//! Operator conversation storage. Conversation versions are independent of card
//! revisions. A proposal may be consumed only alongside creation of its card.
use super::{
    Attribution, Board, Column, ContentPatch, ContentUpdate, CreateConflict, Id, Pause, create_in,
    spec_cards,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

pub const MAX_MESSAGE_BYTES: usize = 8192;
pub const MAX_TITLE_BYTES: usize = 200;
pub const MAX_DESCRIPTION_BYTES: usize = 8192;
pub const MAX_CHECKS: usize = 20;
pub const MAX_CHECK_BYTES: usize = 1000;
pub const MAX_ACTOR_BYTES: usize = 128;
pub const HISTORY_TURNS: i64 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalKind {
    Project,
    Idea,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    pub kind: ProposalKind,
    pub title: String,
    pub description: String,
    pub acceptance_checks: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub scope: Id,
    pub version: i64,
    pub messages: Vec<Message>,
    pub proposal: Option<Proposal>,
    /// The most recent confirmation receipt, cleared by the next append.
    pub created_id: Option<Id>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatError {
    InvalidInput(&'static str),
    ScopeNotFound,
    StaleVersion,
    NoProposal,
    DuplicateProject,
    ForbiddenParent,
}

impl ChatError {
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidInput(_) => "invalid_input",
            Self::ScopeNotFound => "scope_not_found",
            Self::StaleVersion => "stale_version",
            Self::NoProposal => "no_proposal",
            Self::DuplicateProject => "duplicate_project",
            Self::ForbiddenParent => "forbidden",
        }
    }
}

impl std::fmt::Display for ChatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidInput(detail) => detail,
            Self::ScopeNotFound => "board chat card does not exist",
            Self::StaleVersion => "board chat changed; read again before retrying",
            Self::NoProposal => "there is no pending board chat proposal",
            Self::DuplicateProject => "a top-level project with this title already exists",
            Self::ForbiddenParent => "spec operation cards cannot have children",
        })
    }
}
impl std::error::Error for ChatError {}

// Scope 0 is virtual, so scope cannot directly reference cards.id. Every API
// operation checks positive scopes against cards inside its transaction.
const SCHEMA: &str = "
    CREATE TABLE runtime_board_chat_heads (
        scope INTEGER PRIMARY KEY CHECK(scope >= 0),
        version INTEGER NOT NULL CHECK(version > 0),
        proposal TEXT,
        created_id INTEGER REFERENCES cards(id) ON DELETE SET NULL,
        CHECK(proposal IS NULL OR created_id IS NULL)
    );
    CREATE TABLE runtime_board_chat_turns (
        scope INTEGER NOT NULL REFERENCES runtime_board_chat_heads(scope),
        version INTEGER NOT NULL CHECK(version > 0),
        user_text TEXT NOT NULL,
        assistant_text TEXT NOT NULL,
        PRIMARY KEY(scope, version)
    ) WITHOUT ROWID;";

// Older releases deliberately skip runtime_* tables. This release recognizes
// the chat extension if present, but does not install it during Board::open.
pub(super) fn validate_schema(conn: &Connection) -> Result<()> {
    fn definitions(conn: &Connection) -> Result<Vec<(String, String)>> {
        let mut stmt = conn.prepare(
            "SELECT name,sql FROM sqlite_schema WHERE name GLOB 'runtime_board_chat_*' ORDER BY name",
        )?;
        Ok(stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }
    let actual = definitions(conn)?;
    if !actual.is_empty() {
        let reference = Connection::open_in_memory()?;
        reference.execute_batch(SCHEMA)?;
        ensure!(
            actual == definitions(&reference)?,
            "incompatible board chat schema"
        );
    }
    Ok(())
}

impl Board {
    pub fn read_board_chat(&mut self, scope: Id) -> Result<Snapshot> {
        // Head, scope and turns must all be read from the same SQLite snapshot.
        let tx = self.conn.transaction()?;
        validate_scope(&tx, scope)?;
        let (version, proposal, created_id) = read_head(&tx, scope)?;
        let snapshot = snapshot(&tx, scope, version, proposal, created_id)?;
        tx.commit()?;
        Ok(snapshot)
    }

    pub fn append_board_chat(
        &mut self,
        scope: Id,
        version: i64,
        user: &str,
        assistant: &str,
        proposal: Option<&Proposal>,
    ) -> Result<Snapshot> {
        validate_version(version)?;
        validate_text(user, MAX_MESSAGE_BYTES, false, "invalid user text")?;
        validate_text(
            assistant,
            MAX_MESSAGE_BYTES,
            false,
            "invalid assistant text",
        )?;
        if let Some(proposal) = proposal {
            validate_proposal(scope, proposal)?;
        }
        let proposal_json = proposal.map(serde_json::to_string).transpose()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        validate_scope(&tx, scope)?;
        let (current, _, _) = read_head(&tx, scope)?;
        let next = next_version(current, version)?;
        if scope > 0 && proposal.is_some() && spec_cards::is_operation(&tx, scope)? {
            return Err(ChatError::ForbiddenParent.into());
        }
        // First successful append installs additive storage; old or unused
        // boards remain unchanged, including on a read of empty history.
        if !has_schema(&tx)? {
            tx.execute_batch(SCHEMA)?;
        }
        tx.execute(
            "INSERT INTO runtime_board_chat_heads(scope,version,proposal) VALUES(?1,?2,?3)
             ON CONFLICT(scope) DO UPDATE SET version=excluded.version,proposal=excluded.proposal,created_id=NULL",
            params![scope, next, proposal_json],
        )?;
        tx.execute(
            "INSERT INTO runtime_board_chat_turns(scope,version,user_text,assistant_text) VALUES(?1,?2,?3,?4)",
            params![scope, next, user, assistant],
        )?;
        let snapshot = snapshot(&tx, scope, next, proposal.cloned(), None)?;
        tx.commit()?;
        Ok(snapshot)
    }

    pub fn confirm_board_chat(&mut self, scope: Id, version: i64, actor: &str) -> Result<Snapshot> {
        validate_version(version)?;
        validate_text(actor, MAX_ACTOR_BYTES, false, "invalid actor")?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        validate_scope(&tx, scope)?;
        let (current, proposal, _) = read_head(&tx, scope)?;
        let next = next_version(current, version)?;
        let proposal = proposal.ok_or(ChatError::NoProposal)?;
        validate_proposal(scope, &proposal)?;
        let (parent, column, pause, patch) = match proposal.kind {
            ProposalKind::Project => (
                None,
                Column::Backlog,
                Pause::Paused,
                ContentPatch::default(),
            ),
            ProposalKind::Idea => (
                Some(scope),
                Column::Ideas,
                Pause::Inherit,
                ContentPatch {
                    description: ContentUpdate::Set(proposal.description),
                    acceptance_checks: ContentUpdate::Set(proposal.acceptance_checks),
                },
            ),
        };
        let created = create_in(
            &tx,
            parent,
            &proposal.title,
            column,
            pause,
            &patch,
            &Attribution::new(actor),
        )
        .map_err(|cause| match cause.downcast_ref::<CreateConflict>() {
            Some(CreateConflict::DuplicateProject) => ChatError::DuplicateProject.into(),
            Some(CreateConflict::SpecParent) => ChatError::ForbiddenParent.into(),
            None => cause,
        })?;
        let changed = tx.execute(
            "UPDATE runtime_board_chat_heads SET version=?2,proposal=NULL,created_id=?3 WHERE scope=?1",
            params![scope, next, created.id],
        )?;
        ensure!(changed == 1, "confirmation receipt was not stored");
        let snapshot = snapshot(&tx, scope, next, None, Some(created.id))?;
        tx.commit()?;
        Ok(snapshot)
    }
}

fn has_schema(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='runtime_board_chat_heads')",
        [],
        |row| row.get(0),
    )?)
}

fn read_head(conn: &Connection, scope: Id) -> Result<(i64, Option<Proposal>, Option<Id>)> {
    if !has_schema(conn)? {
        return Ok((0, None, None));
    }
    let head: Option<(i64, Option<String>, Option<Id>)> = conn
        .query_row(
            "SELECT version,proposal,created_id FROM runtime_board_chat_heads WHERE scope=?1",
            [scope],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let (version, proposal, created_id) = head.unwrap_or_default();
    let proposal = proposal.as_deref().map(serde_json::from_str).transpose()?;
    Ok((version, proposal, created_id))
}

fn snapshot(
    conn: &Connection,
    scope: Id,
    version: i64,
    proposal: Option<Proposal>,
    created_id: Option<Id>,
) -> Result<Snapshot> {
    let mut messages = Vec::new();
    if version != 0 {
        let mut stmt = conn.prepare(
            "SELECT user_text,assistant_text FROM
                (SELECT version,user_text,assistant_text FROM runtime_board_chat_turns
                 WHERE scope=?1 ORDER BY version DESC LIMIT ?2)
             ORDER BY version ASC",
        )?;
        let mut rows = stmt.query(params![scope, HISTORY_TURNS])?;
        while let Some(row) = rows.next()? {
            messages.push(Message {
                role: Role::User,
                text: row.get(0)?,
            });
            messages.push(Message {
                role: Role::Assistant,
                text: row.get(1)?,
            });
        }
    }
    Ok(Snapshot {
        scope,
        version,
        messages,
        proposal,
        created_id,
    })
}

fn validate_scope(conn: &Connection, scope: Id) -> Result<()> {
    ensure!(
        scope >= 0,
        ChatError::InvalidInput("scope must be nonnegative")
    );
    if scope != 0 {
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM cards WHERE id=?1)",
            [scope],
            |row| row.get(0),
        )?;
        ensure!(exists, ChatError::ScopeNotFound);
    }
    Ok(())
}

fn validate_version(version: i64) -> Result<()> {
    ensure!(
        version >= 0,
        ChatError::InvalidInput("version must be nonnegative")
    );
    Ok(())
}

fn next_version(current: i64, expected: i64) -> Result<i64> {
    ensure!(current == expected, ChatError::StaleVersion);
    current
        .checked_add(1)
        .context("board chat version overflow")
}

fn validate_proposal(scope: Id, proposal: &Proposal) -> Result<()> {
    validate_text(
        &proposal.title,
        MAX_TITLE_BYTES,
        false,
        "invalid proposal title",
    )?;
    match proposal.kind {
        ProposalKind::Project => ensure!(
            scope == 0 && proposal.description.is_empty() && proposal.acceptance_checks.is_empty(),
            ChatError::InvalidInput("workspace proposals must be title-only projects"),
        ),
        ProposalKind::Idea => ensure!(
            scope > 0,
            ChatError::InvalidInput("idea proposals require an exact card scope"),
        ),
    }
    validate_text(
        &proposal.description,
        MAX_DESCRIPTION_BYTES,
        true,
        "invalid proposal description",
    )?;
    ensure!(
        proposal.acceptance_checks.len() <= MAX_CHECKS,
        ChatError::InvalidInput("too many acceptance checks")
    );
    for check in &proposal.acceptance_checks {
        validate_text(check, MAX_CHECK_BYTES, false, "invalid acceptance check")?;
    }
    Ok(())
}

fn validate_text(text: &str, max: usize, allow_blank: bool, detail: &'static str) -> Result<()> {
    // Excluding the ASCII controls that require six-byte JSON escapes bounds the
    // serialized reply (even at maximum history and proposal sizes) below 900k.
    ensure!(
        text.len() <= max
            && (allow_blank || !text.trim().is_empty())
            && !text
                .bytes()
                .any(|b| b.is_ascii_control() && !matches!(b, b'\t' | b'\n' | b'\r')),
        ChatError::InvalidInput(detail),
    );
    Ok(())
}
