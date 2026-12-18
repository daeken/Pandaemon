//! Reusable local feature workflow. Each expansion is keyed by its producer,
//! and waits for a named delivery, so an interrupted publication is retryable.
use super::*;
use panda_board::{Product, SeedCard, SeedDependency, SeedDependencyKind, SeedParent, SeedTarget};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Brief {
    id: String,
    title: String,
    actor: String,
    #[serde(default)]
    acceptance_checks: Vec<String>,
    #[serde(default)]
    pub(super) release: bool,
}

struct Step<'a> {
    key: &'a str,
    kind: &'a str,
    title: &'a str,
    description: &'a str,
    output: &'a str,
    needs: Vec<(SeedTarget, &'a str)>,
}

fn create(
    board: &mut Board,
    brief: &Brief,
    parent: Option<i64>,
    scope: &str,
    steps: &[Step<'_>],
) -> Result<Vec<i64>> {
    require_builtin_project(board, parent.unwrap_or(BUILTIN_ROOT))?;
    let db = database()?;
    let mut cards = Vec::new();
    let mut deps = Vec::new();
    let mut jobs = Vec::new();
    let mut existing = Vec::new();
    for (i, step) in steps.iter().enumerate() {
        let key = format!("{scope}/{i}");
        let job = Job {
            key: step.key.into(),
            kind: step.kind.into(),
            output: step.output.into(),
            description: step.description.into(),
            feature: Some(brief.clone()),
        };
        let encoded = serde_json::to_string(&job)?;
        if let Some((id, previous)) = db
            .query_row(
                "SELECT card_id,job FROM runtime_meta WHERE job_key=?1",
                [&key],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        {
            let previous: Job = serde_json::from_str(&previous)?;
            ensure!(
                previous.feature == job.feature && previous.key == job.key,
                "feature ID or output already used for a different request"
            );
            existing.push(id);
        }
        jobs.push((key, encoded));
        let parent = match parent {
            Some(id) => SeedParent::Existing(id),
            None if i == 0 => SeedParent::Existing(BUILTIN_ROOT),
            None => SeedParent::New(0),
        };
        cards.push(SeedCard {
            parent,
            title: step.title.into(),
            column: Column::Backlog,
            pause: Pause::Inherit,
        });
        for (target, output) in &step.needs {
            deps.push(SeedDependency {
                card: i,
                target: target.clone(),
                kind: SeedDependencyKind::Delivery((*output).into()),
            });
        }
    }
    if !existing.is_empty() {
        ensure!(
            existing.len() == steps.len(),
            "incomplete feature expansion"
        );
        return Ok(existing);
    }
    let actor = Attribution {
        actor: if parent.is_none() {
            brief.actor.clone()
        } else {
            "Pandaemon".into()
        },
        origin: Some(scope.into()),
        reason: Some("Create reviewed feature work".into()),
    };
    let cards = board.seed_graph_with(&cards, &deps, &actor, |tx, rows| {
        for (row, (key, encoded)) in rows.iter().zip(&jobs) {
            tx.execute(
                "INSERT INTO runtime_meta(card_id,job_key,job) VALUES(?1,?2,?3)",
                params![row.id, key, encoded],
            )?;
        }
        Ok(())
    })?;
    Ok(cards.iter().map(|c| c.id).collect())
}

pub fn start(board: &mut Board, msg: &Value) -> Result<Value> {
    // This is a Pandaemon development command, not an import or a
    // project-targeted operation. Do not silently discard a project selector.
    ensure!(
        msg.as_object()
            .is_some_and(|fields| fields.keys().all(|key| {
                matches!(
                    key.as_str(),
                    "op" | "id" | "title" | "actor" | "acceptance_checks" | "release"
                )
            })),
        "guarded feature creation is built-in only; unexpected request fields"
    );
    let brief: Brief = serde_json::from_value(msg.clone())?;
    ensure!(
        (1..=80).contains(&brief.id.len())
            && brief
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b)),
        "use a short feature ID with letters, digits, dots, dashes or underscores"
    );
    ensure!(
        !brief.title.trim().is_empty()
            && brief.title.len() <= 4096
            && !brief.actor.trim().is_empty()
            && brief.actor.len() <= 128,
        "invalid feature title or actor"
    );
    scope::validate_checks(&brief.acceptance_checks, false)?;
    let ids = create(
        board,
        &brief,
        None,
        &format!("feature/{}", brief.id),
        &[
            Step {
                key: "feature",
                kind: "project",
                title: &brief.title,
                description: "Reviewed feature",
                output: "",
                needs: vec![],
            },
            Step {
                key: "feature-plan",
                kind: "planning",
                title: "Plan the requested change",
                description: "Plan the feature described in job.feature.title. Identify the scope, test cases, risks and acceptance criteria. Specification and independent review follow automatically.",
                output: "work-graph",
                needs: vec![],
            },
        ],
    )?;
    Ok(json!({"feature":ids[0],"planning":ids[1]}))
}

/// A display-only verdict from the verification card's latest delivery.
/// Done by itself is not a pass, and a pass does not record Git promotion or release.
/// Reopened or edited work and superseded inputs have no current verdict here.
pub fn verification_outcome(
    board: &Board,
    card: &panda_board::Card,
) -> Result<Option<&'static str>> {
    if card.column != Column::Done {
        return Ok(None);
    }
    let Some(result) = board.latest_completed_product(card.id)? else {
        return Ok(None);
    };
    if result.kind != "verification" {
        return Ok(None);
    }
    let Some(integrated) = current_verification_build(board, card, &result)? else {
        return Ok(None);
    };
    let result_payload = payload(&result)?;
    let commit = &payload(&integrated)?["commit"];
    if commit.as_str().is_none() || result_payload["commit"] != *commit {
        return Ok(None);
    }
    Ok(
        match (result.name.as_str(), result_payload["verdict"].as_str()) {
            ("verification-result", Some("passed")) => Some("passed"),
            ("failed-verification", Some("failed")) => Some("failed"),
            _ => None,
        },
    )
}

fn current_verification_build(
    board: &Board,
    card: &panda_board::Card,
    result: &Product,
) -> Result<Option<Product>> {
    let mut integrated = None;
    let dependencies = board.dependencies(card.id)?;
    if result.inputs.len() != dependencies.len() {
        return Ok(None);
    }
    for dependency in dependencies {
        let panda_board::Dependency::Delivery { card_id, name } = dependency else {
            return Ok(None);
        };
        let Some(input) = board.output(card_id, &name)? else {
            return Ok(None);
        };
        let producer = board.get_card(card_id)?;
        if !pins(result, &input)
            || input.card_id != card_id
            || producer.parent_id != card.parent_id
            || producer.column != Column::Done
        {
            return Ok(None);
        }
        if name == "integrated-revision" {
            if integrated.is_some() || input.kind != "integration" {
                return Ok(None);
            }
            integrated = Some(input);
        }
    }
    Ok(integrated)
}

pub fn check_pair(job: &Job, inputs: &[Product]) -> Result<()> {
    if !matches!(
        job.kind.as_str(),
        "implementation" | "verification" | "integration"
    ) || (job.kind == "integration" && job.feature.is_none())
    {
        return Ok(());
    }
    let Some(approval) = inputs.iter().find(|p| p.name == "approved-specification") else {
        return Ok(());
    };
    let spec = inputs
        .iter()
        .find(|p| matches!(p.name.as_str(), "specification" | "revised-work"))
        .context("missing specification")?;
    ensure!(
        approval
            .inputs
            .iter()
            .any(|i| i.product_id == spec.id && i.revision == spec.revision),
        "approval covers a different specification"
    );
    Ok(())
}

pub(super) fn one_input<'a>(inputs: &'a [Product], names: &[&str]) -> Result<&'a Product> {
    let mut matches = inputs.iter().filter(|p| names.contains(&p.name.as_str()));
    let input = matches
        .next()
        .with_context(|| format!("missing feature input: {}", names.join(" or ")))?;
    ensure!(matches.next().is_none(), "ambiguous feature input");
    Ok(input)
}

fn payload(product: &Product) -> Result<Value> {
    Ok(serde_json::from_str(&product.payload)?)
}

fn pins(product: &Product, input: &Product) -> bool {
    product
        .inputs
        .iter()
        .any(|i| i.product_id == input.id && i.revision == input.revision)
}

pub fn contract(job: &Job, inputs: &[Product]) -> Result<Option<Value>> {
    let Some(brief) = &job.feature else {
        return Ok(None);
    };
    if matches!(job.kind.as_str(), "verification" | "release") {
        let integrated = payload(one_input(inputs, &["integrated-revision"])?)?;
        scope::require_audit(
            &integrated,
            integrated["commit"]
                .as_str()
                .context("missing integration commit")?,
        )?;
    }
    let plan = if job.kind == "planning" {
        Vec::new()
    } else {
        let plan = one_input(inputs, &["work-graph"])?;
        // A successor plan must not silently replace the plan seen by the
        // prior draft, review, or approval. Restart from planning instead.
        for upstream in inputs.iter().filter(|p| {
            matches!(
                p.name.as_str(),
                "specification" | "revised-work" | "review" | "approved-specification"
            )
        }) {
            ensure!(
                pins(upstream, plan),
                "feature input is bound to a different acceptance plan"
            );
        }
        scope::planned_checks(&payload(plan)?)?
    };
    Ok(Some(serde_json::to_value(scope::criteria(
        &brief.title,
        &brief.acceptance_checks,
        &plan,
    ))?))
}

pub fn check_delivery(
    job: &Job,
    snapshot: &Value,
    result: &mut Value,
    verdict: &str,
) -> Result<()> {
    result
        .as_object_mut()
        .context("result must be an object")?
        .remove(scope::AUDIT);
    if job.feature.is_none() {
        return Ok(());
    }
    // Derive the contract again from the persisted original brief and exact
    // input products, rather than accepting a model-supplied replacement.
    let inputs: Vec<Product> = serde_json::from_value(snapshot["inputs"].clone())?;
    let criteria = contract(job, &inputs)?.context("missing feature contract")?;
    match job.kind.as_str() {
        "planning" => {
            scope::planned_checks(result)?;
        }
        "specification" | "revision" | "review" => {
            let criteria: Vec<scope::Criterion> = serde_json::from_value(criteria)?;
            let covered = scope::check_coverage(&criteria, &result["scope_checks"])?;
            if job.kind == "review" && verdict == "approved" {
                let proposal = payload(one_input(&inputs, &["specification", "revised-work"])?)?;
                ensure!(
                    covered && scope::check_coverage(&criteria, &proposal["scope_checks"])?,
                    "cannot approve a feature with unresolved scope gaps"
                );
            }
        }
        "integration" => {
            scope::validate_integration(&criteria, result, &[])?;
            scope::require_sources(&result["scope_checks"])?;
            result[scope::AUDIT] =
                json!({"version":1,"commit":result["commit"],"criteria":criteria});
        }
        _ => {}
    }
    Ok(())
}

pub fn advance(
    board: &mut Board,
    lease: &Claim,
    job: &Job,
    brief: &Brief,
    verdict: &str,
) -> Result<Option<Vec<i64>>> {
    use SeedTarget::{Existing, New};
    if !matches!(job.key.as_str(), "feature-plan" | "approval") {
        return Ok(None);
    }
    let producer = lease.card_id;
    let parent = board
        .get_card(producer)?
        .parent_id
        .context("feature parent missing")?;
    let scope = format!("feature/{}/after/{producer}", brief.id);
    let steps = if job.key == "feature-plan" || verdict == "changes_requested" {
        let mut draft = Step {
            key: "definition",
            kind: "specification",
            title: "Specify the change",
            description: "Translate the brief and the plan into precise behavior, exclusions, counterexamples and acceptance checks.",
            output: "specification",
            needs: vec![(Existing(producer), "work-graph")],
        };
        let mut review = Step {
            key: "approval",
            kind: "review",
            title: "Review the specification independently",
            description: "Check the exact proposed specification against the brief and evidence. Use approved only when it is sufficient, otherwise return changes_requested and precise corrective requirements.",
            output: "approved-specification",
            needs: vec![(Existing(producer), "work-graph")],
        };
        if job.key == "approval" {
            let plan = plan_input(board, lease)?;
            review.needs = vec![plan.clone()];
            let previous = spec_input(board, lease)?;
            draft = Step {
                key: "revision",
                kind: "revision",
                title: "Address the review",
                description: "Revise the exact previous specification using the review. Include a complete replacement and executable acceptance criteria.",
                output: "revised-work",
                needs: vec![previous, (Existing(producer), "review"), plan],
            };
            review.needs.push((Existing(producer), "review"));
        }
        review.needs.push((New(0), draft.output));
        vec![draft, review]
    } else {
        ensure!(verdict == "approved", "invalid review verdict");
        let spec = spec_input(board, lease)?;
        let approval = (Existing(producer), "approved-specification");
        let plan = plan_input(board, lease)?;
        let mut execution = vec![
            Step {
                key: "implement",
                kind: "implementation",
                title: "Implement the approved change",
                description: "Implement only the exact approved specification, including regression tests. Work in this card's checkout and summarize the evidence.",
                output: "implementation",
                needs: vec![spec.clone(), approval.clone(), plan.clone()],
            },
            Step {
                key: "integrate",
                kind: "integration",
                title: "Integrate the implementation",
                description: "Inspect the combined revision in the separate integration checkout and record its full commit ID.",
                output: "integrated-revision",
                needs: vec![
                    (New(0), "implementation"),
                    spec.clone(),
                    approval.clone(),
                    plan.clone(),
                ],
            },
            Step {
                key: "verify",
                kind: "verification",
                title: "Verify the integrated revision",
                description: "Run the agreed checks on the exact integration commit. Report commands and limitations. Return failed if the evidence is incomplete.",
                output: "verification-result",
                needs: vec![
                    (New(1), "integrated-revision"),
                    spec,
                    approval,
                    plan.clone(),
                ],
            },
        ];
        if brief.release {
            execution.push(Step {
                key: "release",
                kind: "release",
                title: "Release the verified server",
                description: "Submit the verified revision to the local supervisor.",
                output: "release-result",
                needs: vec![
                    (New(1), "integrated-revision"),
                    (New(2), "verification-result"),
                    plan,
                ],
            });
        }
        execution
    };
    Ok(Some(create(board, brief, Some(parent), &scope, &steps)?))
}

fn plan_input(board: &Board, lease: &Claim) -> Result<(SeedTarget, &'static str)> {
    for input in &lease.inputs {
        let product = board.get_product(input.product_id)?;
        if product.name == "work-graph" {
            let current = board
                .output(product.card_id, "work-graph")?
                .context("missing feature plan")?;
            ensure!(
                current.id == product.id && current.revision == input.revision,
                "feature plan was superseded"
            );
            return Ok((SeedTarget::Existing(product.card_id), "work-graph"));
        }
    }
    bail!("missing feature plan")
}

fn spec_input(board: &Board, lease: &Claim) -> Result<(SeedTarget, &'static str)> {
    for input in &lease.inputs {
        let product = board.get_product(input.product_id)?;
        let name = match product.name.as_str() {
            "specification" => "specification",
            "revised-work" => "revised-work",
            _ => continue,
        };
        let current = board
            .output(product.card_id, name)?
            .context("missing specification")?;
        ensure!(
            current.id == product.id && current.revision == input.revision,
            "reviewed specification was superseded"
        );
        return Ok((SeedTarget::Existing(product.card_id), name));
    }
    bail!("missing review input")
}
