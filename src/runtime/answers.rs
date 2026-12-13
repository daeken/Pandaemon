//! Local closed-card answers. Only published work products are evidence;
//! transcripts, attempt context, provider configuration, and worktrees are not.
use super::case_evidence;
use anyhow::{Result, ensure};
use panda_board::{Board, Column, Input, Product};
use serde_json::{Value, json};

const MAX_TRACE_BYTES: usize = 240_000;
const MAX_PATHS: usize = 6;

fn address(p: &Product) -> Input {
    Input {
        product_id: p.id,
        revision: p.revision,
    }
}

fn exact(board: &Board, input: &Input) -> Result<Product> {
    let p = board.get_product(input.product_id)?;
    ensure!(
        address(&p) == *input,
        "recorded input revision does not match its product"
    );
    Ok(p)
}

fn citation(p: &Product) -> Value {
    json!({
        "card_id": p.card_id, "product_id": p.id, "revision": p.revision,
        "name": p.name, "kind": p.kind, "inputs": p.inputs,
        "result": serde_json::from_str::<Value>(&p.payload).unwrap_or(Value::Null),
    })
}

fn add_path(trace: &mut Value, key: &str, path: Value) -> Result<()> {
    let paths = trace[key].as_array_mut().unwrap();
    if paths.len() < MAX_PATHS {
        paths.push(path);
        if serde_json::to_vec(trace)?.len() <= MAX_TRACE_BYTES {
            return Ok(());
        }
        trace[key].as_array_mut().unwrap().pop();
    }
    trace["truncated"] = json!(true);
    Ok(())
}

fn summary(citation: &Value) -> String {
    let Some(text) = citation["result"]["summary"].as_str() else {
        return "No published summary.".into();
    };
    let mut chars = text.chars();
    let mut excerpt: String = chars.by_ref().take(1000).collect();
    if chars.next().is_some() {
        excerpt.push('…');
    }
    excerpt
}

fn source(citation: &Value) -> String {
    format!(
        "card #{}, product {} rev {}",
        citation["card_id"], citation["product_id"], citation["revision"]
    )
}

pub(super) fn full_commit(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|s| matches!(s.len(), 40 | 64) && s.bytes().all(|c| c.is_ascii_hexdigit()))
}

pub fn explain(board: &Board, id: i64) -> Result<Value> {
    let card = board.get_card(id)?;
    let limitation = "This answer uses recorded evidence, not a replay of the board. It cannot establish why a particular descendant counted unless that case is documented in the cited evidence.";
    let pending =
        |missing: &str| json!({"status":"pending", "answer":format!("{missing} {limitation}")});
    if card.column != Column::Done {
        return Ok(pending("No closed implementation to cite yet."));
    }
    let owned = board.products(id)?;
    let mut delivered = owned
        .iter()
        .filter(|p| p.kind == "implementation" && p.name == "implementation");
    let Some(implementation) = delivered.next() else {
        return Ok(pending(
            "No published implementation was found on this card.",
        ));
    };
    if delivered.next().is_some() {
        return Ok(pending(
            "Multiple implementation products were found; no single closed revision can be identified.",
        ));
    }
    let mut trace = json!({"version":1, "implementation":citation(implementation), "reviewed_definitions":[], "verifications":[], "truncated":false});
    if serde_json::to_vec(&trace)?.len() > MAX_TRACE_BYTES {
        return Ok(pending(
            "The published implementation exceeds the answer size limit; inspect the source card's history.",
        ));
    }

    // Prove that the implementation consumed both the definition and its approval,
    // and that the approval reviewed that very revision, not a sibling or successor.
    let inputs = implementation
        .inputs
        .iter()
        .map(|i| exact(board, i))
        .collect::<Result<Vec<_>>>()?;
    for review in inputs
        .iter()
        .filter(|p| p.kind == "review" && p.name == "approved-specification")
    {
        let review_cite = citation(review);
        if review_cite["result"]["verdict"] != "approved" {
            continue;
        }
        for spec in inputs.iter().filter(|p| {
            matches!(
                (p.kind.as_str(), p.name.as_str()),
                ("specification", "specification") | ("revision", "revised-work")
            ) && review.inputs.contains(&address(p))
        }) {
            add_path(
                &mut trace,
                "reviewed_definitions",
                json!({"definition":citation(spec), "review":review_cite}),
            )?;
        }
    }

    // The check needs a named integration input that consumed this implementation
    // and the exact commit that input published. Merely sharing a commit, feature,
    // or transitive dependency is not enough.
    let mut historic = Vec::new();
    for link in board.consumers(&address(implementation), false)? {
        let integration = exact(board, &link)?;
        if integration.kind != "integration" || integration.name != "integrated-revision" {
            continue;
        }
        let integrated = citation(&integration);
        let Some(commit) = full_commit(&integrated["result"]["commit"]) else {
            continue;
        };
        for link in board.consumers(&address(&integration), false)? {
            let verification = exact(board, &link)?;
            if verification.kind != "verification" {
                continue;
            }
            let mut checked = citation(&verification);
            let result = &checked["result"];
            if result["commit"] != commit
                || !matches!(
                    (verification.name.as_str(), result["verdict"].as_str()),
                    ("verification-result", Some("passed"))
                        | ("failed-verification", Some("failed"))
                )
            {
                continue;
            }
            let cases = result.get(case_evidence::CASES).and_then(|cases| {
                let (subject, cases) =
                    case_evidence::validated(board, &verification.inputs, result, cases).ok()?;
                (subject == implementation.id).then_some(cases)
            });
            // Do not pass through the reserved field as arbitrary JSON. Only
            // validated cases with retained citations may appear in the trace.
            checked["result"]
                .as_object_mut()
                .unwrap()
                .remove(case_evidence::CASES);
            let index = trace["verifications"].as_array().unwrap().len();
            add_path(
                &mut trace,
                "verifications",
                json!({"integration":integrated,"verification":checked}),
            )?;
            if let Some(cases) = cases
                && index < trace["verifications"].as_array().unwrap().len()
            {
                historic.push((index, cases));
            }
        }
    }

    // Keep existing citation paths ahead of optional case detail in the budget.
    let mut case_prose = std::collections::HashMap::new();
    for (index, cases) in historic {
        let mut all_rules_cited = true;
        for case in &cases {
            let (definition, review) = case.rule_addresses();
            all_rules_cited &= trace["reviewed_definitions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|path| {
                    path["definition"]["product_id"] == definition.product_id
                        && path["definition"]["revision"] == definition.revision
                        && path["review"]["product_id"] == review.product_id
                        && path["review"]["revision"] == review.revision
                });
        }
        if !all_rules_cited {
            continue;
        }
        let key = "historical_count_evidence";
        trace["verifications"][index][key] = json!({
            "version": 1, "provenance": "verifier_attested", "cases": cases,
        });
        if serde_json::to_vec(&trace)?.len() <= MAX_TRACE_BYTES {
            case_prose.insert(
                index,
                cases
                    .iter()
                    .map(case_evidence::Case::explanation)
                    .collect::<Vec<_>>(),
            );
        } else {
            trace["verifications"][index]
                .as_object_mut()
                .unwrap()
                .remove(key);
            trace["truncated"] = json!(true);
        }
    }

    let implementation = &trace["implementation"];
    let mut sections = vec![];
    let definitions = trace["reviewed_definitions"].as_array().unwrap();
    for path in definitions {
        let definition = &path["definition"];
        sections.push(format!(
            "Reviewed definition ({}; approved by {}):\n{}",
            source(definition),
            source(&path["review"]),
            summary(definition)
        ));
    }
    if definitions.is_empty() {
        sections.push("No exact reviewed definition is available in this answer.".into());
    }
    sections.push(format!(
        "Published implementation ({}):\n{}",
        source(implementation),
        summary(implementation)
    ));
    let checks = trace["verifications"].as_array().unwrap();
    for (index, path) in checks.iter().enumerate() {
        let check = &path["verification"];
        sections.push(format!(
            "Verification {} on integrated commit {} ({}; integration {}):\n{}",
            check["result"]["verdict"].as_str().unwrap(),
            check["result"]["commit"].as_str().unwrap(),
            source(check),
            source(&path["integration"]),
            summary(check)
        ));
        if let Some(prose) = case_prose.get(&index) {
            sections.extend(prose.iter().cloned());
        }
    }
    if checks.is_empty() {
        sections.push("No exact downstream verification is available in this answer.".into());
    }
    if trace["truncated"] == true {
        sections.push("Some citation paths were omitted to fit the answer limit.".into());
    }
    sections.push(limitation.into());
    Ok(json!({"status":"evidence", "answer":sections.join("\n\n"), "trace":trace}))
}
