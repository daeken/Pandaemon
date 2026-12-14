//! Review-only reconciliation of a parsed spec, pinned repository observations, and
//! accepted board bindings. No I/O, work scheduling, or board lifecycle edits.
//!
//! The caller supplies immutable snapshot identifiers (not branch names or paths
//! alone), verifies them against the actual inputs, and reads the bindings in one
//! coherent board snapshot. This module checks consistency, not authenticity.

use crate::{CardContent, Id};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecRef {
    /// Stable source identity within this project; the digest identifies a revision.
    pub source: String,
    pub digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoRef {
    pub repository: String,
    pub commit: String,
}

/// Stable within a spec source; never derived from title or tree position.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RequirementId(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NodeKind {
    Scope,
    Leaf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fields<P> {
    pub kind: NodeKind,
    pub parent: P,
    pub title: String,
    pub content: CardContent,
}

pub type SpecFields = Fields<Option<RequirementId>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecSnapshot {
    pub reference: SpecRef,
    pub requirements: Vec<(RequirementId, SpecFields)>,
}

/// One accepted association. `None` means the card couldn't be found, not
/// permission to replace it. Associations survive removal from the spec.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub card_id: Id,
    pub current: Option<BoundCard>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundCard {
    pub revision: i64,
    pub fields: Fields<Option<Id>>,
}

/// Associations for this project and spec source only; do not infer bindings from titles.
pub type Bindings = BTreeMap<RequirementId, Binding>;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Coverage {
    #[default]
    Unknown,
    Gap,
    Partial,
    /// Evidence of behavior in the pinned repo, not a completion verdict.
    Present,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TestOutcome {
    Passed,
    Failed,
    NotRun,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EvidenceLink {
    /// Paths are relative to the pinned repo; line ranges are 1-based and inclusive.
    File {
        path: String,
        lines: Option<(u32, u32)>,
    },
    Test {
        locator: String,
        outcome: TestOutcome,
    },
    /// Related existing work (including in-flight cards), not a source binding.
    Work { card_id: Id, revision: i64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    pub link: EvidenceLink,
    pub note: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assessment {
    pub coverage: Coverage,
    pub evidence: Vec<Evidence>,
}

/// File/test links are interpreted against `repo`; work links refer to the
/// caller's board. An absent assessment is unknown, not a gap. A scope's
/// coverage is not inferred from its children.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observations {
    pub spec: SpecRef,
    pub repo: RepoRef,
    pub requirements: BTreeMap<RequirementId, Assessment>,
}

/// These are proposal operation types, not persisted card kinds or runtime jobs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Operation {
    CreateInitialBoard,
    UpdateBoard { accepted: SpecRef },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceChange {
    Added,
    Unchanged,
    Changed { moved: bool, edited: bool },
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Parent {
    Root,
    Requirement(RequirementId),
    UnmanagedCard(Id),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FieldDiff<T> {
    Keep,
    Set {
        current: T,
        proposed: T,
    },
    Conflict {
        accepted: T,
        current: T,
        proposed: T,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardDiff {
    pub kind: FieldDiff<NodeKind>,
    pub parent: FieldDiff<Parent>,
    pub title: FieldDiff<String>,
    pub description: FieldDiff<String>,
    pub acceptance_checks: FieldDiff<Vec<String>>,
}

impl CardDiff {
    fn is_empty(&self) -> bool {
        self.kind == FieldDiff::Keep
            && self.parent == FieldDiff::Keep
            && self.title == FieldDiff::Keep
            && self.description == FieldDiff::Keep
            && self.acceptance_checks == FieldDiff::Keep
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReviewReason {
    RelatedWork,
    NoAcceptedRequirement,
    MissingBoundCard,
    MissingBinding,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    Create,
    Keep,
    /// Review together; a conflict in any field is not an instruction to apply
    /// the other fields. Resolving conflicts and validating the final board
    /// graph are the responsibility of the future review/apply layer.
    Reconcile(Box<CardDiff>),
    Review(ReviewReason),
    /// Not an archive, delete, close, unbind, or reparent instruction.
    RetainRemoved,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub id: RequirementId,
    pub change: SourceChange,
    /// Last accepted source fields, including those of a removed requirement.
    pub accepted: Option<SpecFields>,
    pub desired: Option<SpecFields>,
    pub binding: Option<Binding>,
    pub assessment: Assessment,
    pub action: Action,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proposal {
    pub operation: Operation,
    pub spec: SpecRef,
    pub repo: RepoRef,
    /// Sorted by requirement ID, not application order. New parents are
    /// referenced by requirement ID until an accepted batch assigns card IDs.
    pub rows: Vec<Row>,
}

pub fn propose_initial(
    spec: &SpecSnapshot,
    observations: &Observations,
    bindings: &Bindings,
) -> Result<Proposal> {
    propose(None, spec, observations, bindings)
}

/// `accepted` is the last reviewed source baseline, not a reconstruction from
/// current card text. A previously accepted but unbound requirement goes to
/// review, not to Create; the caller must resolve deliberately deferred work.
pub fn propose_update(
    accepted: &SpecSnapshot,
    spec: &SpecSnapshot,
    observations: &Observations,
    bindings: &Bindings,
) -> Result<Proposal> {
    propose(Some(accepted), spec, observations, bindings)
}

fn index(spec: &SpecSnapshot) -> Result<BTreeMap<&RequirementId, &SpecFields>> {
    ensure!(
        !spec.reference.source.trim().is_empty() && !spec.reference.digest.trim().is_empty(),
        "missing spec source or digest"
    );
    let mut nodes = BTreeMap::new();
    for (id, fields) in &spec.requirements {
        ensure!(!id.0.trim().is_empty(), "empty requirement ID");
        ensure!(
            nodes.insert(id, fields).is_none(),
            "duplicate requirement ID: {}",
            id.0
        );
    }
    // Walk each parent chain once. Iterative even for deeply nested scopes.
    let mut checked = BTreeSet::new();
    for &id in nodes.keys() {
        let mut chain = BTreeSet::new();
        let mut at = id;
        while !checked.contains(at) {
            ensure!(chain.insert(at), "parent cycle at {}", at.0);
            let Some(parent) = &nodes[at].parent else {
                break;
            };
            let Some(fields) = nodes.get(parent) else {
                anyhow::bail!("unknown parent {} of {}", parent.0, at.0);
            };
            ensure!(
                fields.kind == NodeKind::Scope,
                "parent {} is not a scope",
                parent.0
            );
            at = parent;
        }
        checked.extend(chain);
    }
    Ok(nodes)
}

fn propose(
    accepted: Option<&SpecSnapshot>,
    spec: &SpecSnapshot,
    observations: &Observations,
    bindings: &Bindings,
) -> Result<Proposal> {
    let target = index(spec)?;
    let prior = if let Some(accepted) = accepted {
        ensure!(
            accepted.reference.source == spec.reference.source,
            "different spec sources"
        );
        let prior = index(accepted)?;
        ensure!(
            accepted.reference != spec.reference || prior == target,
            "same spec ref has different requirements"
        );
        prior
    } else {
        BTreeMap::new()
    };
    ensure!(
        observations.spec == spec.reference,
        "observations are for a different spec snapshot"
    );
    ensure!(
        !observations.repo.repository.trim().is_empty()
            && !observations.repo.commit.trim().is_empty(),
        "missing repository or commit ref"
    );
    for (id, assessment) in &observations.requirements {
        ensure!(
            target.contains_key(id),
            "observations for unknown requirement {}",
            id.0
        );
        ensure!(
            assessment.coverage == Coverage::Unknown
                || assessment.evidence.iter().any(|e| {
                    matches!(
                        e.link,
                        EvidenceLink::File { .. } | EvidenceLink::Test { .. }
                    )
                }),
            "coverage for {} needs repository evidence",
            id.0
        );
    }
    let mut ids_by_card = BTreeMap::new();
    for (id, binding) in bindings {
        ensure!(
            ids_by_card.insert(binding.card_id, id).is_none(),
            "card {} is bound more than once",
            binding.card_id
        );
    }

    let mut rows = Vec::new();
    for id in target
        .keys()
        .chain(prior.keys())
        .copied()
        .collect::<BTreeSet<_>>()
    {
        let previous = prior.get(id).copied();
        let desired = target.get(id).copied();
        let binding = bindings.get(id);
        let assessment = observations
            .requirements
            .get(id)
            .cloned()
            .unwrap_or_default();
        let (change, action) = if let Some(desired) = desired {
            let change = match previous {
                None => SourceChange::Added,
                Some(previous) if previous == desired => SourceChange::Unchanged,
                Some(previous) => SourceChange::Changed {
                    moved: previous.parent != desired.parent,
                    edited: previous.kind != desired.kind
                        || previous.title != desired.title
                        || previous.content != desired.content,
                },
            };
            let action = match binding {
                Some(Binding { current: None, .. }) => {
                    Action::Review(ReviewReason::MissingBoundCard)
                }
                Some(Binding {
                    current: Some(current),
                    ..
                }) => {
                    let parent = match current.fields.parent {
                        None => Parent::Root,
                        Some(id) => ids_by_card
                            .get(&id)
                            .map_or(Parent::UnmanagedCard(id), |&requirement| {
                                Parent::Requirement(requirement.clone())
                            }),
                    };
                    if let Some(previous) = previous {
                        let diff = reconcile(previous, &current.fields, &parent, desired);
                        if diff.is_empty() {
                            Action::Keep
                        } else {
                            Action::Reconcile(Box::new(diff))
                        }
                    } else if parent == spec_parent(desired)
                        && current.fields.kind == desired.kind
                        && current.fields.title == desired.title
                        && current.fields.content == desired.content
                    {
                        Action::Keep
                    } else {
                        Action::Review(ReviewReason::NoAcceptedRequirement)
                    }
                }
                None if assessment
                    .evidence
                    .iter()
                    .any(|e| matches!(e.link, EvidenceLink::Work { .. })) =>
                {
                    Action::Review(ReviewReason::RelatedWork)
                }
                None if previous.is_some() => Action::Review(ReviewReason::MissingBinding),
                None => Action::Create,
            };
            (change, action)
        } else {
            (SourceChange::Removed, Action::RetainRemoved)
        };
        rows.push(Row {
            id: id.clone(),
            change,
            accepted: previous.cloned(),
            desired: desired.cloned(),
            binding: binding.cloned(),
            assessment,
            action,
        });
    }
    Ok(Proposal {
        operation: accepted.map_or(Operation::CreateInitialBoard, |accepted| {
            Operation::UpdateBoard {
                accepted: accepted.reference.clone(),
            }
        }),
        spec: spec.reference.clone(),
        repo: observations.repo.clone(),
        rows,
    })
}

fn spec_parent(fields: &SpecFields) -> Parent {
    fields
        .parent
        .clone()
        .map_or(Parent::Root, Parent::Requirement)
}

// Same resulting value is convergence, not conflict. Compare source to source
// before interpreting a different current board value as something to overwrite.
fn field<T: Clone + Eq>(accepted: &T, current: &T, proposed: &T) -> FieldDiff<T> {
    if proposed == accepted || proposed == current {
        FieldDiff::Keep
    } else if accepted == current {
        FieldDiff::Set {
            current: current.clone(),
            proposed: proposed.clone(),
        }
    } else {
        FieldDiff::Conflict {
            accepted: accepted.clone(),
            current: current.clone(),
            proposed: proposed.clone(),
        }
    }
}

fn reconcile(
    accepted: &SpecFields,
    current: &Fields<Option<Id>>,
    parent: &Parent,
    desired: &SpecFields,
) -> CardDiff {
    CardDiff {
        kind: field(&accepted.kind, &current.kind, &desired.kind),
        parent: field(&spec_parent(accepted), parent, &spec_parent(desired)),
        title: field(&accepted.title, &current.title, &desired.title),
        description: field(
            &accepted.content.description,
            &current.content.description,
            &desired.content.description,
        ),
        acceptance_checks: field(
            &accepted.content.acceptance_checks,
            &current.content.acceptance_checks,
            &desired.content.acceptance_checks,
        ),
    }
}
