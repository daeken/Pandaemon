//! Private, newline-delimited JSON over the supervised child's stdio.
//! Control requests never cross the human CLI boundary.
use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;

// Versioned operator operation in the existing Agent envelope; older
// supervisors can forward it without a change to the transport protocol.
pub const PROJECT_CREATE_OP: &str = "project-create-v1";
pub const BOARD_CHAT_OP: &str = "board-chat-v1";

#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    Probe,
    Admit,
    Drain,
    Show,
    Board,
    Add {
        parent: i64,
        title: String,
        actor: String,
        column: String,
    },
    Update {
        id: i64,
        expected_revision: i64,
        title: Option<String>,
        pause: Option<String>,
        column: Option<String>,
        actor: String,
    },
    History {
        id: i64,
    },
    Ask {
        id: i64,
        message: String,
    },
    Bootstrap,
    Agent(serde_json::Value),
    ReleaseResult {
        card: i64,
        deployment: String,
        evidence: serde_json::Value,
    },
    Edit {
        expected_revision: i64,
        title: String,
        paused: bool,
        actor: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Reply {
    Health {
        sha256: String,
        generation: u64,
        tick: u64,
        protocol: u32,
    },
    Ok,
    Card(serde_json::Value),
    Error(String),
}
