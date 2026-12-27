//! What the core and a provider's adapter say to each other.

use crate::model::{Decision, ItemKind, ItemStatus, TurnStatus};
use tokio::sync::mpsc;

#[derive(Debug)]
pub enum AgentCommand {
    StartTurn {
        message_id: String,
        text: String,
    },
    /// End the turn and stop its commands. Answered with `TurnEnded` or `Exited`.
    Interrupt,
    Answer {
        key: String,
        decision: Decision,
    },
    Shutdown,
}

#[derive(Debug)]
pub enum AgentEvent {
    ThreadReady {
        native_id: String,
    },
    TurnStarted {
        native_id: String,
    },
    ItemStarted(AgentItem),
    TextDelta {
        native_id: String,
        text: String,
    },
    CommandOutput {
        native_id: String,
        text: String,
    },
    ItemCompleted(AgentItem),
    ApprovalRequested {
        key: String,
        kind: ItemKind,
        detail: String,
        reason: Option<String>,
    },
    /// The agent no longer waits for this answer.
    ApprovalClosed {
        key: String,
    },
    TurnEnded {
        status: TurnStatus,
        error: Option<String>,
    },
    /// Always the last event. `error` is empty after a requested shutdown.
    Exited {
        error: Option<String>,
        /// Whether everything the agent had started is certainly gone.
        gone: bool,
    },
}

#[derive(Clone, Debug)]
pub struct AgentItem {
    pub native_id: String,
    pub kind: ItemKind,
    pub status: ItemStatus,
    pub title: String,
    /// All of it. `None` only while it is still arriving as deltas.
    pub text: Option<String>,
    pub exit_code: Option<i64>,
    /// A command's full output, for agents that do not stream it.
    pub output: Option<String>,
}

/// What an agent's saved history says about a prompt.
#[derive(Debug)]
pub enum Found {
    Turn {
        status: TurnStatus,
        error: Option<String>,
        items: Vec<AgentItem>,
    },
    /// The agent knows the thread but not the prompt.
    NoPrompt,
    NoThread,
}

pub struct AgentHandle {
    pub commands: mpsc::Sender<AgentCommand>,
    pub events: mpsc::Receiver<AgentEvent>,
}
