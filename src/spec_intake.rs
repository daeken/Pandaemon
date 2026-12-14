//! Offline operator intake. Citation validation establishes a location, not
//! the truth of a supplied observation or authorization to modify a board.

use crate::repo_snapshot::{LineRange, ReadPolicy, RepoSnapshot, Revision};
use crate::spec_discovery;
use crate::spec_markdown::{
    self, BlockKind, CandidateId, Identity, LineSpan, MarkdownOutline, RevisionMapping,
};
use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use panda_board::spec_cards::SpecOperationKind;
use panda_board::spec_proposal::{
    Assessment, Coverage, Evidence, EvidenceLink, Observations, RepoRef, RequirementId, SpecRef,
    SpecSnapshot,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const REVIEW_VERSION: u32 = 1;
const MAX_REVIEW_BYTES: usize = 1024 * 1024;
const MAX_CITATIONS: usize = 128;
// Keep serialized input within `panda spec prepare`'s file input budget.
const MAX_INPUT_BYTES: usize = 128_000;

#[derive(Args)]
pub struct SpecIntakeArgs {
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Print the outline and an unreviewed mapping template as JSON.
    Outline {
        #[command(flatten)]
        pinned: PinnedArgs,
        /// Opt in to unverified suggestions from this exact non-secret tracked path (repeatable).
        #[arg(long, value_name = "PATH")]
        scan_path: Vec<String>,
    },
    /// Recheck the pins and emit inputs for a separate spec-operation preparation.
    Prepare {
        #[command(flatten)]
        pinned: PinnedArgs,
        /// Target board project ID (not looked up by this offline command).
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
        project_id: i64,
        /// Operation the operator intends to prepare; no automatic selection.
        #[arg(long, value_enum)]
        kind: PrepareKind,
        /// Local JSON review document filled in by the operator.
        #[arg(long)]
        review: PathBuf,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum PrepareKind {
    InitialBoard,
    UpdateFromSpec,
}

impl From<PrepareKind> for SpecOperationKind {
    fn from(kind: PrepareKind) -> Self {
        match kind {
            PrepareKind::InitialBoard => Self::InitialBoard,
            PrepareKind::UpdateFromSpec => Self::UpdateFromSpec,
        }
    }
}

#[derive(Args)]
struct PinnedArgs {
    /// Trusted absolute local Git checkout path (never read from the review file).
    #[arg(long, value_name = "DIR")]
    repo: PathBuf,
    /// Stable non-secret repository identity; not a path or a remote to fetch.
    #[arg(long)]
    repository: String,
    /// Exact full commit object ID; no refs, abbreviated IDs, or revision expressions.
    #[arg(long)]
    commit: String,
    /// Operator-approved, non-secret tracked Markdown path.
    #[arg(long, value_name = "PATH")]
    spec_path: String,
    /// Stable non-secret spec identity for the project, independent of its path.
    #[arg(long)]
    source: String,
    /// Exact operator-approved, non-secret tracked citation path (repeatable).
    #[arg(long, value_name = "PATH")]
    allow_citation: Vec<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pins {
    spec: SpecRef,
    repo: RepoRef,
    spec_path: String,
    citation_paths: BTreeSet<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    version: u32,
    pins: Pins,
    reviewed: bool,
    mappings: Vec<Mapping>,
    observations: Vec<SuppliedObservation>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Mapping {
    candidate: usize,
    requirement: Option<RequirementId>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SuppliedObservation {
    requirement: RequirementId,
    coverage: Coverage,
    citations: Vec<SuppliedCitation>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SuppliedCitation {
    path: String,
    start_line: u32,
    end_line: u32,
    observation: String,
}

#[derive(Serialize)]
struct Inputs {
    project_id: i64,
    kind: SpecOperationKind,
    spec: SpecSnapshot,
    observations: Observations,
}

impl SpecIntakeArgs {
    pub fn run(self) -> Result<()> {
        self.write_to(io::stdout().lock())
    }

    /// Execute the offline command with a caller-supplied JSON output stream.
    pub fn write_to(self, output: impl Write) -> Result<()> {
        match self.action {
            Action::Outline { pinned, scan_path } => {
                let (_, outline, pins) = pinned.open()?;
                let suggestions = if scan_path.is_empty() {
                    None
                } else {
                    Some(citation_suggestions(&pinned, &pins, &outline, &scan_path)?)
                };
                let mut document = outline_document(&outline, pins);
                if let Some(suggestions) = suggestions {
                    document["citation_suggestions"] = serde_json::to_value(suggestions)?;
                }
                write_json(output, &document)
            }
            Action::Prepare {
                pinned,
                project_id,
                kind,
                review,
            } => {
                let review = read_review(&review)?;
                ensure!(
                    review.version == REVIEW_VERSION,
                    "unsupported spec intake review version"
                );
                ensure!(
                    review.reviewed,
                    "intake review requires an explicit reviewed: true"
                );
                let (repo, outline, pins) = pinned.open()?;
                let (spec, observations) = prepare(&repo, &outline, &pins, review)?;
                let mut json = serde_json::to_vec(&Inputs {
                    project_id,
                    kind: kind.into(),
                    spec,
                    observations,
                })?;
                json.push(b'\n');
                ensure!(
                    json.len() <= MAX_INPUT_BYTES,
                    "spec operation input exceeds {MAX_INPUT_BYTES} bytes"
                );
                let mut output = output;
                output.write_all(&json)?;
                output.flush()?;
                Ok(())
            }
        }
    }
}

impl PinnedArgs {
    fn open(&self) -> Result<(RepoSnapshot, MarkdownOutline, Pins)> {
        ensure!(
            !self.repository.trim().is_empty() && self.repository.len() <= 4096,
            "invalid repository identity"
        );
        let citation_paths: Vec<_> = self.allow_citation.iter().map(String::as_str).collect();
        let repo = RepoSnapshot::pin(
            &self.repo,
            Revision::Commit(&self.commit),
            ReadPolicy {
                spec_path: &self.spec_path,
                citation_paths: &citation_paths,
            },
        )
        .context("cannot pin local repository")?;
        let tracked = repo.read_spec().context("cannot read pinned spec")?;
        let outline = spec_markdown::parse(&self.source, tracked.text.as_bytes())?;
        let pins = Pins {
            spec: outline.reference().clone(),
            repo: RepoRef {
                repository: self.repository.clone(),
                commit: repo.commit().to_owned(),
            },
            spec_path: self.spec_path.clone(),
            citation_paths: self.allow_citation.iter().cloned().collect(),
        };
        Ok((repo, outline, pins))
    }
}

#[derive(Serialize)]
struct CitationSuggestion {
    commit: String,
    path: String,
    start_line: u32,
    end_line: u32,
    reason: String,
}

fn citation_suggestions(
    pinned: &PinnedArgs,
    pins: &Pins,
    outline: &MarkdownOutline,
    scan_paths: &[String],
) -> Result<BTreeMap<usize, Vec<CitationSuggestion>>> {
    let scan_paths: Vec<_> = scan_paths.iter().map(String::as_str).collect();
    // The scan gets its own exact path policy, not the prepare citation policy.
    let snapshot = RepoSnapshot::pin(
        &pinned.repo,
        Revision::Commit(&pins.repo.commit),
        ReadPolicy {
            spec_path: &pins.spec_path,
            citation_paths: &scan_paths,
        },
    )
    .context("cannot pin local repository for citation discovery")?;
    let candidates = outline.candidates();
    let titles: Vec<_> = candidates.iter().map(|c| c.title.as_str()).collect();
    let matches = spec_discovery::discover(&snapshot, &scan_paths, &titles)
        .context("cannot discover candidate citations")?;
    ensure!(
        matches.len() == candidates.len(),
        "invalid discovery result count"
    );
    candidates
        .iter()
        .zip(matches)
        .filter(|(_, hits)| !hits.is_empty())
        .map(|(candidate, hits)| {
            let suggestions = hits
                .into_iter()
                .map(|hit| {
                    let lines = hit
                        .citation
                        .lines()
                        .context("discovery result lacks a line range")?;
                    Ok(CitationSuggestion {
                        commit: hit.citation.commit().to_owned(),
                        path: hit.citation.path().to_owned(),
                        start_line: lines.start,
                        end_line: lines.end,
                        reason: hit.reason.to_string(),
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            Ok((candidate.id.0, suggestions))
        })
        .collect()
}

fn outline_document(outline: &MarkdownOutline, pins: Pins) -> serde_json::Value {
    use serde_json::json;
    fn span(span: LineSpan) -> serde_json::Value {
        json!({"start_line": span.start, "end_line": span.end})
    }
    let mappings = outline
        .candidates()
        .iter()
        .filter_map(|candidate| {
            (!matches!(&candidate.identity, Identity::Explicit(_))).then_some(Mapping {
                candidate: candidate.id.0,
                requirement: None,
            })
        })
        .collect();
    let candidates = outline
        .candidates()
        .iter()
        .map(|candidate| {
            let identity = match &candidate.identity {
                Identity::Explicit(id) => json!({"kind": "explicit", "anchor": id}),
                Identity::Unanchored => json!({"kind": "unanchored"}),
                Identity::DuplicateAnchor(id) => json!({"kind": "duplicate_anchor", "anchor": id}),
                Identity::InvalidAnchor(anchor) => {
                    json!({"kind": "invalid_anchor", "anchor": anchor})
                }
            };
            let blocks = candidate.blocks.iter().map(|block| {
            let kind = match block.kind {
                BlockKind::Context => "context",
                BlockKind::Check => "check",
                BlockKind::Fence { closed: true } => "fence",
                BlockKind::Fence { closed: false } => "unclosed_fence",
            };
            json!({"kind": kind, "lines": span(block.span), "text": outline.raw(block.span)})
        }).collect::<Vec<_>>();
            json!({
                "candidate": candidate.id.0,
                "parent": candidate.parent.map(|id| id.0),
                "kind": candidate.kind,
                "title": candidate.title,
                "identity": identity,
                "declaration": span(candidate.declaration),
                "text": outline.raw(candidate.declaration),
                "blocks": blocks,
            })
        })
        .collect::<Vec<_>>();
    json!({
        "outline": candidates,
        "review_template": Review {
            version: REVIEW_VERSION, pins, reviewed: false, mappings, observations: Vec::new(),
        },
    })
}

fn read_review(path: &Path) -> Result<Review> {
    let mut bytes = Vec::new();
    let file = File::open(path).context("cannot open intake review")?;
    ensure!(
        file.metadata()?.is_file(),
        "intake review must be a regular file"
    );
    file.take((MAX_REVIEW_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .context("cannot read intake review")?;
    ensure!(
        bytes.len() <= MAX_REVIEW_BYTES,
        "intake review exceeds {MAX_REVIEW_BYTES} bytes"
    );
    serde_json::from_slice(&bytes).context("invalid intake review JSON")
}

fn prepare(
    repo: &RepoSnapshot,
    outline: &MarkdownOutline,
    pins: &Pins,
    review: Review,
) -> Result<(SpecSnapshot, Observations)> {
    ensure!(
        review.pins.spec == pins.spec,
        "review spec identity or exact byte digest does not match"
    );
    ensure!(
        review.pins.repo == pins.repo,
        "review repository identity or commit does not match"
    );
    ensure!(
        review.pins.spec_path == pins.spec_path,
        "review spec path does not match"
    );
    ensure!(
        review.pins.citation_paths == pins.citation_paths,
        "review citation allowlist does not match"
    );
    let mut ids = BTreeMap::new();
    for Mapping {
        candidate,
        requirement,
    } in review.mappings
    {
        let id = requirement
            .with_context(|| format!("candidate {candidate} needs a reviewed requirement ID"))?;
        ensure!(
            ids.insert(CandidateId(candidate), id).is_none(),
            "duplicate mapping for candidate {candidate}"
        );
    }
    let spec = outline.snapshot(&RevisionMapping {
        spec: review.pins.spec,
        ids,
    })?;
    let known_ids: BTreeSet<_> = spec.requirements.iter().map(|(id, _)| id).collect();
    let mut requirements = BTreeMap::new();
    let mut count = 0;
    for (row, supplied) in review.observations.into_iter().enumerate() {
        ensure!(
            known_ids.contains(&supplied.requirement),
            "observation {} has an unknown requirement ID",
            row + 1
        );
        ensure!(
            !requirements.contains_key(&supplied.requirement),
            "duplicate observation for requirement at row {}",
            row + 1
        );
        ensure!(
            supplied.coverage == Coverage::Unknown || !supplied.citations.is_empty(),
            "coverage in observation {} requires a line citation",
            row + 1
        );
        count += supplied.citations.len();
        ensure!(
            count <= MAX_CITATIONS,
            "intake review exceeds {MAX_CITATIONS} citations"
        );
        let mut evidence = Vec::new();
        for (index, citation) in supplied.citations.into_iter().enumerate() {
            ensure!(
                !citation.observation.trim().is_empty(),
                "observation {}, citation {} needs a supplied observation",
                row + 1,
                index + 1
            );
            ensure!(
                pins.citation_paths.contains(&citation.path),
                "observation {}, citation {} is outside the explicit allowlist",
                row + 1,
                index + 1
            );
            let location = repo
                .validate_citation(
                    &citation.path,
                    Some(LineRange {
                        start: citation.start_line,
                        end: citation.end_line,
                    }),
                )
                .with_context(|| {
                    format!(
                        "invalid location for observation {}, citation {}",
                        row + 1,
                        index + 1
                    )
                })?;
            // The location comes from validation. Coverage and note are the
            // operator's assertions; neither is computed from the Git blob.
            evidence.push(Evidence {
                link: EvidenceLink::File {
                    path: location.path().to_owned(),
                    lines: location.lines().map(|range| (range.start, range.end)),
                },
                note: citation.observation,
            });
        }
        requirements.insert(
            supplied.requirement,
            Assessment {
                coverage: supplied.coverage,
                evidence,
            },
        );
    }
    let observations = Observations {
        spec: spec.reference.clone(),
        repo: pins.repo.clone(),
        requirements,
    };
    Ok((spec, observations))
}

fn write_json(mut output: impl Write, value: &impl Serialize) -> Result<()> {
    serde_json::to_writer_pretty(&mut output, value)?;
    output.write_all(b"\n")?;
    output.flush()?;
    Ok(())
}
