use panda_board::spec_cards::SpecReview;
use serde_json::Value;

pub const PREPARE: &str = "spec-operation-prepare-v1";
pub const READ: &str = "spec-operation-read-v1";
pub const APPROVE: &str = "spec-operation-approve-v1";
pub const MAX_INPUT_BYTES: usize = 128_000;
pub const MAX_TOKEN_BYTES: usize = 8_000;
pub const SUPPLIED: &str = "supplied_unverified";

// Check the shape as well as the typed values. Serde's default tolerance for
// unknown nested fields must not make a different token equivalent at the wire.
pub fn exact_token(value: &Value) -> Option<SpecReview> {
    if serde_json::to_vec(value).ok()?.len() > MAX_TOKEN_BYTES {
        return None;
    }
    let token: SpecReview = serde_json::from_value(value.clone()).ok()?;
    if serde_json::to_value(&token).ok()?.eq(value) {
        Some(token)
    } else {
        None
    }
}
