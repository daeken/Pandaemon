//! Durable cards, dependency resolution, and fenced work-product publication.
//!
//! All times supplied to this API are Unix seconds from a trusted scheduler clock.
//! Operations that change state are serialized with SQLite write transactions.
use anyhow::{Context, Result, anyhow, bail, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    time::Duration,
};

pub mod board_chat;
pub mod card_action;
pub mod spec_cards;
pub mod spec_proposal;

pub type Id = i64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Column {
    Ideas,
    Backlog,
    Ready,
    InProgress,
    Blocked,
    Done,
}
impl Column {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ideas => "ideas",
            Self::Backlog => "backlog",
            Self::Ready => "ready",
            Self::InProgress => "in_progress",
            Self::Blocked => "blocked",
            Self::Done => "done",
        }
    }
    fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "ideas" => Self::Ideas,
            "backlog" => Self::Backlog,
            "ready" => Self::Ready,
            "in_progress" => Self::InProgress,
            "blocked" => Self::Blocked,
            "done" => Self::Done,
            _ => bail!("unknown column {s}"),
        })
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Pause {
    Inherit,
    Paused,
    Normal,
    High,
}
impl Pause {
    fn as_str(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::Paused => "paused",
            Self::Normal => "normal",
            Self::High => "high",
        }
    }
    fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "inherit" => Self::Inherit,
            "paused" => Self::Paused,
            "normal" => Self::Normal,
            "high" => Self::High,
            _ => bail!("unknown pause setting {s}"),
        })
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Card {
    pub id: Id,
    pub parent_id: Option<Id>,
    pub title: String,
    pub column: Column,
    pub pause: Pause,
    pub revision: i64,
}

/// Board-owned ordinary card content. Missing content rows read as these empty defaults.
/// This is separate from runtime feature briefs and is not part of card history.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardContent {
    pub description: String,
    pub acceptance_checks: Vec<String>,
}

/// An independent update to a content field. Omission (`Default`) keeps the field;
/// on creation both Keep and Clear select the empty default.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ContentUpdate<T> {
    #[default]
    Keep,
    Set(T),
    Clear,
}

/// Independent field updates for card creation or revision-checked editing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ContentPatch {
    pub description: ContentUpdate<String>,
    pub acceptance_checks: ContentUpdate<Vec<String>>,
}

impl ContentPatch {
    fn apply(&self, content: &mut CardContent) {
        match &self.description {
            ContentUpdate::Keep => {}
            ContentUpdate::Set(value) => content.description = value.clone(),
            ContentUpdate::Clear => content.description.clear(),
        }
        match &self.acceptance_checks {
            ContentUpdate::Keep => {}
            ContentUpdate::Set(value) => content.acceptance_checks = value.clone(),
            ContentUpdate::Clear => content.acceptance_checks.clear(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attribution {
    pub actor: String,
    pub reason: Option<String>,
    pub origin: Option<String>,
}
impl Attribution {
    pub fn new(actor: impl Into<String>) -> Self {
        Self {
            actor: actor.into(),
            reason: None,
            origin: None,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edit {
    pub title: String,
    pub column: Column,
    pub pause: Pause,
    pub parent_id: Option<Id>,
}
/// Optional ordinary fields for an atomic mixed edit; omitted values are
/// resolved under the transaction's write lock.
#[derive(Debug, Clone, Default)]
pub struct PartialEdit {
    pub title: Option<String>,
    pub column: Option<Column>,
    pub pause: Option<Pause>,
    pub parent_id: Option<Option<Id>>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revision {
    pub card: Card,
    pub dependencies: Vec<Dependency>,
    pub attribution: Attribution,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Dependency {
    Completion(Id),
    Delivery { card_id: Id, name: String },
    Subtree(Id),
}
/// A new card in an atomic graph seed. `New` references use zero-based indices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedCard {
    pub parent: SeedParent,
    pub title: String,
    pub column: Column,
    pub pause: Pause,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SeedParent {
    Root,
    Existing(Id),
    New(usize),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SeedTarget {
    Existing(Id),
    New(usize),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SeedDependencyKind {
    Completion,
    Delivery(String),
    Subtree,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedDependency {
    pub card: usize,
    pub target: SeedTarget,
    pub kind: SeedDependencyKind,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Input {
    pub product_id: Id,
    pub revision: i64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub card_id: Id,
    pub generation: i64,
    pub worker: String,
    pub card_revision: i64,
    pub expires_at: i64,
    pub inputs: Vec<Input>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    pub generation: i64,
    pub worker: String,
    pub card_revision: i64,
    pub expires_at: i64,
    pub heartbeat_at: i64,
    pub progress_at: i64,
    pub ended: bool,
    pub inputs: Vec<Input>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Product {
    pub id: Id,
    pub revision: i64,
    pub card_id: Id,
    pub name: String,
    pub kind: String,
    pub creator: String,
    pub payload: String,
    pub criteria: String,
    pub inputs: Vec<Input>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Eligibility {
    pub eligible: bool,
    pub reasons: Vec<String>,
}

pub struct Board {
    conn: Connection,
}
impl Board {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;")?;
        initialize_schema(&mut conn)?;
        conn.execute_batch("PRAGMA journal_mode=WAL;")?;
        Ok(Self { conn })
    }
    /// A transactionally consistent SQLite backup, including committed WAL content.
    pub fn backup(&self, path: impl AsRef<Path>) -> Result<()> {
        let mut dest = Connection::open(path)?;
        let backup = rusqlite::backup::Backup::new(&self.conn, &mut dest)?;
        backup.run_to_completion(100, Duration::from_millis(10), None)?;
        Ok(())
    }
    pub fn create_project(&mut self, title: &str, attribution: &Attribution) -> Result<Card> {
        self.create(
            None,
            title,
            Column::Backlog,
            Pause::Normal,
            &ContentPatch::default(),
            attribution,
        )
    }
    /// Create an independent Backlog root, paused from its first revision.
    pub fn create_paused_project(
        &mut self,
        title: &str,
        attribution: &Attribution,
    ) -> Result<Card> {
        self.create(
            None,
            title,
            Column::Backlog,
            Pause::Paused,
            &ContentPatch::default(),
            attribution,
        )
    }
    pub fn create_card(
        &mut self,
        parent_id: Id,
        title: &str,
        column: Column,
        attribution: &Attribution,
    ) -> Result<Card> {
        self.create_card_with_content(
            parent_id,
            title,
            column,
            &ContentPatch::default(),
            attribution,
        )
    }
    /// Atomically create an ordinary card, initial content and revision 1.
    /// On creation Keep and Clear mean an empty description or empty checks.
    /// Set stores values exactly, including whitespace, duplicates and order.
    pub fn create_card_with_content(
        &mut self,
        parent_id: Id,
        title: &str,
        column: Column,
        patch: &ContentPatch,
        attribution: &Attribution,
    ) -> Result<Card> {
        ensure!(
            !matches!(column, Column::Done | Column::InProgress),
            "new card cannot already be running or done"
        );
        self.create(
            Some(parent_id),
            title,
            column,
            Pause::Inherit,
            patch,
            attribution,
        )
    }
    fn create(
        &mut self,
        parent_id: Option<Id>,
        title: &str,
        column: Column,
        pause: Pause,
        patch: &ContentPatch,
        a: &Attribution,
    ) -> Result<Card> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = create_in(&tx, parent_id, title, column, pause, patch, a)?;
        tx.commit()?;
        Ok(card)
    }
    /// Atomically create a graph. Parents and prerequisites may reference existing
    /// cards or any zero-based index in `cards`, including a later index.
    pub fn seed_graph(
        &mut self,
        cards: &[SeedCard],
        dependencies: &[SeedDependency],
        attribution: &Attribution,
    ) -> Result<Vec<Card>> {
        self.seed_graph_with(cards, dependencies, attribution, |_, _| Ok(()))
    }
    /// Persist the owning runtime's metadata alongside a graph. The callback
    /// must only use the supplied transaction and leave its lifecycle to Board.
    pub fn seed_graph_with(
        &mut self,
        cards: &[SeedCard],
        dependencies: &[SeedDependency],
        attribution: &Attribution,
        register: impl FnOnce(&rusqlite::Transaction<'_>, &[Card]) -> Result<()>,
    ) -> Result<Vec<Card>> {
        ensure!(!attribution.actor.trim().is_empty(), "actor is required");
        for card in cards {
            ensure!(!card.title.trim().is_empty(), "title is required");
            ensure!(
                !matches!(card.column, Column::Done | Column::InProgress),
                "new card cannot already be running or done"
            );
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Resolve existing references before allocating IDs for the new graph.
        for card in cards {
            if let SeedParent::Existing(id) = card.parent {
                get_card(&tx, id)?;
                ensure!(
                    !spec_cards::is_operation(&tx, id)?,
                    "spec operation cards cannot have children"
                );
            }
        }
        for dependency in dependencies {
            if let SeedTarget::Existing(id) = dependency.target {
                get_card(&tx, id)?;
                ensure!(
                    !spec_cards::is_operation(&tx, id)?,
                    "spec operation cards cannot serve as work dependencies"
                );
            }
        }
        let mut ids = Vec::with_capacity(cards.len());
        for card in cards {
            tx.execute(
                "INSERT INTO cards(parent_id,title,column_name,pause,revision) VALUES(NULL,?1,?2,?3,1)",
                params![card.title, card.column.as_str(), card.pause.as_str()],
            )?;
            ids.push(tx.last_insert_rowid());
        }
        let resolve = |target: &SeedTarget| -> Result<Id> {
            match target {
                SeedTarget::Existing(id) => {
                    get_card(&tx, *id)?;
                    Ok(*id)
                }
                SeedTarget::New(index) => {
                    ids.get(*index).copied().context("invalid new card index")
                }
            }
        };
        for (index, card) in cards.iter().enumerate() {
            let parent = match &card.parent {
                SeedParent::Root => None,
                SeedParent::Existing(id) => Some(resolve(&SeedTarget::Existing(*id))?),
                SeedParent::New(index) => Some(resolve(&SeedTarget::New(*index))?),
            };
            tx.execute(
                "UPDATE cards SET parent_id=?1 WHERE id=?2",
                params![parent, ids[index]],
            )?;
        }
        for dependency in dependencies {
            let card_id = *ids
                .get(dependency.card)
                .context("invalid dependent card index")?;
            let target = resolve(&dependency.target)?;
            let (kind, name) = match &dependency.kind {
                SeedDependencyKind::Completion => ("completion", ""),
                SeedDependencyKind::Subtree => ("subtree", ""),
                SeedDependencyKind::Delivery(name) => {
                    ensure!(!name.trim().is_empty(), "delivery name required");
                    ("delivery", name.as_str())
                }
            };
            tx.execute(
                "INSERT INTO dependencies(card_id,target_id,kind,name) VALUES(?1,?2,?3,?4)",
                params![card_id, target, kind, name],
            )?;
        }
        validate_graph(&tx)?;
        let mut result = Vec::with_capacity(ids.len());
        for id in ids {
            let card = get_card(&tx, id)?;
            save_revision(&tx, &card, attribution)?;
            result.push(card);
        }
        register(&tx, &result)?;
        tx.commit()?;
        Ok(result)
    }
    /// Return all cards in stable creation order.
    pub fn cards(&self) -> Result<Vec<Card>> {
        // A single statement reads parent links and columns from one SQLite
        // snapshot even when another connection edits the board concurrently.
        let mut statement = self.conn.prepare(
            "SELECT id,parent_id,title,column_name,pause,revision FROM cards ORDER BY id",
        )?;
        let mut rows = statement.query([])?;
        let mut cards = Vec::new();
        while let Some(row) = rows.next()? {
            let column: String = row.get(3)?;
            let pause: String = row.get(4)?;
            cards.push(Card {
                id: row.get(0)?,
                parent_id: row.get(1)?,
                title: row.get(2)?,
                column: Column::parse(&column)?,
                pause: Pause::parse(&pause)?,
                revision: row.get(5)?,
            });
        }
        Ok(cards)
    }
    /// Return cards and ordinary content from the same SQLite statement snapshot.
    pub fn cards_with_content(&self) -> Result<Vec<(Card, CardContent)>> {
        let mut statement = self.conn.prepare(
            "SELECT c.id,c.parent_id,c.title,c.column_name,c.pause,c.revision,x.description,x.acceptance_checks FROM cards c LEFT JOIN runtime_board_card_content x ON x.card_id=c.id ORDER BY c.id",
        )?;
        let mut rows = statement.query([])?;
        let mut result = Vec::new();
        while let Some(row) = rows.next()? {
            let column: String = row.get(3)?;
            let pause: String = row.get(4)?;
            result.push((
                Card {
                    id: row.get(0)?,
                    parent_id: row.get(1)?,
                    title: row.get(2)?,
                    column: Column::parse(&column)?,
                    pause: Pause::parse(&pause)?,
                    revision: row.get(5)?,
                },
                decode_content(row.get(6)?, row.get(7)?)?,
            ));
        }
        Ok(result)
    }
    /// Return (completed, total) direct children, excluding Ideas.
    /// A missing parent or a database read failure is an error, not an empty board.
    pub fn child_counts(&self, id: Id) -> Result<(usize, usize)> {
        let (completed, total): (i64, i64) = self
            .conn
            .query_row(
                "SELECT COUNT(CASE WHEN c.column_name='done' THEN 1 END),
                    COUNT(CASE WHEN c.column_name!='ideas' THEN 1 END)
             FROM cards AS p LEFT JOIN cards AS c ON c.parent_id=p.id
             WHERE p.id=?1 GROUP BY p.id",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .with_context(|| format!("read child counts for card {id}"))?;
        Ok((usize::try_from(completed)?, usize::try_from(total)?))
    }
    /// Count explicitly blocked strict descendants, traversing every branch.
    pub fn blocked_descendants(&self, id: Id) -> Result<usize> {
        get_card(&self.conn, id)?;
        let count: i64 = self.conn.query_row(
            "WITH RECURSIVE descendants(id) AS (
                SELECT id FROM cards WHERE parent_id=?1
                UNION ALL
                SELECT cards.id FROM cards JOIN descendants ON cards.parent_id=descendants.id
            )
            SELECT COUNT(*) FROM descendants JOIN cards USING(id) WHERE cards.column_name='blocked'",
            [id], |row| row.get(0),
        )?;
        usize::try_from(count).context("blocked descendant count out of range")
    }
    /// Return currently eligible cards in stable creation order. Claiming still
    /// rechecks eligibility atomically against concurrent changes.
    pub fn eligible_cards(&self, now: i64) -> Result<Vec<Card>> {
        self.cards()?
            .into_iter()
            .filter_map(|card| match eligibility(&self.conn, card.id, now) {
                Ok(result) if result.eligible => Some(Ok(card)),
                Ok(_) => None,
                Err(error) => Some(Err(error)),
            })
            .collect()
    }
    pub fn get_card(&self, id: Id) -> Result<Card> {
        get_card(&self.conn, id)
    }
    /// Read card and content from one SQLite statement/snapshot. A missing row
    /// means empty defaults; a missing card or malformed content is an error.
    pub fn card_with_content(&self, id: Id) -> Result<(Card, CardContent)> {
        let (parent_id, title, column, pause, revision, description, checks):
            (Option<Id>, String, String, String, i64, Option<String>, Option<String>) =
            self.conn.query_row(
                "SELECT c.parent_id,c.title,c.column_name,c.pause,c.revision,x.description,x.acceptance_checks
                 FROM cards c LEFT JOIN runtime_board_card_content x ON x.card_id=c.id WHERE c.id=?1",
                [id],
                |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?)),
            ).with_context(|| format!("card {id} not found or content unreadable"))?;
        let content = decode_content(description, checks)?;
        Ok((
            Card {
                id,
                parent_id,
                title,
                column: Column::parse(&column)?,
                pause: Pause::parse(&pause)?,
                revision,
            },
            content,
        ))
    }
    /// Apply independent content updates to a non-project card and record one
    /// attributed revision. Runtime briefs and products are not editable here.
    /// Keep preserves a field, Set replaces it and Clear restores its empty
    /// default. Even a no-op patch increments the revision and fences old claims.
    /// Existing history records card/dependency snapshots, not content history.
    pub fn edit_card_content(
        &mut self,
        id: Id,
        expected_revision: i64,
        patch: &ContentPatch,
        a: &Attribution,
    ) -> Result<Card> {
        ensure!(!a.actor.trim().is_empty(), "actor is required");
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old = get_card(&tx, id)?;
        ensure!(old.parent_id.is_some(), "projects do not have card content");
        ensure!(
            !spec_cards::is_operation(&tx, id)?,
            "spec operation cards can only be changed by approval"
        );
        ensure!(old.revision == expected_revision, "revision conflict");
        let next = expected_revision
            .checked_add(1)
            .context("card revision overflow")?;
        let mut content = read_content(&tx, id)?;
        patch.apply(&mut content);
        write_content(&tx, id, &content)?;
        ensure!(
            tx.execute(
                "UPDATE cards SET revision=?1 WHERE id=?2 AND revision=?3",
                params![next, id, expected_revision]
            )? == 1,
            "revision conflict"
        );
        let card = get_card(&tx, id)?;
        save_revision(&tx, &card, a)?;
        tx.commit()?;
        Ok(card)
    }
    pub fn history(&self, id: Id) -> Result<Vec<Revision>> {
        get_card(&self.conn, id)?;
        let mut s = self.conn.prepare("SELECT snapshot,actor,reason,origin,revision FROM card_history WHERE card_id=?1 ORDER BY revision")?;
        let mut rows = s.query([id])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let snapshot: String = r.get(0)?;
            out.push(Revision {
                card: serde_json::from_str(&snapshot)?,
                dependencies: dependencies_at(&self.conn, id, r.get::<_, i64>(4)?)?,
                attribution: Attribution {
                    actor: r.get(1)?,
                    reason: r.get(2)?,
                    origin: r.get(3)?,
                },
            });
        }
        Ok(out)
    }
    pub fn dependencies(&self, id: Id) -> Result<Vec<Dependency>> {
        get_card(&self.conn, id)?;
        read_dependencies(
            &self.conn,
            "SELECT target_id,kind,name FROM dependencies WHERE card_id=?1 ORDER BY target_id,kind,name",
            &[&id],
        )
    }
    pub fn edit_card(
        &mut self,
        id: Id,
        expected_revision: i64,
        edit: &Edit,
        a: &Attribution,
    ) -> Result<Card> {
        self.edit_card_with_content(
            id,
            expected_revision,
            &PartialEdit {
                title: Some(edit.title.clone()),
                column: Some(edit.column),
                pause: Some(edit.pause),
                parent_id: Some(edit.parent_id),
            },
            &ContentPatch::default(),
            a,
        )
    }
    /// Atomically edit ordinary fields and content under one expected revision.
    /// An explicit content update is forbidden on project roots. Omitted content
    /// is resolved inside the write transaction, not from an earlier snapshot.
    pub fn edit_card_with_content(
        &mut self,
        id: Id,
        expected_revision: i64,
        fields: &PartialEdit,
        patch: &ContentPatch,
        a: &Attribution,
    ) -> Result<Card> {
        ensure!(!a.actor.trim().is_empty(), "actor is required");
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old = get_card(&tx, id)?;
        ensure!(old.revision == expected_revision, "revision conflict");
        ensure!(
            !spec_cards::is_operation(&tx, id)?,
            "spec operation cards can only be changed by approval"
        );
        let edit = Edit {
            title: fields.title.clone().unwrap_or_else(|| old.title.clone()),
            column: fields.column.unwrap_or(old.column),
            pause: fields.pause.unwrap_or(old.pause),
            parent_id: fields.parent_id.unwrap_or(old.parent_id),
        };
        ensure!(!edit.title.trim().is_empty(), "title is required");
        let has_content = !matches!(&patch.description, ContentUpdate::Keep)
            || !matches!(&patch.acceptance_checks, ContentUpdate::Keep);
        ensure!(
            !has_content || old.parent_id.is_some(),
            "projects do not have card content"
        );
        ensure!(
            !matches!(edit.column, Column::Done | Column::InProgress) || edit.column == old.column,
            "running and done transitions require a claim"
        );
        ensure!(
            old.parent_id.is_some() == edit.parent_id.is_some(),
            "projects cannot be reparented and cards cannot become projects"
        );
        if let Some(p) = edit.parent_id {
            get_card(&tx, p)?;
            ensure!(
                !spec_cards::is_operation(&tx, p)?,
                "spec operation cards cannot have children"
            );
        }
        let next = expected_revision
            .checked_add(1)
            .context("card revision overflow")?;
        if has_content {
            let mut content = read_content(&tx, id)?;
            patch.apply(&mut content);
            write_content(&tx, id, &content)?;
        }
        ensure!(tx.execute("UPDATE cards SET parent_id=?1,title=?2,column_name=?3,pause=?4,revision=?5 WHERE id=?6 AND revision=?7",
            params![edit.parent_id, edit.title, edit.column.as_str(), edit.pause.as_str(), next, id, expected_revision])? == 1,
            "revision conflict");
        validate_graph(&tx)?;
        let card = get_card(&tx, id)?;
        save_revision(&tx, &card, a)?;
        tx.commit()?;
        Ok(card)
    }
    /// Adds an immutable prerequisite; its addition increments the dependent card revision.
    pub fn add_dependency(
        &mut self,
        card_id: Id,
        expected_revision: i64,
        dep: Dependency,
        a: &Attribution,
    ) -> Result<Card> {
        ensure!(!a.actor.trim().is_empty(), "actor is required");
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let card = get_card(&tx, card_id)?;
        ensure!(card.revision == expected_revision, "revision conflict");
        let (target, kind, name) = match dep {
            Dependency::Completion(id) => (id, "completion", String::new()),
            Dependency::Subtree(id) => (id, "subtree", String::new()),
            Dependency::Delivery { card_id, name } => {
                ensure!(!name.trim().is_empty(), "delivery name required");
                (card_id, "delivery", name)
            }
        };
        ensure!(
            !spec_cards::is_operation(&tx, card_id)? && !spec_cards::is_operation(&tx, target)?,
            "spec operation cards cannot have or serve as work dependencies"
        );
        get_card(&tx, target)?;
        tx.execute(
            "INSERT INTO dependencies(card_id,target_id,kind,name) VALUES(?1,?2,?3,?4)",
            params![card_id, target, kind, name],
        )?;
        validate_graph(&tx)?;
        tx.execute(
            "UPDATE cards SET revision=revision+1 WHERE id=?1",
            [card_id],
        )?;
        let result = get_card(&tx, card_id)?;
        save_revision(&tx, &result, a)?;
        tx.commit()?;
        Ok(result)
    }
    pub fn eligibility(&self, card_id: Id, now: i64) -> Result<Eligibility> {
        eligibility(&self.conn, card_id, now)
    }
    pub fn claim(&mut self, card_id: Id, worker: &str, now: i64, ttl: i64) -> Result<Claim> {
        ensure!(
            !worker.trim().is_empty() && ttl > 0,
            "worker and positive TTL required"
        );
        let expires = now.checked_add(ttl).context("claim expiry overflow")?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let e = eligibility(&tx, card_id, now)?;
        ensure!(e.eligible, "card is not eligible: {}", e.reasons.join(", "));
        let card = get_card(&tx, card_id)?;
        let generation: i64 = tx.query_row(
            "SELECT COALESCE(MAX(generation),0)+1 FROM claims WHERE card_id=?1",
            [card_id],
            |r| r.get(0),
        )?;
        let inputs = resolved_inputs(&tx, card_id)?;
        tx.execute("INSERT INTO claims(card_id,generation,worker,card_revision,expires_at,heartbeat_at,progress_at) VALUES(?1,?2,?3,?4,?5,?6,?6)",params![card_id,generation,worker,card.revision,expires,now])?;
        for input in &inputs {
            tx.execute("INSERT INTO claim_inputs(card_id,generation,product_id,product_revision) VALUES(?1,?2,?3,?4)",params![card_id,generation,input.product_id,input.revision])?;
        }
        // Execution state is runtime metadata, not a requirements edit.
        tx.execute(
            "UPDATE cards SET column_name='in_progress' WHERE id=?1",
            [card_id],
        )?;
        tx.commit()?;
        Ok(Claim {
            card_id,
            generation,
            worker: worker.to_owned(),
            card_revision: card.revision,
            expires_at: expires,
            inputs,
        })
    }
    pub fn heartbeat(
        &mut self,
        claim: &Claim,
        now: i64,
        ttl: i64,
        progress: bool,
    ) -> Result<Claim> {
        ensure!(ttl > 0, "positive TTL required");
        let expires = now.checked_add(ttl).context("claim expiry overflow")?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_claim(&tx, claim, now)?;
        tx.execute("UPDATE claims SET expires_at=?1,heartbeat_at=?2,progress_at=CASE WHEN ?3 THEN ?2 ELSE progress_at END WHERE card_id=?4 AND generation=?5",params![expires,now,progress,claim.card_id,claim.generation])?;
        tx.commit()?;
        let mut updated = claim.clone();
        updated.expires_at = expires;
        Ok(updated)
    }
    pub fn publish(
        &mut self,
        claim: &Claim,
        name: &str,
        kind: &str,
        payload: &str,
        criteria: &str,
        now: i64,
    ) -> Result<Product> {
        ensure!(
            !name.trim().is_empty() && !kind.trim().is_empty(),
            "name and kind required"
        );
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_claim(&tx, claim, now)?;
        let product = publish_in_transaction(&tx, claim, name, kind, payload, criteria)?;
        tx.commit()?;
        Ok(product)
    }
    /// Publish and complete in the same transaction, including output bindings.
    pub fn finish(
        &mut self,
        claim: &Claim,
        name: &str,
        kind: &str,
        payload: &str,
        criteria: &str,
        now: i64,
    ) -> Result<Product> {
        ensure!(
            !name.trim().is_empty() && !kind.trim().is_empty(),
            "name and kind required"
        );
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_claim(&tx, claim, now)?;
        let product = publish_in_transaction(&tx, claim, name, kind, payload, criteria)?;
        complete_in_transaction(&tx, claim)?;
        tx.commit()?;
        Ok(product)
    }
    /// End the current unexpired claim without discarding its attempt history.
    /// An explicit intervening status edit is preserved.
    pub fn relinquish(&mut self, claim: &Claim, now: i64) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_claim_identity(&tx, claim, now)?;
        tx.execute(
            "UPDATE claims SET ended=1 WHERE card_id=?1 AND generation=?2",
            params![claim.card_id, claim.generation],
        )?;
        tx.execute(
            "UPDATE cards SET column_name='backlog' WHERE id=?1 AND column_name='in_progress'",
            [claim.card_id],
        )?;
        tx.commit()?;
        Ok(())
    }
    /// Forward a descendant's immutable product as a named group output.
    pub fn forward_output(
        &mut self,
        claim: &Claim,
        name: &str,
        product_id: Id,
        now: i64,
    ) -> Result<()> {
        ensure!(!name.trim().is_empty(), "name required");
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_claim(&tx, claim, now)?;
        let product = get_product(&tx, product_id)?;
        ensure!(
            descendants(&tx, claim.card_id)?.contains(&product.card_id),
            "forwarded product must belong to a descendant"
        );
        let consumed:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM claim_inputs WHERE card_id=?1 AND generation=?2 AND product_id=?3 AND product_revision=?4)",params![claim.card_id,claim.generation,product.id,product.revision],|r|r.get(0))?;
        ensure!(
            consumed,
            "forwarded product must be an input to this attempt"
        );
        bind_output(&tx, claim, name, product_id)?;
        tx.commit()?;
        Ok(())
    }
    pub fn complete(&mut self, claim: &Claim, now: i64) -> Result<Card> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_claim(&tx, claim, now)?;
        let card = complete_in_transaction(&tx, claim)?;
        tx.commit()?;
        Ok(card)
    }
    pub fn attempts(&self, card_id: Id) -> Result<Vec<Attempt>> {
        get_card(&self.conn, card_id)?;
        let mut s=self.conn.prepare("SELECT generation,worker,card_revision,expires_at,heartbeat_at,progress_at,ended FROM claims WHERE card_id=?1 ORDER BY generation")?;
        let mut attempts = s
            .query_map([card_id], |r| {
                Ok(Attempt {
                    generation: r.get(0)?,
                    worker: r.get(1)?,
                    card_revision: r.get(2)?,
                    expires_at: r.get(3)?,
                    heartbeat_at: r.get(4)?,
                    progress_at: r.get(5)?,
                    ended: r.get(6)?,
                    inputs: Vec::new(),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for attempt in &mut attempts {
            let mut inputs=self.conn.prepare("SELECT product_id,product_revision FROM claim_inputs WHERE card_id=?1 AND generation=?2 ORDER BY product_id")?;
            attempt.inputs = inputs
                .query_map(params![card_id, attempt.generation], |r| {
                    Ok(Input {
                        product_id: r.get(0)?,
                        revision: r.get(1)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
        }
        Ok(attempts)
    }
    /// Output bindings in publication order, including earlier forwarded products.
    pub fn output_history(&self, card_id: Id, name: &str) -> Result<Vec<Input>> {
        get_card(&self.conn, card_id)?;
        let mut s=self.conn.prepare("SELECT p.id,p.revision FROM output_history h JOIN products p ON p.id=h.product_id WHERE h.card_id=?1 AND h.name=?2 ORDER BY h.generation")?;
        Ok(s.query_map(params![card_id, name], |r| {
            Ok(Input {
                product_id: r.get(0)?,
                revision: r.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
    }

    /// The final product of a Done card's latest attempt at its current revision.
    /// Earlier named output bindings can survive a reopen and a different outcome.
    pub fn latest_completed_product(&self, card_id: Id) -> Result<Option<Product>> {
        let id = self
            .conn
            .query_row(
                "SELECT p.id FROM cards c JOIN claims a ON a.card_id=c.id
             JOIN products p ON p.card_id=c.id AND p.generation=a.generation
             WHERE c.id=?1 AND c.column_name='done' AND a.ended=1 AND a.card_revision=c.revision
             AND a.generation=(SELECT MAX(generation) FROM claims WHERE card_id=c.id)
             ORDER BY p.id DESC LIMIT 1",
                [card_id],
                |row| row.get(0),
            )
            .optional()?;
        id.map(|id| get_product(&self.conn, id)).transpose()
    }

    pub fn get_product(&self, id: Id) -> Result<Product> {
        get_product(&self.conn, id)
    }
    /// All products produced by a card, in publication order.
    pub fn products(&self, card_id: Id) -> Result<Vec<Product>> {
        get_card(&self.conn, card_id)?;
        let mut statement = self
            .conn
            .prepare("SELECT id FROM products WHERE card_id=?1 ORDER BY id")?;
        let ids = statement
            .query_map([card_id], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<Id>>>()?;
        ids.into_iter()
            .map(|id| get_product(&self.conn, id))
            .collect()
    }
    pub fn output(&self, card_id: Id, name: &str) -> Result<Option<Product>> {
        let id: Option<Id> = self
            .conn
            .query_row(
                "SELECT product_id FROM outputs WHERE card_id=?1 AND name=?2",
                params![card_id, name],
                |r| r.get(0),
            )
            .optional()?;
        id.map(|id| get_product(&self.conn, id)).transpose()
    }
    /// Direct or transitive products that consumed this exact immutable product revision.
    pub fn consumers(&self, input: &Input, transitive: bool) -> Result<Vec<Input>> {
        let sql = if transitive {
            "WITH RECURSIVE c(id,rev) AS (SELECT p.id,p.revision FROM product_inputs i JOIN products p ON p.id=i.product_id WHERE i.input_id=?1 AND i.input_revision=?2 UNION SELECT p.id,p.revision FROM product_inputs i JOIN products p ON p.id=i.product_id JOIN c ON i.input_id=c.id AND i.input_revision=c.rev) SELECT id,rev FROM c ORDER BY id"
        } else {
            "SELECT p.id,p.revision FROM product_inputs i JOIN products p ON p.id=i.product_id WHERE i.input_id=?1 AND i.input_revision=?2 ORDER BY p.id"
        };
        let mut s = self.conn.prepare(sql)?;
        let rows = s.query_map(params![input.product_id, input.revision], |r| {
            Ok(Input {
                product_id: r.get(0)?,
                revision: r.get(1)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS cards (
    id INTEGER PRIMARY KEY,
    parent_id INTEGER REFERENCES cards(id),
    title TEXT NOT NULL,
    column_name TEXT NOT NULL,
    pause TEXT NOT NULL,
    revision INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS card_history (
    card_id INTEGER NOT NULL REFERENCES cards(id),
    revision INTEGER NOT NULL,
    snapshot TEXT NOT NULL,
    actor TEXT NOT NULL,
    reason TEXT,
    origin TEXT,
    PRIMARY KEY(card_id,revision)
);
CREATE TABLE IF NOT EXISTS dependency_history (
    card_id INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    target_id INTEGER NOT NULL,
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    PRIMARY KEY(card_id,revision,target_id,kind,name),
    FOREIGN KEY(card_id,revision) REFERENCES card_history(card_id,revision)
);
CREATE TABLE IF NOT EXISTS dependencies (
    card_id INTEGER NOT NULL REFERENCES cards(id),
    target_id INTEGER NOT NULL REFERENCES cards(id),
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    UNIQUE(card_id,target_id,kind,name)
);
CREATE TABLE IF NOT EXISTS claims (
    card_id INTEGER NOT NULL REFERENCES cards(id),
    generation INTEGER NOT NULL,
    worker TEXT NOT NULL,
    card_revision INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    heartbeat_at INTEGER NOT NULL,
    progress_at INTEGER NOT NULL,
    ended INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(card_id,generation)
);
CREATE TABLE IF NOT EXISTS products (
    id INTEGER PRIMARY KEY,
    card_id INTEGER NOT NULL REFERENCES cards(id),
    generation INTEGER NOT NULL,
    name TEXT NOT NULL,
    revision INTEGER NOT NULL,
    kind TEXT NOT NULL,
    creator TEXT NOT NULL,
    payload TEXT NOT NULL,
    criteria TEXT NOT NULL,
    UNIQUE(card_id,name,revision),
    UNIQUE(card_id,generation,name),
    FOREIGN KEY(card_id,generation) REFERENCES claims(card_id,generation)
);
CREATE TABLE IF NOT EXISTS claim_inputs (
    card_id INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    product_id INTEGER NOT NULL REFERENCES products(id),
    product_revision INTEGER NOT NULL,
    PRIMARY KEY(card_id,generation,product_id,product_revision),
    FOREIGN KEY(card_id,generation) REFERENCES claims(card_id,generation)
);
CREATE TABLE IF NOT EXISTS product_inputs (
    product_id INTEGER NOT NULL REFERENCES products(id),
    input_id INTEGER NOT NULL REFERENCES products(id),
    input_revision INTEGER NOT NULL,
    PRIMARY KEY(product_id,input_id,input_revision)
);
CREATE TABLE IF NOT EXISTS outputs (
    card_id INTEGER NOT NULL REFERENCES cards(id),
    name TEXT NOT NULL,
    product_id INTEGER NOT NULL REFERENCES products(id),
    PRIMARY KEY(card_id,name)
);
CREATE TABLE IF NOT EXISTS output_history (
    card_id INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    name TEXT NOT NULL,
    product_id INTEGER NOT NULL REFERENCES products(id),
    PRIMARY KEY(card_id,generation,name),
    FOREIGN KEY(card_id,generation) REFERENCES claims(card_id,generation)
);
"#;
// The shipped reader rejects unknown board tables, but deliberately skips
// runtime_* tables. Reserve one name in that namespace for this board-owned
// extension so both releases can open and edit the same version-1 database.
const CONTENT_SCHEMA: &str = r#"
CREATE TABLE runtime_board_card_content (
    card_id INTEGER PRIMARY KEY REFERENCES cards(id),
    description TEXT NOT NULL,
    acceptance_checks TEXT NOT NULL
);
"#;
const STORAGE_SCHEMA_VERSION: i64 = 1;

/// Initialize or extend a recognized board schema. Keep the base version and
/// table definitions readable by pre-content releases.
fn initialize_schema(conn: &mut Connection) -> Result<()> {
    let reference = Connection::open_in_memory()?;
    reference.execute_batch(SCHEMA)?;
    let legacy = schema_objects(&reference)?;
    reference.execute_batch(CONTENT_SCHEMA)?;
    let current = schema_objects(&reference)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    ensure!(
        version == 0 || version == STORAGE_SCHEMA_VERSION,
        "unsupported board schema version {version}"
    );
    let actual = schema_objects(&tx)?;
    if version == 0 && actual.is_empty() {
        tx.execute_batch(SCHEMA)?;
        tx.execute_batch(CONTENT_SCHEMA)?;
    } else if actual == legacy {
        tx.execute_batch(CONTENT_SCHEMA)?;
    } else {
        ensure!(actual == current, "incompatible board schema");
    }
    spec_cards::initialize_schema(&tx)?;
    board_chat::validate_schema(&tx)?;
    card_action::initialize_schema(&tx)?;
    if version == 0 {
        tx.pragma_update(None, "user_version", STORAGE_SCHEMA_VERSION)?;
    }
    tx.commit()?;
    Ok(())
}

fn schema_objects(conn: &Connection) -> Result<Vec<(String, String, String)>> {
    let mut statement = conn.prepare(
        "SELECT type,name,sql FROM sqlite_master
         WHERE (name NOT LIKE 'sqlite_%' OR
                (tbl_name = 'runtime_board_card_content' COLLATE NOCASE AND name NOT GLOB 'sqlite_*'))
           AND NOT (name GLOB 'runtime_*' AND tbl_name != 'runtime_board_card_content' COLLATE NOCASE
                    AND (type='table' OR (type='index' AND tbl_name GLOB 'runtime_*')))
         ORDER BY type,name",
    )?;
    let objects = statement
        .query_map([], |row| {
            let name: String = row.get(1)?;
            let sql: String = row.get(2)?;
            // Preserve the shipped base-schema comparison, but require the
            // known SQLite definition for the one extension we own.
            let sql = if name == "runtime_board_card_content" {
                sql
            } else {
                sql.chars()
                    .filter(|ch| !ch.is_whitespace())
                    .flat_map(char::to_lowercase)
                    .collect()
            };
            Ok((row.get(0)?, name, sql))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(objects)
}

fn publish_in_transaction(
    tx: &Transaction<'_>,
    claim: &Claim,
    name: &str,
    kind: &str,
    payload: &str,
    criteria: &str,
) -> Result<Product> {
    let existing: Option<Id> = tx
        .query_row(
            "SELECT id FROM products WHERE card_id=?1 AND generation=?2 AND name=?3",
            params![claim.card_id, claim.generation, name],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = existing {
        let product = get_product(tx, id)?;
        ensure!(
            product.kind == kind && product.payload == payload && product.criteria == criteria,
            "output already published with different contents"
        );
        return Ok(product);
    }
    let revision: i64 = tx.query_row(
        "SELECT COALESCE(MAX(revision),0)+1 FROM products WHERE card_id=?1 AND name=?2",
        params![claim.card_id, name],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO products(card_id,generation,name,revision,kind,creator,payload,criteria)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            claim.card_id,
            claim.generation,
            name,
            revision,
            kind,
            claim.worker,
            payload,
            criteria
        ],
    )?;
    let id = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO product_inputs(product_id,input_id,input_revision)
         SELECT ?1,product_id,product_revision FROM claim_inputs WHERE card_id=?2 AND generation=?3",
        params![id,claim.card_id,claim.generation],
    )?;
    bind_output(tx, claim, name, id)?;
    get_product(tx, id)
}

fn complete_in_transaction(tx: &Transaction<'_>, claim: &Claim) -> Result<Card> {
    tx.execute(
        "UPDATE claims SET ended=1 WHERE card_id=?1 AND generation=?2",
        params![claim.card_id, claim.generation],
    )?;
    tx.execute(
        "UPDATE cards SET column_name='done' WHERE id=?1",
        [claim.card_id],
    )?;
    get_card(tx, claim.card_id)
}

fn bind_output(tx: &Transaction<'_>, claim: &Claim, name: &str, product_id: Id) -> Result<()> {
    let existing: Option<Id> = tx
        .query_row(
            "SELECT product_id FROM output_history WHERE card_id=?1 AND generation=?2 AND name=?3",
            params![claim.card_id, claim.generation, name],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(existing) = existing {
        ensure!(
            existing == product_id,
            "output already bound to a different product in this attempt"
        );
        return Ok(());
    }
    tx.execute(
        "INSERT INTO output_history(card_id,generation,name,product_id) VALUES(?1,?2,?3,?4)",
        params![claim.card_id, claim.generation, name, product_id],
    )?;
    tx.execute("INSERT INTO outputs(card_id,name,product_id) VALUES(?1,?2,?3) ON CONFLICT(card_id,name) DO UPDATE SET product_id=excluded.product_id",params![claim.card_id,name,product_id])?;
    Ok(())
}

fn decode_content(description: Option<String>, checks: Option<String>) -> Result<CardContent> {
    match (description, checks) {
        (None, None) => Ok(CardContent::default()),
        (Some(description), Some(checks)) => Ok(CardContent {
            description,
            acceptance_checks: serde_json::from_str(&checks)
                .context("decode card acceptance checks")?,
        }),
        _ => bail!("incomplete card content"),
    }
}

fn read_content(conn: &Connection, id: Id) -> Result<CardContent> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT description,acceptance_checks FROM runtime_board_card_content WHERE card_id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match row {
        None => Ok(CardContent::default()),
        Some((description, checks)) => decode_content(Some(description), Some(checks)),
    }
}

fn write_content(conn: &Connection, id: Id, content: &CardContent) -> Result<()> {
    if *content == CardContent::default() {
        conn.execute(
            "DELETE FROM runtime_board_card_content WHERE card_id=?1",
            [id],
        )?;
    } else {
        conn.execute(
            "INSERT INTO runtime_board_card_content(card_id,description,acceptance_checks)
             VALUES(?1,?2,?3) ON CONFLICT(card_id) DO UPDATE
             SET description=excluded.description,acceptance_checks=excluded.acceptance_checks",
            params![
                id,
                content.description,
                serde_json::to_string(&content.acceptance_checks)?
            ],
        )?;
    }
    Ok(())
}

fn get_card(conn: &Connection, id: Id) -> Result<Card> {
    let (parent_id, title, column, pause, revision): (Option<Id>, String, String, String, i64) =
        conn.query_row(
            "SELECT parent_id,title,column_name,pause,revision FROM cards WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .with_context(|| format!("card {id} not found"))?;
    Ok(Card {
        id,
        parent_id,
        title,
        column: Column::parse(&column)?,
        pause: Pause::parse(&pause)?,
        revision,
    })
}
#[derive(Debug)]
enum CreateConflict {
    SpecParent,
    DuplicateProject,
}

impl std::fmt::Display for CreateConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::SpecParent => "spec operation cards cannot have children",
            Self::DuplicateProject => "a top-level project with this title already exists",
        })
    }
}
impl std::error::Error for CreateConflict {}

fn create_in(
    tx: &Transaction<'_>,
    parent_id: Option<Id>,
    title: &str,
    column: Column,
    pause: Pause,
    patch: &ContentPatch,
    a: &Attribution,
) -> Result<Card> {
    ensure!(
        !title.trim().is_empty() && !a.actor.trim().is_empty(),
        "title and actor are required"
    );
    if let Some(parent) = parent_id {
        get_card(tx, parent)?;
        if spec_cards::is_operation(tx, parent)? {
            return Err(CreateConflict::SpecParent.into());
        }
    } else if pause == Pause::Paused {
        // Check under the same write lock as the insert and initial revision.
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM cards WHERE parent_id IS NULL AND title = ?1)",
            [title],
            |row| row.get(0),
        )?;
        if exists {
            return Err(CreateConflict::DuplicateProject.into());
        }
    }
    tx.execute(
        "INSERT INTO cards(parent_id,title,column_name,pause,revision) VALUES(?1,?2,?3,?4,1)",
        params![parent_id, title, column.as_str(), pause.as_str()],
    )?;
    let card = get_card(tx, tx.last_insert_rowid())?;
    validate_graph(tx)?;
    let mut content = CardContent::default();
    patch.apply(&mut content);
    if content != CardContent::default() {
        write_content(tx, card.id, &content)?;
    }
    save_revision(tx, &card, a)?;
    Ok(card)
}

fn save_revision(tx: &Transaction<'_>, card: &Card, a: &Attribution) -> Result<()> {
    tx.execute("INSERT INTO card_history(card_id,revision,snapshot,actor,reason,origin) VALUES(?1,?2,?3,?4,?5,?6)",params![card.id,card.revision,serde_json::to_string(card)?,a.actor,a.reason,a.origin])?;
    tx.execute("INSERT INTO dependency_history(card_id,revision,target_id,kind,name) SELECT card_id,?1,target_id,kind,name FROM dependencies WHERE card_id=?2",params![card.revision,card.id])?;
    Ok(())
}
fn read_dependencies(
    conn: &Connection,
    sql: &str,
    params: &[&dyn rusqlite::ToSql],
) -> Result<Vec<Dependency>> {
    let mut s = conn.prepare(sql)?;
    let mut rows = s.query(params)?;
    let mut result = Vec::new();
    while let Some(r) = rows.next()? {
        let id = r.get(0)?;
        let kind: String = r.get(1)?;
        let name: String = r.get(2)?;
        result.push(match kind.as_str() {
            "completion" => Dependency::Completion(id),
            "delivery" => Dependency::Delivery { card_id: id, name },
            "subtree" => Dependency::Subtree(id),
            _ => bail!("unknown dependency type"),
        });
    }
    Ok(result)
}
fn dependencies_at(conn: &Connection, id: Id, revision: i64) -> Result<Vec<Dependency>> {
    read_dependencies(
        conn,
        "SELECT target_id,kind,name FROM dependency_history WHERE card_id=?1 AND revision=?2 ORDER BY target_id,kind,name",
        &[&id, &revision],
    )
}
fn descendants(conn: &Connection, id: Id) -> Result<Vec<Id>> {
    let mut s=conn.prepare("WITH RECURSIVE d(id) AS (SELECT id FROM cards WHERE parent_id=?1 UNION SELECT c.id FROM cards c JOIN d ON c.parent_id=d.id) SELECT id FROM d")?;
    Ok(s.query_map([id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}
fn validate_graph(conn: &Connection) -> Result<()> {
    let mut s = conn.prepare("SELECT id,parent_id FROM cards")?;
    let cards: Vec<(Id, Option<Id>)> = s
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let parents: HashMap<Id, Option<Id>> = cards.iter().copied().collect();
    for &(id, _) in &cards {
        let mut seen = HashSet::new();
        let mut p = Some(id);
        while let Some(cur) = p {
            ensure!(seen.insert(cur), "hierarchy cycle");
            p = *parents.get(&cur).ok_or_else(|| anyhow!("unknown parent"))?;
        }
    }
    let mut edges: HashMap<Id, Vec<Id>> = HashMap::new();
    let mut s = conn.prepare("SELECT card_id,target_id,kind FROM dependencies")?;
    let deps: Vec<(Id, Id, String)> = s
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (source, target, kind) in deps {
        edges.entry(source).or_default().push(target);
        if kind == "subtree" {
            edges
                .entry(source)
                .or_default()
                .extend(descendants(conn, target)?);
        }
    }
    fn visit(
        id: Id,
        edges: &HashMap<Id, Vec<Id>>,
        active: &mut HashSet<Id>,
        done: &mut HashSet<Id>,
    ) -> Result<()> {
        if done.contains(&id) {
            return Ok(());
        }
        ensure!(active.insert(id), "dependency cycle");
        if let Some(next) = edges.get(&id) {
            for &n in next {
                visit(n, edges, active, done)?;
            }
        }
        active.remove(&id);
        done.insert(id);
        Ok(())
    }
    let mut done = HashSet::new();
    for &(id, _) in &cards {
        visit(id, &edges, &mut HashSet::new(), &mut done)?;
    }
    Ok(())
}
fn eligibility(conn: &Connection, id: Id, now: i64) -> Result<Eligibility> {
    let card = get_card(conn, id)?;
    if spec_cards::is_operation(conn, id)? {
        return Ok(Eligibility {
            eligible: false,
            reasons: vec!["spec operation requires explicit review".into()],
        });
    }
    let mut reasons = Vec::new();
    if !matches!(
        card.column,
        Column::Backlog | Column::Ready | Column::InProgress
    ) {
        reasons.push(format!("column is {}", card.column.as_str()));
    }
    let mut parent = Some(id);
    while let Some(p) = parent {
        let ancestor = get_card(conn, p)?;
        if ancestor.pause == Pause::Paused {
            reasons.push(format!("paused by card {p}"));
            break;
        }
        parent = ancestor.parent_id;
    }
    let active: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM claims WHERE card_id=?1 AND ended=0 AND expires_at>?2)",
        params![id, now],
        |r| r.get(0),
    )?;
    if active {
        reasons.push("active claim".into());
    }
    if card_action::has_reservation(conn, id)? {
        reasons.push("explicit card turn reserved".into());
    }
    if card.column == Column::InProgress {
        let has_claim: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM claims WHERE card_id=?1 AND ended=0)",
            [id],
            |r| r.get(0),
        )?;
        if !has_claim {
            reasons.push("in-progress card has no recoverable claim".into());
        }
    }
    dependency_reasons(conn, id, &mut reasons)?;
    Ok(Eligibility {
        eligible: reasons.is_empty(),
        reasons,
    })
}
fn dependency_reasons(conn: &Connection, id: Id, reasons: &mut Vec<String>) -> Result<()> {
    let mut s=conn.prepare("SELECT target_id,kind,name FROM dependencies WHERE card_id=?1 ORDER BY target_id,kind,name")?;
    let mut rows = s.query([id])?;
    while let Some(r) = rows.next()? {
        let target: Id = r.get(0)?;
        let kind: String = r.get(1)?;
        let name: String = r.get(2)?;
        match kind.as_str() {
            "completion" => {
                if get_card(conn, target)?.column != Column::Done {
                    reasons.push(format!("card {target} is incomplete"));
                }
            }
            "delivery" => {
                let exists: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM outputs WHERE card_id=?1 AND name=?2)",
                    params![target, name],
                    |r| r.get(0),
                )?;
                if !exists {
                    reasons.push(format!("missing {name} from card {target}"));
                }
            }
            "subtree" => {
                for d in descendants(conn, target)? {
                    let c = get_card(conn, d)?;
                    if !matches!(c.column, Column::Ideas | Column::Done) {
                        reasons.push(format!("subtree card {d} is incomplete"));
                    }
                }
            }
            _ => bail!("unknown dependency type"),
        }
    }
    Ok(())
}
fn resolved_inputs(conn: &Connection, card_id: Id) -> Result<Vec<Input>> {
    let mut s=conn.prepare("SELECT DISTINCT p.id,p.revision FROM dependencies d JOIN outputs o ON o.card_id=d.target_id AND o.name=d.name JOIN products p ON p.id=o.product_id WHERE d.card_id=?1 AND d.kind='delivery' ORDER BY p.id")?;
    Ok(s.query_map([card_id], |r| {
        Ok(Input {
            product_id: r.get(0)?,
            revision: r.get(1)?,
        })
    })?
    .collect::<rusqlite::Result<_>>()?)
}
fn check_claim_identity(conn: &Connection, claim: &Claim, now: i64) -> Result<()> {
    let current: Option<(i64, String, i64, i64, bool)> = conn
        .query_row(
            "SELECT generation,worker,card_revision,expires_at,ended FROM claims
         WHERE card_id=?1 ORDER BY generation DESC LIMIT 1",
            [claim.card_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let (generation, worker, revision, expires, ended) = current.context("claim does not exist")?;
    ensure!(
        generation == claim.generation
            && worker == claim.worker
            && revision == claim.card_revision
            && !ended
            && now < expires,
        "claim is stale or expired"
    );
    Ok(())
}
fn check_claim(conn: &Connection, claim: &Claim, now: i64) -> Result<()> {
    check_claim_identity(conn, claim, now)?;
    let card = get_card(conn, claim.card_id)?;
    ensure!(
        card.revision == claim.card_revision,
        "card requirements changed after claim"
    );
    ensure!(card.column == Column::InProgress, "card is not in progress");
    Ok(())
}

fn get_product(conn: &Connection, id: Id) -> Result<Product> {
    let (card_id, name, revision, kind, creator, payload, criteria): (
        Id,
        String,
        i64,
        String,
        String,
        String,
        String,
    ) = conn
        .query_row(
            "SELECT card_id,name,revision,kind,creator,payload,criteria FROM products WHERE id=?1",
            [id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .with_context(|| format!("product {id} not found"))?;
    let mut s = conn.prepare(
        "SELECT input_id,input_revision FROM product_inputs WHERE product_id=?1 ORDER BY input_id",
    )?;
    let inputs = s
        .query_map([id], |r| {
            Ok(Input {
                product_id: r.get(0)?,
                revision: r.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Product {
        id,
        revision,
        card_id,
        name,
        kind,
        creator,
        payload,
        criteria,
        inputs,
    })
}
