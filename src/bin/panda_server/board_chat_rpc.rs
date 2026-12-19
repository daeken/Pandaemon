use panda_board::{
    Board,
    board_chat::{ChatError, Proposal},
};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum ChatRequest {
    Read {
        #[serde(rename = "op")]
        _op: String,
        scope: i64,
    },
    Append {
        #[serde(rename = "op")]
        _op: String,
        scope: i64,
        version: i64,
        user: String,
        assistant: String,
        #[serde(deserialize_with = "required_nullable_proposal")]
        proposal: Option<Proposal>,
    },
    Confirm {
        #[serde(rename = "op")]
        _op: String,
        scope: i64,
        version: i64,
        actor: String,
    },
}

// Using deserialize_with makes the field required even though null is valid.
fn required_nullable_proposal<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Proposal>, D::Error> {
    Option::deserialize(deserializer)
}

fn error(code: &str, message: &str) -> Value {
    json!({"ok": false, "error": {"code": code, "message": message}})
}

/// Called only after the top-level Agent dispatch matches the exact v1 op.
/// A rejected operator request is never forwarded to the runtime agent path.
pub(super) fn run(board: &mut Board, admitted: bool, payload: Value) -> Value {
    if payload.get("session").is_some() || !admitted {
        return error(
            "forbidden",
            "board chat requires an admitted operator request without a session",
        );
    }
    let result = match serde_json::from_value(payload) {
        Ok(ChatRequest::Read { scope, .. }) => board.read_board_chat(scope),
        Ok(ChatRequest::Append {
            scope,
            version,
            user,
            assistant,
            proposal,
            ..
        }) => board.append_board_chat(scope, version, &user, &assistant, proposal.as_ref()),
        Ok(ChatRequest::Confirm {
            scope,
            version,
            actor,
            ..
        }) => board.confirm_board_chat(scope, version, &actor),
        Err(_) => return error("invalid_input", "invalid board chat action or fields"),
    };
    match result {
        Ok(snapshot) => json!(snapshot),
        Err(cause) => match cause.downcast_ref::<ChatError>() {
            Some(chat_error) => error(chat_error.code(), &chat_error.to_string()),
            None => error("internal_error", "board chat storage error"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use panda_board::{Attribution, board_chat::*};
    use pandaemon::protocol::{BOARD_CHAT_OP, Reply};

    #[test]
    fn strict_operator_shapes_and_direct_snapshot() -> anyhow::Result<()> {
        let mut board = Board::open(":memory:")?;
        let read = json!({"op":BOARD_CHAT_OP,"action":"read","scope":0});
        assert_eq!(
            run(&mut board, false, read.clone())["error"]["code"],
            "forbidden"
        );
        for session in [Value::Null, json!("worker-session")] {
            let mut with_session = read.clone();
            with_session["session"] = session;
            assert_eq!(
                run(&mut board, true, with_session)["error"]["code"],
                "forbidden"
            );
        }
        assert_eq!(
            run(&mut board, true, read.clone()),
            json!({
                "scope":0, "version":0, "messages":[], "proposal":null, "created_id":null,
            })
        );
        let mut append = json!({"op":BOARD_CHAT_OP,"action":"append","scope":0,"version":0,"user":"Ask","assistant":"Answer"});
        for malformed in [
            json!({"op":BOARD_CHAT_OP,"action":"read","scope":"0"}),
            json!({"op":BOARD_CHAT_OP,"action":"other","scope":0}),
            json!({"op":BOARD_CHAT_OP,"action":"read","scope":0,"actor":"Other"}),
            append.clone(),
        ] {
            assert_eq!(
                run(&mut board, true, malformed)["error"]["code"],
                "invalid_input"
            );
        }
        append["proposal"] = json!({"kind":"project","title":"Stored","description":"","acceptance_checks":[],"parent":1});
        assert_eq!(
            run(&mut board, true, append.clone())["error"]["code"],
            "invalid_input"
        );
        append["proposal"].as_object_mut().unwrap().remove("parent");
        assert_eq!(run(&mut board, true, append.clone())["version"], 1);
        let mut confirm = json!({"op":BOARD_CHAT_OP,"action":"confirm","scope":0,"version":1,"actor":"Reviewer","title":"Override"});
        assert_eq!(
            run(&mut board, true, confirm.clone())["error"]["code"],
            "invalid_input"
        );
        assert!(board.cards()?.is_empty());
        confirm.as_object_mut().unwrap().remove("title");
        let response = run(&mut board, true, confirm.clone());
        assert_eq!(response["version"], 2);
        assert_eq!(response["proposal"], Value::Null);
        assert_eq!(
            board
                .get_card(response["created_id"].as_i64().unwrap())?
                .title,
            "Stored"
        );
        assert_eq!(
            run(&mut board, true, confirm)["error"]["code"],
            "stale_version"
        );
        assert_eq!(run(&mut board, true, read), response);
        append["version"] = json!(2);
        append["proposal"] = Value::Null;
        let next = run(&mut board, true, append);
        assert_eq!(next["version"], 3);
        assert_eq!(next["created_id"], Value::Null);
        Ok(())
    }

    #[test]
    fn worst_case_valid_history_fits_server_reply() -> anyhow::Result<()> {
        let mut board = Board::open(":memory:")?;
        let scope = board
            .create_project("Root", &Attribution::new("Reviewer"))?
            .id;
        let draft = Proposal {
            kind: ProposalKind::Idea,
            title: "\\".repeat(MAX_TITLE_BYTES),
            description: "\\".repeat(MAX_DESCRIPTION_BYTES),
            acceptance_checks: vec!["\\".repeat(MAX_CHECK_BYTES); MAX_CHECKS],
        };
        let message = "\\".repeat(MAX_MESSAGE_BYTES);
        for version in 0..HISTORY_TURNS {
            board.append_board_chat(scope, version, &message, &message, Some(&draft))?;
        }
        let result = run(
            &mut board,
            true,
            json!({"op":BOARD_CHAT_OP,"action":"read","scope":scope}),
        );
        assert_eq!(
            result["messages"].as_array().unwrap().len(),
            HISTORY_TURNS as usize * 2
        );
        assert!(serde_json::to_vec(&Reply::Card(result))?.len() <= super::super::MAX_REPLY_BYTES);
        Ok(())
    }
}
