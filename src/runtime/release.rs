//! Resolve release evidence on the board's single writer for both ship and import.
use super::*;
use panda_board::{Dependency, Input, Product};

pub const EVIDENCE_OP: &str = "release-evidence-v1";

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    pub commit: String,
    pub deployment: String,
    pub inputs: Vec<Product>,
}

fn pin(p: &Product) -> Input {
    Input {
        product_id: p.id,
        revision: p.revision,
    }
}

fn deliveries(board: &Board, id: i64) -> Result<Vec<Product>> {
    board
        .dependencies(id)?
        .into_iter()
        .map(|dep| {
            let Dependency::Delivery { card_id, name } = dep else {
                bail!("unexpected non-delivery dependency in release graph");
            };
            let p = board
                .output(card_id, &name)?
                .with_context(|| format!("missing {name} from card {card_id}"))?;
            ensure!(
                p.card_id == card_id && p.name == name,
                "delivery identity mismatch"
            );
            Ok(p)
        })
        .collect()
}

fn typed<'a>(inputs: &'a [Product], name: &str, kind: &str) -> Result<&'a Product> {
    let p = feature::one_input(inputs, &[name])?;
    ensure!(p.kind == kind, "invalid kind for {name}");
    Ok(p)
}

fn payload(p: &Product) -> Result<Value> {
    Ok(serde_json::from_str(&p.payload)?)
}

fn exact(product: &Product, inputs: &[Product]) -> Result<()> {
    ensure!(
        product.inputs.len() == inputs.len()
            && inputs.iter().all(|p| product.inputs.contains(&pin(p))),
        "{} references different graph inputs",
        product.name
    );
    Ok(())
}

fn guarded(
    board: &Board,
    db: &Connection,
    id: i64,
    task: &Job,
    inputs: &[Product],
    integrated: &Product,
    verified: &Product,
) -> Result<()> {
    let brief = task.feature.as_ref().context("missing release brief")?;
    ensure!(brief.release, "feature did not authorize a release");
    let parent = board
        .get_card(id)?
        .parent_id
        .context("missing feature parent")?;
    let node = |p: &Product, key: &str| -> Result<()> {
        let upstream = job(db, p.card_id)?;
        ensure!(
            board.get_card(p.card_id)?.parent_id == Some(parent)
                && upstream.feature.as_ref() == Some(brief)
                && upstream.key == key
                && upstream.kind == p.kind
                && upstream.output == p.name,
            "{} is not the expected node of this feature",
            p.name
        );
        Ok(())
    };
    let plan = typed(inputs, "work-graph", "planning")?;
    node(plan, "feature-plan")?;
    node(integrated, "integrate")?;
    node(verified, "verify")?;

    // Check both producers' recorded inputs against their current graph, not
    // just a shared commit or a review with a coincidentally matching verdict.
    let build = deliveries(board, integrated.card_id)?;
    let check = deliveries(board, verified.card_id)?;
    ensure!(
        build.len() == 4 && check.len() == 4,
        "unexpected guarded build/check graph"
    );
    exact(integrated, &build)?;
    exact(verified, &check)?;
    let implementation = typed(&build, "implementation", "implementation")?;
    let approval = typed(&build, "approved-specification", "review")?;
    let spec = feature::one_input(&build, &["specification", "revised-work"])?;
    node(implementation, "implement")?;
    node(approval, "approval")?;
    node(
        spec,
        if spec.name == "specification" {
            "definition"
        } else {
            "revision"
        },
    )?;
    ensure!(
        build.contains(plan)
            && [integrated, plan, approval, spec]
                .iter()
                .all(|p| check.contains(p)),
        "build and verification do not share the exact plan, specification and approval"
    );
    exact(
        implementation,
        &[plan.clone(), approval.clone(), spec.clone()],
    )?;
    ensure!(
        spec.inputs.contains(&pin(plan))
            && approval.inputs.contains(&pin(plan))
            && approval.inputs.contains(&pin(spec)),
        "approval does not cover the exact specification and plan"
    );
    let approved = payload(approval)?;
    let created = approved["created_cards"]
        .as_array()
        .context("approval has no execution graph")?;
    ensure!(
        approved["verdict"] == "approved"
            && created
                == &[
                    json!(implementation.card_id),
                    json!(integrated.card_id),
                    json!(verified.card_id),
                    json!(id)
                ],
        "execution graph was not created by this approval"
    );
    let criteria = feature::contract(task, inputs)?.context("missing release scope contract")?;
    ensure!(
        payload(integrated)?[scope::AUDIT]["criteria"] == criteria,
        "integration audit covers a different release scope"
    );
    Ok(())
}

pub fn evidence(board: &Board, id: i64) -> Result<Evidence> {
    require_builtin_project(board, id)?;
    let db = database()?;
    let task = job(&db, id)?;
    ensure!(
        task.kind == "release" && task.key == "release",
        "expected a release card"
    );
    resolve(board, &db, id, &task)
}

pub(super) fn resolve(board: &Board, db: &Connection, id: i64, task: &Job) -> Result<Evidence> {
    require_builtin_project(board, id)?;
    let mut inputs = deliveries(board, id)?;
    for product in &inputs {
        require_builtin_project(board, product.card_id)?;
    }
    let is_guarded = task.feature.is_some();
    ensure!(
        inputs.len() == if is_guarded { 3 } else { 2 },
        "unexpected release graph"
    );
    let integrated = typed(&inputs, "integrated-revision", "integration")?;
    let verified = typed(&inputs, "verification-result", "verification")?;
    ensure!(
        verified.inputs.contains(&pin(integrated)),
        "verification references a different build"
    );
    let source = payload(integrated)?;
    let commit = source["commit"]
        .as_str()
        .context("integration has no commit")?;
    ensure!(
        matches!(commit.len(), 40 | 64) && commit.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid commit"
    );
    let check = payload(verified)?;
    ensure!(
        check["verdict"] == "passed" && check["commit"] == commit,
        "this commit did not pass verification"
    );
    if is_guarded {
        guarded(board, db, id, task, &inputs, integrated, verified)?;
    }
    // Keep the specific build and graph diagnostics above. Check every
    // transitive pin before constructing or returning any release evidence.
    check_input_scope(board, &inputs)?;
    inputs.sort_by_key(|p| p.id);
    // A guarded receipt must match the evidence actually submitted, not a
    // successor verification of the same SHA. The existing journal and wire
    // format already carry the ID across promotion; no schema bump is needed.
    let deployment = if is_guarded {
        let pins: Vec<_> = inputs.iter().map(pin).collect();
        let encoded = serde_json::to_vec(&(EVIDENCE_OP, id, commit, pins))?;
        format!(
            "card-{id}-evidence-{}",
            hex::encode(Sha256::digest(encoded))
        )
    } else {
        format!("card-{id}-{commit}")
    };
    Ok(Evidence {
        commit: commit.into(),
        deployment,
        inputs,
    })
}
