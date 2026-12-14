use super::spec_wire::*;
use panda_board::{
    Attribution, Board,
    spec_cards::{SpecOperationCard, SpecOperationError},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{self, BufRead};

const MAX_FRAME_BYTES: usize = 1_048_576;
const MAX_DETAIL_BYTES: usize = 800_000;

// Do not buffer an arbitrarily large frame, and resynchronize at its newline.
// Like the previous lines() transport, an EOF-terminated final frame is valid.
pub(super) fn request_frame(
    input: &mut impl BufRead,
    frame: &mut Vec<u8>,
) -> io::Result<Option<bool>> {
    frame.clear();
    let mut oversized = false;
    loop {
        let next = input.fill_buf()?;
        if next.is_empty() {
            return Ok((oversized || !frame.is_empty()).then_some(oversized));
        }
        let end = next.iter().position(|&byte| byte == b'\n');
        let bytes = end.unwrap_or(next.len());
        if !oversized {
            oversized = frame.len() + bytes > MAX_FRAME_BYTES;
            if !oversized {
                frame.extend_from_slice(&next[..bytes]);
            }
        }
        input.consume(bytes + usize::from(end.is_some()));
        if end.is_some() {
            return Ok(Some(oversized));
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", deny_unknown_fields)]
enum SpecRequest {
    #[serde(rename = "spec-operation-prepare-v1")]
    Prepare {
        actor: String,
        project_id: i64,
        kind: panda_board::spec_cards::SpecOperationKind,
        spec: panda_board::spec_proposal::SpecSnapshot,
        observations: panda_board::spec_proposal::Observations,
    },
    #[serde(rename = "spec-operation-read-v1")]
    Read { operation_id: i64 },
    #[serde(rename = "spec-operation-approve-v1")]
    Approve {
        operation_id: i64,
        review_token: Value,
        actor: String,
    },
}

fn error(code: &str, message: &str) -> Value {
    json!({"ok": false, "error": {"code": code, "message": message}})
}

fn board_error(code: &str, cause: anyhow::Error) -> Value {
    let code = match cause.downcast_ref::<SpecOperationError>() {
        Some(SpecOperationError::NotFound) => "not_found",
        Some(SpecOperationError::Stale) => "stale_review",
        Some(SpecOperationError::Conflict) => code,
        Some(SpecOperationError::TooLarge) => "response_too_large",
        None if cause.downcast_ref::<rusqlite::Error>().is_some() => {
            return error("internal_error", "spec operation storage error");
        }
        None => code,
    };
    let detail = cause.to_string();
    error(code, &detail[..detail.floor_char_boundary(512)])
}

fn detail(operation: SpecOperationCard) -> Value {
    let review = operation.review();
    json!({"ok": true, "operation": operation, "review_token": review, "repository_evidence": SUPPLIED})
}

fn bounded(reply: Value) -> Value {
    if serde_json::to_vec(&reply).is_ok_and(|bytes| bytes.len() <= MAX_DETAIL_BYTES) {
        reply
    } else {
        error(
            "response_too_large",
            "complete spec operation exceeds the response limit",
        )
    }
}

fn valid_actor(actor: &str) -> bool {
    !actor.trim().is_empty() && actor.len() <= 256
}

pub(super) fn dispatch(board: &mut Board, admitted: bool, payload: &Value) -> Option<Value> {
    // Match only the three operator operations. Everything else retains its old
    // dispatch and session rules. The strict envelope rejects even session:null.
    if !matches!(
        payload.get("op").and_then(Value::as_str),
        Some(PREPARE | READ | APPROVE)
    ) {
        return None;
    }
    Some(if !admitted {
        error("not_admitted", "server is not admitting spec operations")
    } else if !serde_json::to_vec(payload).is_ok_and(|bytes| bytes.len() <= MAX_INPUT_BYTES) {
        error(
            "request_too_large",
            "spec operation request exceeds 128,000 JSON bytes",
        )
    } else {
        match serde_json::from_value(payload.clone()) {
            Ok(request) => bounded(run(board, request)),
            Err(_) => error(
                "invalid_request",
                "invalid spec operation fields; use the operator request without a session",
            ),
        }
    })
}

fn run(board: &mut Board, request: SpecRequest) -> Value {
    match request {
        SpecRequest::Prepare {
            actor,
            project_id,
            kind,
            spec,
            observations,
        } => {
            if !valid_actor(&actor) || project_id <= 0 {
                return error(
                    "invalid_request",
                    "positive project ID and nonblank actor (up to 256 bytes) are required",
                );
            }
            // Ensure every issued review token can be replayed through the CLI
            // even when refs contain multibyte characters or JSON escapes.
            let refs = json!({"spec": spec.reference, "repo": observations.repo});
            if serde_json::to_vec(&refs).map_or(true, |bytes| bytes.len() > MAX_TOKEN_BYTES - 128) {
                return error(
                    "invalid_request",
                    "snapshot identifiers exceed the review token size limit",
                );
            }
            match board.prepare_spec_operation(
                project_id,
                kind,
                &spec,
                &observations,
                &Attribution::new(actor),
            ) {
                Ok(operation) => detail(operation),
                Err(e) => board_error("proposal_rejected", e),
            }
        }
        SpecRequest::Read { operation_id } => match read(board, operation_id) {
            Ok(operation) => detail(operation),
            Err(reply) => reply,
        },
        SpecRequest::Approve {
            operation_id,
            review_token,
            actor,
        } => {
            if !valid_actor(&actor) || operation_id <= 0 {
                return error(
                    "invalid_request",
                    "positive operation ID and nonblank actor (up to 256 bytes) are required",
                );
            }
            let Some(review) = exact_token(&review_token) else {
                return error(
                    "invalid_request",
                    "the exact review_token object is required",
                );
            };
            let operation = match read(board, operation_id) {
                Ok(operation) => operation,
                Err(reply) => return reply,
            };
            if review != operation.review() {
                return error(
                    "review_mismatch",
                    "review token does not match the prepared operation",
                );
            }
            match board.approve_spec_operation(operation_id, &review, &Attribution::new(actor)) {
                Ok(approval) => {
                    json!({"ok": true, "approval": approval, "repository_evidence": SUPPLIED})
                }
                Err(e) => board_error("approval_conflict", e),
            }
        }
    }
}

fn read(board: &Board, id: i64) -> Result<SpecOperationCard, Value> {
    if id <= 0 {
        return Err(error(
            "invalid_request",
            "positive operation ID is required",
        ));
    }
    board.spec_operation(id).map_err(|cause| {
        if cause.downcast_ref::<SpecOperationError>() == Some(&SpecOperationError::NotFound) {
            error("not_found", "spec operation not found")
        } else {
            error(
                "internal_error",
                "could not read the durable spec operation",
            )
        }
    })
}

pub(super) fn summary(board: &Board, id: i64) -> anyhow::Result<Option<Value>> {
    Ok(board.spec_operation_summary(id)?.map(|operation| {
        json!({
            "kind": operation.kind, "approved": operation.approved, "repository_evidence": SUPPLIED
        })
    }))
}
