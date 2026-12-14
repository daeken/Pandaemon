//! Durable, non-executing spec reviews. This layer consumes parsed snapshots and
//! observations; callers authenticate the actor and verify the pinned inputs.
//! Preparing a review never changes bindings or creates executable work.

use crate::spec_proposal::{
    Action, Binding, Bindings, BoundCard, EvidenceLink, FieldDiff, Fields, NodeKind, Observations,
    Parent, Proposal, RepoRef, RequirementId, SpecRef, SpecSnapshot, propose_initial,
    propose_update,
};
use crate::{
    Attribution, Board, Card, Column, Id, Pause, descendants, get_card, read_content,
    save_revision, validate_graph, write_content,
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

/// Maximum UTF-8 bytes for a durable pending review (and separately its receipt).
pub const MAX_SPEC_OPERATION_BYTES: usize = 512 * 1024;

/// Expected spec workflow failures, available via `anyhow::Error::downcast_ref`.
/// I/O, storage/schema errors, and malformed spec inputs may remain untyped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecOperationError {
    NotFound,
    Stale,
    Conflict,
    TooLarge,
}

impl std::fmt::Display for SpecOperationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotFound => "spec operation not found",
            Self::Stale => "spec operation is stale",
            Self::Conflict => "spec operation has a conflict",
            Self::TooLarge => "spec operation exceeds durable size limit",
        })
    }
}

impl std::error::Error for SpecOperationError {}

fn workflow_error(
    kind: SpecOperationError,
    detail: impl std::fmt::Display + Send + Sync + 'static,
) -> anyhow::Error {
    anyhow::Error::new(kind).context(detail)
}

fn durable_json(value: &impl Serialize) -> Result<String> {
    let json = serde_json::to_string(value)?;
    ensure!(
        json.len() <= MAX_SPEC_OPERATION_BYTES,
        workflow_error(
            SpecOperationError::TooLarge,
            format!("spec operation payload exceeds {MAX_SPEC_OPERATION_BYTES} bytes")
        )
    );
    Ok(json)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpecOperationKind {
    InitialBoard,
    UpdateFromSpec,
}

impl SpecOperationKind {
    fn from_storage_key(key: &str) -> Result<Self> {
        match key {
            "InitialBoard" => Ok(Self::InitialBoard),
            "UpdateFromSpec" => Ok(Self::UpdateFromSpec),
            _ => bail!("invalid stored spec operation kind"),
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::InitialBoard => "Create initial board from spec",
            Self::UpdateFromSpec => "Update board from spec changes",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecOperationSummary {
    pub kind: SpecOperationKind,
    pub approved: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecOperationCard {
    pub card: Card,
    pub project_id: Id,
    pub kind: SpecOperationKind,
    pub proposal: Proposal,
    pub approval: Option<SpecApproval>,
}

impl SpecOperationCard {
    /// The caller must keep the token for the exact proposal shown to the reviewer.
    pub fn review(&self) -> SpecReview {
        self.approval.as_ref().map_or_else(
            || SpecReview {
                operation_id: self.card.id,
                operation_revision: self.card.revision,
                spec: self.proposal.spec.clone(),
                repo: self.proposal.repo.clone(),
            },
            |receipt| receipt.review.clone(),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecReview {
    pub operation_id: Id,
    pub operation_revision: i64,
    pub spec: SpecRef,
    pub repo: RepoRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecApproval {
    pub operation_id: Id,
    pub review: SpecReview,
    pub attribution: Attribution,
    pub created: BTreeMap<RequirementId, Id>,
    pub updated: BTreeMap<RequirementId, Id>,
}

#[derive(Serialize, Deserialize)]
struct PendingReview {
    kind: SpecOperationKind,
    operation_revision: i64,
    project_revision: i64,
    baseline_operation_id: Option<Id>,
    spec: SpecSnapshot,
    observations: Observations,
    proposal: Proposal,
}

impl Board {
    /// Persist a typed review as a direct child of the project, in Ideas. The
    /// latest approved snapshot and all bindings are scoped to (project, source).
    pub fn prepare_spec_operation(
        &mut self,
        project_id: Id,
        kind: SpecOperationKind,
        spec: &SpecSnapshot,
        observations: &Observations,
        attribution: &Attribution,
    ) -> Result<SpecOperationCard> {
        require_actor(attribution)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let project = project_root(&tx, project_id)?;
        let baseline = baseline(&tx, project_id, &spec.reference.source)?;
        let proposal = plan(&tx, project_id, kind, spec, observations, baseline.as_ref())?;
        let card = insert_card(&tx, Some(project_id), kind.title(), Pause::Paused)?;
        validate_graph(&tx)?;
        save_revision(&tx, &card, attribution)?;
        let pending = PendingReview {
            kind,
            operation_revision: card.revision,
            project_revision: project.revision,
            baseline_operation_id: baseline.map(|(id, _)| id),
            spec: spec.clone(),
            observations: observations.clone(),
            proposal: proposal.clone(),
        };
        tx.execute(
            "INSERT INTO runtime_board_spec_operations(card_id,project_id,pending) VALUES(?1,?2,?3)",
            params![card.id, project_id, durable_json(&pending)?],
        )?;
        tx.commit()?;
        Ok(SpecOperationCard {
            card,
            project_id,
            kind,
            proposal,
            approval: None,
        })
    }

    /// Optional primary-key lookup for ordinary board/history listings. SQLite
    /// extracts the kind; Rust receives only the kind and approval flag.
    pub fn spec_operation_summary(&self, id: Id) -> Result<Option<SpecOperationSummary>> {
        let row: Option<(String, bool)> = self
            .conn
            .query_row(
                "SELECT json_extract(pending,'$.kind'), approval IS NOT NULL
             FROM runtime_board_spec_operations WHERE card_id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        row.map(|(kind, approved)| {
            Ok(SpecOperationSummary {
                kind: SpecOperationKind::from_storage_key(&kind)?,
                approved,
            })
        })
        .transpose()
    }

    /// Read the original proposal and (if applied) its durable receipt.
    pub fn spec_operation(&self, id: Id) -> Result<SpecOperationCard> {
        let tx = self.conn.unchecked_transaction()?;
        let (card, project_id, pending, approval) = read_operation(&tx, id)?;
        tx.commit()?;
        Ok(SpecOperationCard {
            card,
            project_id,
            kind: pending.kind,
            proposal: pending.proposal,
            approval,
        })
    }

    /// Apply only the exact reviewed, conflict-free batch. A retry with the
    /// original token returns the original receipt, even after later edits.
    /// Failure never changes the board, baseline, or operation status.
    pub fn approve_spec_operation(
        &mut self,
        id: Id,
        review: &SpecReview,
        attribution: &Attribution,
    ) -> Result<SpecApproval> {
        require_actor(attribution)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (card, project_id, pending, receipt) = read_operation(&tx, id)?;
        ensure!(
            review.operation_id == id
                && review.operation_revision == pending.operation_revision
                && review.spec == pending.proposal.spec
                && review.repo == pending.proposal.repo,
            workflow_error(
                SpecOperationError::Stale,
                "spec review token does not match the prepared operation"
            )
        );
        if let Some(receipt) = receipt {
            tx.commit()?;
            return Ok(receipt);
        }
        ensure!(
            card.revision == review.operation_revision
                && card.parent_id == Some(project_id)
                && card.column == Column::Ideas
                && card.pause == Pause::Paused,
            workflow_error(SpecOperationError::Stale, "stale operation card")
        );
        let project = project_root(&tx, project_id)?;
        ensure!(
            project.revision == pending.project_revision,
            workflow_error(SpecOperationError::Stale, "stale project revision")
        );
        let baseline = baseline(&tx, project_id, &review.spec.source)?;
        ensure!(
            baseline.as_ref().map(|(id, _)| *id) == pending.baseline_operation_id,
            workflow_error(SpecOperationError::Stale, "stale spec baseline")
        );
        let proposal = plan(
            &tx,
            project_id,
            pending.kind,
            &pending.spec,
            &pending.observations,
            baseline.as_ref(),
        )?;
        ensure!(
            proposal == pending.proposal,
            workflow_error(
                SpecOperationError::Stale,
                "stale proposal: bound cards or interpretation changed"
            )
        );
        let mut receipt = SpecApproval {
            operation_id: id,
            review: review.clone(),
            attribution: attribution.clone(),
            created: BTreeMap::new(),
            updated: BTreeMap::new(),
        };
        apply(&tx, project_id, &proposal, &mut receipt)?;
        tx.execute(
            "INSERT INTO runtime_board_spec_baselines(project_id,source,operation_id) VALUES(?1,?2,?3)
             ON CONFLICT(project_id,source) DO UPDATE SET operation_id=excluded.operation_id",
            params![project_id, review.spec.source, id],
        )?;
        tx.execute(
            "UPDATE runtime_board_spec_operations SET approval=?1 WHERE card_id=?2",
            params![durable_json(&receipt)?, id],
        )?;
        bump_revision(&tx, &card, attribution)?;
        tx.commit()?;
        Ok(receipt)
    }
}

pub(super) fn is_operation(conn: &Connection, id: Id) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM runtime_board_spec_operations WHERE card_id=?1)",
        [id],
        |row| row.get(0),
    )?)
}

fn require_actor(attribution: &Attribution) -> Result<()> {
    ensure!(!attribution.actor.trim().is_empty(), "actor is required");
    Ok(())
}

fn project_root(conn: &Connection, id: Id) -> Result<Card> {
    let card = get_card(conn, id)?;
    ensure!(
        card.parent_id.is_none() && !is_operation(conn, id)?,
        "spec operations require a project root"
    );
    Ok(card)
}

fn read_operation(
    conn: &Connection,
    id: Id,
) -> Result<(Card, Id, PendingReview, Option<SpecApproval>)> {
    let (project_id, pending, approval): (Id, String, Option<String>) = conn.query_row(
        "SELECT project_id,pending,approval FROM runtime_board_spec_operations WHERE card_id=?1",
        [id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).optional()?.ok_or_else(|| workflow_error(SpecOperationError::NotFound, format!("spec operation card {id} not found")))?;
    Ok((
        get_card(conn, id)?,
        project_id,
        serde_json::from_str(&pending)?,
        approval.as_deref().map(serde_json::from_str).transpose()?,
    ))
}

fn baseline(conn: &Connection, project_id: Id, source: &str) -> Result<Option<(Id, SpecSnapshot)>> {
    let row: Option<(Id, String)> = conn.query_row(
        "SELECT o.card_id,o.pending FROM runtime_board_spec_baselines b
         JOIN runtime_board_spec_operations o ON o.card_id=b.operation_id AND o.project_id=b.project_id
         WHERE b.project_id=?1 AND b.source=?2 AND o.approval IS NOT NULL",
        params![project_id, source], |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?;
    row.map(|(id, pending)| Ok((id, serde_json::from_str::<PendingReview>(&pending)?.spec)))
        .transpose()
}

/// An unmanaged parent is allowed in the live board only within the project.
/// Crossing a project boundary produces an unavailable binding, not a new ID.
fn in_project(conn: &Connection, project_id: Id, card_id: Id) -> Result<bool> {
    let mut visited = HashSet::new();
    let mut next = Some(card_id);
    while let Some(id) = next {
        ensure!(visited.insert(id), "hierarchy cycle");
        if id == project_id {
            return Ok(card_id != project_id);
        }
        if is_operation(conn, id)? {
            return Ok(false);
        }
        next = get_card(conn, id)?.parent_id;
    }
    Ok(false)
}

fn bindings(conn: &Connection, project_id: Id, source: &str) -> Result<Bindings> {
    let mut stmt = conn.prepare(
        "SELECT b.requirement,b.card_id,b.kind,c.id FROM runtime_board_spec_bindings b
         LEFT JOIN cards c ON c.id=b.card_id WHERE b.project_id=?1 AND b.source=?2",
    )?;
    let mut rows = stmt.query(params![project_id, source])?;
    let mut result = Bindings::new();
    while let Some(row) = rows.next()? {
        let id = RequirementId(row.get(0)?);
        let card_id = row.get(1)?;
        let kind = serde_json::from_str(&row.get::<_, String>(2)?)?;
        let current =
            if row.get::<_, Option<Id>>(3)?.is_some() && in_project(conn, project_id, card_id)? {
                let card = get_card(conn, card_id)?;
                Some(BoundCard {
                    revision: card.revision,
                    fields: Fields {
                        kind,
                        parent: card.parent_id.filter(|&parent| parent != project_id),
                        title: card.title,
                        content: read_content(conn, card_id)?,
                    },
                })
            } else {
                None
            };
        result.insert(id, Binding { card_id, current });
    }
    Ok(result)
}

fn plan(
    conn: &Connection,
    project_id: Id,
    kind: SpecOperationKind,
    spec: &SpecSnapshot,
    observations: &Observations,
    baseline: Option<&(Id, SpecSnapshot)>,
) -> Result<Proposal> {
    for assessment in observations.requirements.values() {
        for evidence in &assessment.evidence {
            if let EvidenceLink::Work { card_id, revision } = evidence.link {
                ensure!(
                    in_project(conn, project_id, card_id)?,
                    workflow_error(
                        SpecOperationError::Stale,
                        "work evidence is outside the project"
                    )
                );
                ensure!(
                    get_card(conn, card_id)?.revision == revision,
                    workflow_error(SpecOperationError::Stale, "stale work evidence revision")
                );
            }
        }
    }
    let bindings = bindings(conn, project_id, &spec.reference.source)?;
    match (kind, baseline) {
        (SpecOperationKind::InitialBoard, None) => {
            ensure!(
                bindings.is_empty(),
                workflow_error(
                    SpecOperationError::Conflict,
                    "initial board cannot replace existing bindings"
                )
            );
            propose_initial(spec, observations, &bindings)
        }
        (SpecOperationKind::UpdateFromSpec, Some((_, accepted))) => {
            propose_update(accepted, spec, observations, &bindings)
        }
        (SpecOperationKind::InitialBoard, Some(_)) => {
            bail!(workflow_error(
                SpecOperationError::Conflict,
                "spec source already has an accepted baseline"
            ))
        }
        (SpecOperationKind::UpdateFromSpec, None) => bail!(workflow_error(
            SpecOperationError::Conflict,
            "spec source has no accepted baseline"
        )),
    }
}

fn insert_card(
    tx: &Transaction<'_>,
    parent: Option<Id>,
    title: &str,
    pause: Pause,
) -> Result<Card> {
    ensure!(!title.trim().is_empty(), "title is required");
    tx.execute(
        "INSERT INTO cards(parent_id,title,column_name,pause,revision) VALUES(?1,?2,'ideas',?3,1)",
        params![parent, title, pause.as_str()],
    )?;
    get_card(tx, tx.last_insert_rowid())
}

fn bump_revision(tx: &Transaction<'_>, card: &Card, attribution: &Attribution) -> Result<()> {
    let next = card
        .revision
        .checked_add(1)
        .context("card revision overflow")?;
    ensure!(
        tx.execute(
            "UPDATE cards SET revision=?1 WHERE id=?2 AND revision=?3",
            params![next, card.id, card.revision],
        )? == 1,
        "revision conflict"
    );
    save_revision(tx, &get_card(tx, card.id)?, attribution)
}

fn proposed<T>(diff: &FieldDiff<T>) -> Result<Option<&T>> {
    match diff {
        FieldDiff::Keep => Ok(None),
        FieldDiff::Set { proposed, .. } => Ok(Some(proposed)),
        FieldDiff::Conflict { .. } => bail!(workflow_error(
            SpecOperationError::Conflict,
            "unresolved spec field conflict"
        )),
    }
}

fn check_not_active(conn: &Connection, card: &Card) -> Result<()> {
    let unended: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM claims WHERE card_id=?1 AND ended=0)",
        [card.id],
        |row| row.get(0),
    )?;
    ensure!(
        !unended && !matches!(card.column, Column::InProgress | Column::Done),
        workflow_error(
            SpecOperationError::Conflict,
            format!(
                "spec apply cannot alter running or completed work (card {})",
                card.id
            )
        )
    );
    Ok(())
}

fn apply(
    tx: &Transaction<'_>,
    project_id: Id,
    proposal: &Proposal,
    receipt: &mut SpecApproval,
) -> Result<()> {
    // Validate all review decisions before allocating IDs. A bound card with
    // a live claim may have the same revision it had during review.
    let mut ids = BTreeMap::new();
    let managed: HashSet<Id> = proposal
        .rows
        .iter()
        .filter_map(|row| {
            row.binding
                .as_ref()
                .filter(|_| row.desired.is_some())
                .map(|binding| binding.card_id)
        })
        .collect();
    for row in &proposal.rows {
        if let Some(binding) = &row.binding
            && binding.current.is_some()
        {
            ids.insert(row.id.clone(), binding.card_id);
        }
        match &row.action {
            Action::Review(reason) => bail!(workflow_error(
                SpecOperationError::Conflict,
                format!("{} needs unresolved review: {reason:?}", row.id.0)
            )),
            Action::Reconcile(diff) => {
                proposed(&diff.kind)?;
                proposed(&diff.parent)?;
                proposed(&diff.title)?;
                proposed(&diff.description)?;
                proposed(&diff.acceptance_checks)?;
                let card_id = *ids.get(&row.id).context("missing current binding")?;
                let card = get_card(tx, card_id)?;
                check_not_active(tx, &card)?;
                let moving = diff.parent != FieldDiff::Keep;
                // Reparenting can change inherited pause and expose queued work.
                ensure!(
                    !moving || card.column == Column::Ideas,
                    workflow_error(
                        SpecOperationError::Conflict,
                        "spec apply can only move Ideas cards"
                    )
                );
                if moving || diff.kind != FieldDiff::Keep {
                    for child_id in descendants(tx, card_id)? {
                        let child = get_card(tx, child_id)?;
                        ensure!(
                            !moving
                                || (managed.contains(&child_id) && child.column == Column::Ideas),
                            workflow_error(
                                SpecOperationError::Conflict,
                                format!(
                                    "cannot move card {card_id}: descendant {child_id} must be in the proposed spec and in Ideas"
                                )
                            )
                        );
                        check_not_active(tx, &child)?;
                    }
                }
            }
            _ => {}
        }
    }

    for row in &proposal.rows {
        if row.action == Action::Create {
            let desired = row
                .desired
                .as_ref()
                .context("create row lacks desired fields")?;
            let card = insert_card(tx, Some(project_id), &desired.title, Pause::Inherit)?;
            ids.insert(row.id.clone(), card.id);
            receipt.created.insert(row.id.clone(), card.id);
        }
    }
    let requirement_card =
        |id: &RequirementId| ids.get(id).copied().context("missing parent binding");
    let mut changed_kinds = Vec::new();
    let mut changed_parents = Vec::new();
    for row in &proposal.rows {
        match &row.action {
            Action::Create => {
                let desired = row
                    .desired
                    .as_ref()
                    .context("create row lacks desired fields")?;
                let id = ids[&row.id];
                let parent = desired
                    .parent
                    .as_ref()
                    .map(requirement_card)
                    .transpose()?
                    .unwrap_or(project_id);
                tx.execute(
                    "UPDATE cards SET parent_id=?1 WHERE id=?2",
                    params![parent, id],
                )?;
                write_content(tx, id, &desired.content)?;
                tx.execute(
                    "INSERT INTO runtime_board_spec_bindings(project_id,source,requirement,card_id,kind) VALUES(?1,?2,?3,?4,?5)",
                    params![project_id, proposal.spec.source, row.id.0, id, serde_json::to_string(&desired.kind)?],
                )?;
                changed_parents.push(parent);
                save_revision(tx, &get_card(tx, id)?, &receipt.attribution)?;
            }
            Action::Reconcile(diff) => {
                let id = ids[&row.id];
                let current = get_card(tx, id)?;
                let parent = match proposed(&diff.parent)? {
                    None => current
                        .parent_id
                        .context("bound card cannot be a project root")?,
                    Some(parent) => {
                        let parent = match parent {
                            Parent::Root => project_id,
                            Parent::Requirement(id) => requirement_card(id)?,
                            Parent::UnmanagedCard(_) => {
                                bail!("apply cannot set an unmanaged parent")
                            }
                        };
                        changed_parents.extend([
                            parent,
                            current.parent_id.context("bound card lacks parent")?,
                        ]);
                        parent
                    }
                };
                let title = proposed(&diff.title)?.unwrap_or(&current.title);
                ensure!(!title.trim().is_empty(), "title is required");
                let mut content = read_content(tx, id)?;
                if let Some(description) = proposed(&diff.description)? {
                    content.description = description.clone();
                }
                if let Some(checks) = proposed(&diff.acceptance_checks)? {
                    content.acceptance_checks = checks.clone();
                }
                if let Some(kind) = proposed(&diff.kind)? {
                    tx.execute(
                        "UPDATE runtime_board_spec_bindings SET kind=?1 WHERE card_id=?2",
                        params![serde_json::to_string(kind)?, id],
                    )?;
                    changed_kinds.push((id, *kind));
                }
                tx.execute(
                    "UPDATE cards SET title=?1,parent_id=?2 WHERE id=?3",
                    params![title, parent, id],
                )?;
                write_content(tx, id, &content)?;
                bump_revision(tx, &current, &receipt.attribution)?;
                receipt.updated.insert(row.id.clone(), id);
            }
            Action::Keep | Action::RetainRemoved => {}
            Action::Review(_) => unreachable!("review blockers checked before apply"),
        }
    }
    validate_graph(tx).map_err(|error| {
        if error.is::<rusqlite::Error>() {
            error
        } else {
            error.context(SpecOperationError::Conflict)
        }
    })?;
    for (id, kind) in changed_kinds {
        ensure!(
            kind != NodeKind::Leaf || descendants(tx, id)?.is_empty(),
            workflow_error(
                SpecOperationError::Conflict,
                format!("cannot make card {id} a leaf while it still has children")
            )
        );
    }
    for parent in changed_parents {
        check_not_active(tx, &get_card(tx, parent)?)?;
    }
    Ok(())
}

const SCHEMA: &str = r#"
CREATE TABLE runtime_board_spec_operations (
    card_id INTEGER PRIMARY KEY REFERENCES cards(id),
    project_id INTEGER NOT NULL REFERENCES cards(id),
    pending TEXT NOT NULL,
    approval TEXT
);
CREATE TABLE runtime_board_spec_baselines (
    project_id INTEGER NOT NULL REFERENCES cards(id),
    source TEXT NOT NULL,
    operation_id INTEGER NOT NULL REFERENCES runtime_board_spec_operations(card_id),
    PRIMARY KEY(project_id, source)
);
CREATE TABLE runtime_board_spec_bindings (
    project_id INTEGER NOT NULL REFERENCES cards(id),
    source TEXT NOT NULL,
    requirement TEXT NOT NULL,
    card_id INTEGER NOT NULL UNIQUE REFERENCES cards(id),
    kind TEXT NOT NULL,
    PRIMARY KEY(project_id, source, requirement)
);
"#;

/// Retain the board's shipped base schema/version. These tables are additive
/// runtime extensions, but validate their definitions rather than trusting names.
pub(super) fn initialize_schema(tx: &Transaction<'_>) -> Result<()> {
    fn objects(conn: &Connection) -> Result<Vec<(String, String)>> {
        let mut stmt = conn.prepare(
            "SELECT name,sql FROM sqlite_master WHERE name GLOB 'runtime_board_spec_*'
             ORDER BY name",
        )?;
        Ok(stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }
    let actual = objects(tx)?;
    if actual.is_empty() {
        tx.execute_batch(SCHEMA)?;
    } else {
        let reference = Connection::open_in_memory()?;
        reference.execute_batch(SCHEMA)?;
        ensure!(
            actual == objects(&reference)?,
            "incompatible spec operation schema"
        );
    }
    Ok(())
}
