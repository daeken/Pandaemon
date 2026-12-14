use crate::{agent, spec_wire::*};
use anyhow::{Context, Result, bail, ensure};
use clap::Subcommand;
use panda_board::{
    spec_cards::SpecOperationKind,
    spec_proposal::{Observations, SpecSnapshot},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

#[derive(Subcommand)]
pub(super) enum SpecAction {
    /// Store a review without applying it. Repository observations remain unverified by the server.
    Prepare {
        /// Typed proposal JSON file, or `-` for stdin (max 128,000 bytes).
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        actor: String,
    },
    /// Read the durable proposal, its exact review token, and any approval receipt.
    Read { operation_id: i64 },
    /// Apply the exact reviewed proposal; never refresh or infer its token.
    Approve {
        operation_id: i64,
        /// Literal JSON object from the displayed review, not a filename.
        #[arg(long)]
        review_token: String,
        #[arg(long)]
        actor: String,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProposalInput {
    project_id: i64,
    kind: SpecOperationKind,
    spec: SpecSnapshot,
    observations: Observations,
}

fn prepare_payload(input: impl Read, actor: String) -> Result<Value> {
    let mut bytes = Vec::new();
    input
        .take((MAX_INPUT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .context("read proposal JSON")?;
    ensure!(
        bytes.len() <= MAX_INPUT_BYTES,
        "proposal input exceeds the size limit"
    );
    let input: ProposalInput =
        serde_json::from_slice(&bytes).context("invalid typed proposal JSON")?;
    let mut value = serde_json::to_value(input)?;
    value["op"] = json!(PREPARE);
    value["actor"] = actor.into();
    ensure!(
        serde_json::to_vec(&value)?.len() <= MAX_INPUT_BYTES,
        "proposal Agent request exceeds the size limit"
    );
    Ok(value)
}

pub(super) fn run(home: &Path, action: SpecAction) -> Result<()> {
    let request = match action {
        SpecAction::Prepare { input, actor } if input == Path::new("-") => {
            prepare_payload(io::stdin().lock(), actor)?
        }
        SpecAction::Prepare { input, actor } => {
            prepare_payload(File::open(&input).context("open proposal JSON")?, actor)?
        }
        SpecAction::Read { operation_id } => json!({"op": READ, "operation_id": operation_id}),
        SpecAction::Approve {
            operation_id,
            review_token,
            actor,
        } => {
            ensure!(
                review_token.len() <= MAX_TOKEN_BYTES,
                "review token exceeds the size limit"
            );
            let value: Value = serde_json::from_str(&review_token)
                .context("--review-token must be the literal review token JSON object")?;
            let token = exact_token(&value).context("invalid exact review token")?;
            ensure!(
                token.operation_id == operation_id,
                "review token belongs to a different operation ID"
            );
            json!({"op": APPROVE, "operation_id": operation_id, "review_token": token, "actor": actor})
        }
    };
    let reply = agent(home, request).context(
        "spec operation needs an updated server (no fallback). After an ambiguous write, inspect Board or read the operation before retrying",
    )?;
    match reply["ok"].as_bool() {
        Some(true) if reply["repository_evidence"] == SUPPLIED => (),
        Some(false)
            if reply["error"]["code"].is_string() && reply["error"]["message"].is_string() =>
        {
            println!("{}", serde_json::to_string_pretty(&reply)?);
            bail!(
                "spec operation rejected ({})",
                reply["error"]["code"].as_str().unwrap()
            );
        }
        _ => bail!("invalid spec operation reply; inspect the board before retrying a write"),
    }
    println!("{}", serde_json::to_string_pretty(&reply)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_is_typed_bounded_and_contains_no_path_or_trust_override() {
        let input = json!({"project_id": 1, "kind": "InitialBoard", "spec": {
            "reference":{"source":"SPEC.md", "digest":"fake"}, "requirements": []
        }, "observations": {"spec":{"source":"SPEC.md", "digest":"fake"},
            "repo":{"repository":"local", "commit":"fake"}, "requirements": {}}});
        let payload = prepare_payload(
            serde_json::to_vec(&input).unwrap().as_slice(),
            "human".into(),
        )
        .unwrap();
        assert_eq!(payload["op"], PREPARE);
        assert_eq!(payload["actor"], "human");
        assert!(payload.get("input").is_none());
        let mut invalid = input;
        invalid["verified"] = json!(true);
        assert!(
            prepare_payload(
                serde_json::to_vec(&invalid).unwrap().as_slice(),
                "human".into()
            )
            .is_err()
        );
        assert!(prepare_payload(io::repeat(b'x'), "human".into()).is_err());
    }
}
