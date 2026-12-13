//! A small, executable first backlog. A planner's delivery materializes the
//! downstream graph exactly once. The scheduler itself only sees named outputs.
use super::*;
use panda_board::{
    Attribution, Column, Pause, SeedCard, SeedDependency, SeedDependencyKind, SeedParent,
    SeedTarget,
};

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Job {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feature: Option<feature::Brief>,
    pub key: String,
    pub kind: String,
    pub description: String,
    pub output: String,
}

struct Step {
    key: &'static str,
    title: &'static str,
    kind: &'static str,
    description: &'static str,
    output: &'static str,
    needs: &'static [&'static str],
}

const FEATURE: &str = "Show completed child counts on the board";

const STEPS: &[Step] = &[
    Step {
        key: "definition",
        title: "Specify the completed-child count",
        kind: "specification",
        description: "Define the numerator and denominator shown on each card. Draft v1 should explicitly leave the treatment of Ideas for review.",
        output: "specification",
        needs: &["plan"],
    },
    Step {
        key: "challenge",
        title: "Review v1 and request a revision",
        kind: "review",
        description: "Independently inspect the draft. Request changes to settle Ideas, grandchildren, and adverse verdicts. Return changes_requested and explain the test cases.",
        output: "revision-request",
        needs: &["definition"],
    },
    Step {
        key: "revision",
        title: "Resolve the review and publish v2",
        kind: "revision",
        description: "Address the review. Include a truth table and acceptance tests. Only direct committed children belong in the denominator. Done children count even for adverse verdicts.",
        output: "revised-work",
        needs: &["definition", "challenge"],
    },
    Step {
        key: "approval",
        title: "Independently review the revised criteria",
        kind: "review",
        description: "Check the exact revised definition against the review. Return approved if it resolves every issue, otherwise changes_requested. An adverse verdict cannot unlock implementation.",
        output: "approved-specification",
        needs: &["revision", "challenge"],
    },
    Step {
        key: "implement",
        title: "Add the child counts to Pandaemon",
        kind: "implementation",
        description: "Implement the approved definition in the native board and the Rust board response. Add regression tests and report evidence. Stay in this card's worktree. Do not merge, push, or deploy.",
        output: "implementation",
        needs: &["revision", "approval"],
    },
    Step {
        key: "integrate",
        title: "Integrate the reviewed change separately",
        kind: "integration",
        description: "Combine the implementation commit with the designated base in a separate integration worktree. Record the exact combined revision. Do not push or modify main.",
        output: "integrated-revision",
        needs: &["implement", "approval"],
    },
    Step {
        key: "verify",
        title: "Verify the exact combined revision",
        kind: "verification",
        description: "Run the Rust workspace tests and native client tests for this exact revision. Check the approved truth table. Report the checked commit and evidence. Return passed only on success.",
        output: "verification-result",
        needs: &["integrate", "revision", "approval"],
    },
    Step {
        key: "release",
        title: "Rehearse failure and deploy the verified build",
        kind: "release",
        description: "From the exact verified integration revision, rehearse a broken candidate, then supervise the working build. Confirm the previous release can read current data. Attach both receipts.",
        output: "release-result",
        needs: &["integrate", "verify"],
    },
];

const LATER: &[(&str, &str)] = &[
    (
        "Add an authenticated HTTP event stream",
        "Add revision-checked edits and resumable board events. Detect missed ranges and refresh the affected state.",
    ),
    (
        "Harden worker sessions and credentials",
        "Isolate project shells and verify that siblings cannot impersonate another attempt or access provider credentials.",
    ),
    (
        "Recover workspaces and reconcile ambiguous operations",
        "On restart inspect the recorded operation and retained worktree before offering a retry. Surface unresolved outcomes.",
    ),
    (
        "Support decision cards on iPhone",
        "Sync a private inbox with the Mac and deliver opaque notifications, deduplicated by assignment revision.",
    ),
    (
        "Add context checkpoints and retrieval",
        "Keep exact source ranges, search and pin findings, and recover after compaction without splitting tool exchanges.",
    ),
    (
        "Add remote workers and resource leases",
        "Preserve machine and resource ownership until operations are fenced. Test exclusive requests and priority queues.",
    ),
    (
        "Add Jev and adversarial review",
        "Use independent confirmation for contested criteria. Degrade gracefully when provider access is unavailable.",
    ),
];

fn record(db: &Connection, card: i64, job: &Job) -> Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO runtime_meta(card_id,job_key,job) VALUES(?1,?2,?3)",
        params![card, job.key, serde_json::to_string(job)?],
    )?;
    Ok(())
}

// Rebuild the binding from revision-one provenance if interrupted between the
// board transaction and the runtime metadata transaction. Titles are editable.
fn seed(
    board: &mut Board,
    tag: &str,
    cards: &[SeedCard],
    deps: &[SeedDependency],
) -> Result<Vec<i64>> {
    let mut ids = Vec::new();
    for card in board.cards()? {
        let first = board
            .history(card.id)?
            .into_iter()
            .next()
            .context("missing original revision")?;
        if first.attribution.origin.as_deref() == Some(tag) {
            ids.push(card.id);
        }
    }
    if ids.is_empty() {
        let actor = Attribution {
            actor: "Pandaemon".into(),
            reason: Some("Bootstrap work graph".into()),
            origin: Some(tag.into()),
        };
        ids = board
            .seed_graph(cards, deps, &actor)?
            .iter()
            .map(|c| c.id)
            .collect();
    }
    ensure!(ids.len() == cards.len(), "incomplete seed graph for {tag}");
    Ok(ids)
}

fn child(parent: SeedParent, title: &str, column: Column) -> SeedCard {
    SeedCard {
        parent,
        title: title.into(),
        column,
        pause: Pause::Inherit,
    }
}

pub fn bootstrap(board: &mut Board) -> Result<Value> {
    let mut db = database()?;
    let mut cards = vec![
        child(SeedParent::Existing(1), FEATURE, Column::Backlog),
        child(
            SeedParent::New(0),
            "Plan Pandaemon’s first self-hosted change",
            Column::Backlog,
        ),
    ];
    cards.extend(
        LATER
            .iter()
            .map(|(title, _)| child(SeedParent::Existing(1), title, Column::Ideas)),
    );
    let ids = seed(board, "pandaemon/bootstrap/v1", &cards, &[])?;
    let tx = db.transaction()?;
    record(&tx, ids[0], &Job { feature:None,key:"feature".into(), kind:"project".into(), description:"A complete planning, review, implementation, integration, verification and supervised release exercise.".into(), output:String::new() })?;
    record(
        &tx,
        ids[1],
        &Job {
            feature: None,
            key: "plan".into(),
            kind: "planning".into(),
            description: format!(
                "Plan the change '{FEATURE}'. The runtime will instantiate these cards when the plan is delivered: {}. Include the deliberate revision and independent approval gate.",
                STEPS.iter().map(|s| s.title).collect::<Vec<_>>().join(", ")
            ),
            output: "work-graph".into(),
        },
    )?;
    for (i, (_, text)) in LATER.iter().enumerate() {
        record(
            &tx,
            ids[i + 2],
            &Job {
                feature: None,
                key: format!("later-{i}"),
                kind: "implementation".into(),
                description: text.to_string(),
                output: "implementation".into(),
            },
        )?;
    }
    tx.commit()?;
    Ok(json!({"feature":ids[0],"planning":ids[1],"ideas":&ids[2..]}))
}

pub fn materialize(board: &mut Board, planner: i64) -> Result<Vec<i64>> {
    let parent = board
        .get_card(planner)?
        .parent_id
        .context("planner needs a feature")?;
    let mut cards = Vec::new();
    let mut deps = Vec::new();
    for (index, step) in STEPS.iter().enumerate() {
        cards.push(child(
            SeedParent::Existing(parent),
            step.title,
            Column::Backlog,
        ));
        for &key in step.needs {
            let (target, name) = if key == "plan" {
                (SeedTarget::Existing(planner), "work-graph")
            } else {
                let target = STEPS
                    .iter()
                    .position(|s| s.key == key)
                    .context("unknown plan step")?;
                (SeedTarget::New(target), STEPS[target].output)
            };
            deps.push(SeedDependency {
                card: index,
                target,
                kind: SeedDependencyKind::Delivery(name.into()),
            });
        }
    }
    let ids = seed(board, "pandaemon/plan/v1", &cards, &deps)?;
    let mut db = database()?;
    let tx = db.transaction()?;
    for (&id, step) in ids.iter().zip(STEPS) {
        record(
            &tx,
            id,
            &Job {
                feature: None,
                key: step.key.into(),
                kind: step.kind.into(),
                output: step.output.into(),
                description: step.description.into(),
            },
        )?;
    }
    tx.commit()?;
    Ok(ids)
}
