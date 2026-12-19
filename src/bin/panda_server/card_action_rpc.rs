use panda_board::{Board, card_action::Rejection};
use serde_json::{Value, json};

fn error(code: &str, message: &str) -> Value {
    json!({"ok": false, "error": {"code": code, "message": message}})
}

/// Called only after the Agent envelope matches the exact operation identifier.
pub(super) fn run(board: &mut Board, admitted: bool, payload: Value, now: i64) -> Value {
    if !admitted || payload.get("session").is_some() {
        return error(
            "forbidden",
            "card actions require an admitted operator request without a session",
        );
    }
    let Ok(request) = serde_json::from_value(payload) else {
        return error("invalid_input", "invalid card action or fields");
    };
    match board.card_action(request, now) {
        Ok(snapshot) => json!(snapshot),
        Err(cause) => match cause.downcast_ref::<Rejection>() {
            Some(Rejection(code, message)) => error(code, message),
            None => error("internal_error", "card action storage error"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{Reply, Request, Server};
    use panda_board::{Attribution, Column, card_action::OP};

    #[test]
    fn agent_dispatch_rejects_worker_envelopes_and_unapproved_fields() -> anyhow::Result<()> {
        let mut board = Board::open(":memory:")?;
        let actor = Attribution::new("Reviewer");
        board.create_project("Development", &actor)?;
        let root = board.create_paused_project("Notes", &actor)?;
        let card = board.create_card(root.id, "Read this", Column::Ideas, &actor)?;
        let (scheduler, _receives) = std::sync::mpsc::channel();
        let mut server = Server {
            board,
            generation: 1,
            digest: "synthetic".into(),
            admitted: false,
            rehearse: false,
            rehearsed: false,
            tick: 0,
            scheduler,
        };
        let send = |server: &mut Server, value| match server.handle(Request::Agent(value)) {
            Ok(Reply::Card(value)) => value,
            other => panic!("expected card-action reply: {other:?}"),
        };
        let read = json!({"op":OP,"action":"read","id":card.id});
        assert_eq!(
            send(&mut server, read.clone())["error"]["code"],
            "forbidden"
        );
        server.admitted = true;
        server.rehearse = true;
        assert_eq!(
            send(&mut server, read.clone())["error"]["code"],
            "forbidden"
        );
        server.rehearse = false;
        for session in [Value::Null, json!("worker-session")] {
            let mut payload = read.clone();
            payload["session"] = session;
            assert_eq!(send(&mut server, payload)["error"]["code"], "forbidden");
        }
        let mut begin = json!({"op":OP,"action":"begin","id":card.id,"revision":card.revision,"actor":"Reviewer"});
        assert_eq!(
            send(&mut server, begin.clone())["error"]["code"],
            "invalid_input"
        );
        begin["allow_paused"] = json!(false);
        assert_eq!(send(&mut server, begin.clone())["error"]["code"], "paused");
        begin["allow_paused"] = json!(true);
        begin["resume_project"] = json!(true);
        assert_eq!(
            send(&mut server, begin.clone())["error"]["code"],
            "invalid_input"
        );
        let unchanged = send(&mut server, read);
        assert_eq!(unchanged["card"]["revision"], card.revision);
        assert_eq!(unchanged["attempt"], Value::Null);
        assert!(unchanged.get("ok").is_none());
        begin.as_object_mut().unwrap().remove("resume_project");
        let started = send(&mut server, begin);
        assert_eq!(started["attempt"]["status"], "running");
        assert_eq!(server.board.get_card(root.id)?, root);
        Ok(())
    }
}
