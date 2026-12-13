//! Opt-in historical count observations. The verifier attests the snapshot
//! facts and measurements; the controller checks pins, shape and consistency.
use anyhow::{Context, Result, ensure};
use panda_board::{Board, Column, Input, Product};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub(super) const RULES: &str = "count_rules_v1";
pub(super) const CASES: &str = "count_cases_v1";
const MAX_CASES: usize = 8;
const MAX_LINEAGE: usize = 8;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
enum Rule {
    DirectCommittedChildren,
    ExplicitlyBlockedDescendants,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Address {
    product_id: i64,
    revision: i64,
}

impl Address {
    fn input(&self) -> Input {
        Input {
            product_id: self.product_id,
            revision: self.revision,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RuleRef {
    id: Rule,
    definition: Address,
    review: Address,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged, deny_unknown_fields)]
enum Contribution {
    Children { completed: bool, committed: bool },
    Descendants { blocked: bool },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Case {
    rule: RuleRef,
    lineage: Vec<i64>,
    column: Column,
    expected: Contribution,
    observed: Contribution,
}

impl Case {
    pub(super) fn rule_addresses(&self) -> (Input, Input) {
        (self.rule.definition.input(), self.rule.review.input())
    }

    fn contribution(&self) -> Contribution {
        match self.rule.id {
            Rule::DirectCommittedChildren => Contribution::Children {
                completed: self.lineage.len() == 2 && self.column == Column::Done,
                committed: self.lineage.len() == 2 && self.column != Column::Ideas,
            },
            Rule::ExplicitlyBlockedDescendants => Contribution::Descendants {
                blocked: self.column == Column::Blocked,
            },
        }
    }

    pub(super) fn explanation(&self) -> String {
        let root = self.lineage[0];
        let subject = self.lineage.last().unwrap();
        let lineage = self
            .lineage
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(" → ");
        let result = match self.observed {
            Contribution::Children {
                completed,
                committed,
            } => format!(
                "{}; completed numerator contribution {}, committed denominator contribution {}",
                if self.lineage.len() != 2 {
                    "excluded because it was not a direct child"
                } else if self.column == Column::Ideas {
                    "excluded because it was in Ideas"
                } else if completed {
                    "included in both counts because it was a direct Done child"
                } else {
                    "included only in the denominator because it was a direct committed child, not Done"
                },
                u8::from(completed),
                u8::from(committed),
            ),
            Contribution::Descendants { blocked } => format!(
                "{}; blocked descendant contribution {}",
                if blocked {
                    "counted because it was a strict descendant in Blocked"
                } else {
                    "excluded because it was not in Blocked"
                },
                u8::from(blocked),
            ),
        };
        format!(
            "In the verifier's historical snapshot, card #{subject} relative to card #{root} \
             ({lineage}; {:?}) was {result}. Verifier-attested expected and observed contributions agree \
             (reviewed rule in product {} rev {}; approval product {} rev {}).",
            self.column,
            self.rule.definition.product_id,
            self.rule.definition.revision,
            self.rule.review.product_id,
            self.rule.review.revision,
        )
    }
}

fn rules(value: &Value) -> Result<Vec<Rule>> {
    let count = value
        .as_array()
        .context("count_rules_v1 must be an array")?
        .len();
    ensure!((1..=2).contains(&count), "invalid count_rules_v1 length");
    // Keep error text independent of supplied strings.
    let rules: Vec<Rule> = serde_json::from_value(value.clone())
        .ok()
        .context("invalid count rule")?;
    ensure!(
        rules.len() == 1 || rules[0] != rules[1],
        "duplicate count rule"
    );
    Ok(rules)
}

fn exact(board: &Board, input: &Input) -> Result<Product> {
    ensure!(
        input.product_id > 0 && input.revision > 0,
        "invalid case product address"
    );
    let product = board.get_product(input.product_id)?;
    ensure!(
        product.revision == input.revision,
        "case input revision mismatch"
    );
    Ok(product)
}

fn pinned_product(board: &Board, inputs: &[Input], kind: &str, name: &str) -> Result<Product> {
    let mut found = None;
    for input in inputs {
        let p = exact(board, input)?;
        if p.kind == kind && p.name == name {
            ensure!(found.is_none(), "ambiguous count case provenance");
            found = Some(p);
        }
    }
    found.context("missing count case provenance")
}

fn facts(value: &Value) -> Result<Vec<Case>> {
    let count = value
        .as_array()
        .context("count_cases_v1 must be an array")?
        .len();
    ensure!(
        (1..=MAX_CASES).contains(&count) && value.to_string().len() <= 8192,
        "invalid count_cases_v1 size"
    );
    let cases: Vec<Case> = serde_json::from_value(value.clone())
        .ok()
        .context("invalid count case shape")?;
    let mut parents = HashMap::new();
    let mut columns = HashMap::new();
    let mut identities = HashSet::new();
    for case in &cases {
        ensure!(
            (2..=MAX_LINEAGE).contains(&case.lineage.len())
                && case.lineage.iter().all(|id| *id > 0)
                && case.lineage.iter().collect::<HashSet<_>>().len() == case.lineage.len(),
            "invalid case lineage"
        );
        let root = case.lineage[0];
        let subject = *case.lineage.last().unwrap();
        ensure!(
            identities.insert((case.rule.id, root, subject)),
            "duplicate count case identity"
        );
        ensure!(
            columns
                .insert(subject, case.column)
                .is_none_or(|old| old == case.column),
            "conflicting case columns"
        );
        for pair in case.lineage.windows(2) {
            ensure!(
                parents
                    .insert(pair[1], pair[0])
                    .is_none_or(|old| old == pair[0]),
                "conflicting case parents"
            );
        }
        ensure!(
            case.expected == case.contribution() && case.observed == case.expected,
            "count case contributions disagree with the reviewed rule or one another"
        );
    }
    for &id in parents.keys() {
        let mut visited = HashSet::new();
        let mut node = id;
        while let Some(&parent) = parents.get(&node) {
            ensure!(visited.insert(node), "cyclic case snapshot");
            node = parent;
        }
    }
    Ok(cases)
}

/// Validate the same recorded pins at publication and at read-back. This never
/// resolves a current output, consults a card's current facts, or runs a check.
pub(super) fn validated(
    board: &Board,
    inputs: &[Input],
    result: &Value,
    cases: &Value,
) -> Result<(i64, Vec<Case>)> {
    ensure!(
        result["verdict"] == "passed",
        "count cases require a passing verification"
    );
    let cases = facts(cases)?;
    let integration = pinned_product(board, inputs, "integration", "integrated-revision")?;
    let revision: Value = serde_json::from_str(&integration.payload)?;
    ensure!(
        super::answers::full_commit(&revision["commit"]).is_some()
            && revision["commit"] == result["commit"],
        "count case commit mismatch"
    );
    let implementation = pinned_product(
        board,
        &integration.inputs,
        "implementation",
        "implementation",
    )?;
    for case in &cases {
        let (definition_ref, review_ref) = case.rule_addresses();
        ensure!(
            [inputs, &implementation.inputs]
                .iter()
                .all(|pins| pins.contains(&definition_ref) && pins.contains(&review_ref)),
            "count rule must be pinned by the implementation and verification"
        );
        let definition = exact(board, &definition_ref)?;
        let review = exact(board, &review_ref)?;
        let approval: Value = serde_json::from_str(&review.payload)?;
        ensure!(
            matches!(
                (definition.kind.as_str(), definition.name.as_str()),
                ("specification", "specification") | ("revision", "revised-work")
            ) && review.kind == "review"
                && review.name == "approved-specification"
                && approval["verdict"] == "approved"
                && review.inputs.contains(&definition_ref),
            "count rule lacks an exact approved definition"
        );
        let payload: Value = serde_json::from_str(&definition.payload)?;
        ensure!(
            rules(&payload[RULES])?.contains(&case.rule.id),
            "count rule absent from approved definition"
        );
    }
    Ok((implementation.id, cases))
}

pub(super) fn check_delivery(
    board: &Board,
    inputs: &[Input],
    kind: &str,
    output: &str,
    result: &Value,
) -> Result<()> {
    if let Some(value) = result.get(RULES) {
        ensure!(
            matches!(
                (kind, output),
                ("specification", "specification") | ("revision", "revised-work")
            ),
            "count rules belong only to a definition"
        );
        rules(value)?;
    }
    if let Some(value) = result.get(CASES) {
        ensure!(
            (kind, output) == ("verification", "verification-result"),
            "count cases belong only to a passing verification"
        );
        validated(board, inputs, result, value)?;
    }
    Ok(())
}
