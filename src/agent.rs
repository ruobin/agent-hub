//! What the core and a provider's adapter say to each other.

use crate::model::{Decision, ItemKind, ItemStatus, Thread, TurnStatus};
use tokio::sync::mpsc;

/// The model and effort that a thread is set to. `None` is the agent's own default.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Choice {
    pub model: Option<String>,
    pub effort: Option<String>,
}

impl Choice {
    pub fn of(thread: &Thread) -> Self {
        Self { model: thread.model.clone(), effort: thread.effort.clone() }
    }
}

#[derive(Debug)]
pub enum AgentCommand {
    StartTurn {
        message_id: String,
        text: String,
        /// They can differ from those the agent works with so far.
        choice: Choice,
    },
    /// Bring this into the turn that runs. There is at most one at a time until `Joined` or the end of the turn.
    Add {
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
    /// The agent has taken up what was added.
    Joined {
        message_id: String,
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
    /// What was added and has not joined by now was not taken up in this turn.
    TurnEnded {
        status: TurnStatus,
        error: Option<String>,
        /// What was added, if the agent goes on with that by itself, as a turn of its own.
        next: Option<String>,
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
    /// The native ID of the subagent that did this, if it was not the agent itself.
    pub parent: Option<String>,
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

/// A turn of a session that somebody else ran.
#[derive(Debug)]
pub struct PastTurn {
    pub native_id: String,
    pub prompt: String,
    pub created_at: i64,
    pub ended_at: i64,
    pub status: TurnStatus,
    pub error: Option<String>,
    pub items: Vec<AgentItem>,
}

#[derive(Debug)]
pub struct PastSession {
    /// Where to continue it.
    pub cwd: String,
    pub title: Option<String>,
    pub turns: Vec<PastTurn>,
}

pub struct AgentHandle {
    pub commands: mpsc::Sender<AgentCommand>,
    pub events: mpsc::Receiver<AgentEvent>,
}
