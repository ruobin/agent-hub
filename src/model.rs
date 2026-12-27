//! What the daemon stores and what clients see.

use serde::{Deserialize, Serialize};

/// An enum stored in SQLite and sent to clients under the same names.
macro_rules! text_enum {
    ($(#[$doc:meta])* $name:ident { $($(#[$note:meta])* $variant:ident = $text:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name { $($(#[$note])* #[serde(rename = $text)] $variant),+ }

        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }
        }

        impl rusqlite::ToSql for $name {
            fn to_sql(&self, a: rusqlite::types::Assign) -> rusqlite::Result<()> {
                self.as_str().to_sql(a)
            }
        }

        impl rusqlite::types::FromSql for $name {
            fn column_result(v: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
                match v.as_str()? {
                    $($text => Ok(Self::$variant),)+
                    other => Err(rusqlite::types::FromSqlError::Other(
                        format!("unknown {}: {other}", stringify!($name)).into(),
                    )),
                }
            }
        }
    };
}

text_enum!(
    /// What an agent may do without asking.
    Access { ReadOnly = "read_only", Workspace = "workspace", Full = "full" }
);
text_enum!(
    /// Who runs a thread's agent.
    #[derive(Default)]
    Provider { #[default] Codex = "codex", Claude = "claude", Antigravity = "antigravity" }
);
text_enum!(TurnStatus {
    Queued = "queued",
    Starting = "starting",
    Running = "running",
    Completed = "completed",
    Failed = "failed",
    Interrupted = "interrupted",
    NeedsReview = "needs_review",
});
text_enum!(ItemKind {
    Message = "message",
    /// What the user added while the turn ran. In progress until the agent has taken it up, and interrupted
    /// if it did not. If a turn has the same ID, it became that one.
    Prompt = "prompt",
    Reasoning = "reasoning",
    Command = "command",
    FileChange = "file_change",
    /// One of the provider's own subagents. Those that we start are threads.
    Agent = "agent",
    Other = "other",
});
text_enum!(ItemStatus {
    InProgress = "in_progress",
    Completed = "completed",
    Failed = "failed",
    Declined = "declined",
    Interrupted = "interrupted",
});
text_enum!(ApprovalStatus { Open = "open", Answered = "answered", Expired = "expired" });
text_enum!(Decision {
    Accept = "accept",
    AcceptForSession = "accept_for_session",
    Decline = "decline",
});

impl TurnStatus {
    pub fn is_over(self) -> bool {
        !matches!(self, Self::Queued | Self::Starting | Self::Running)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Thread {
    pub id: String,
    #[serde(default)]
    pub provider: Provider,
    pub cwd: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub access: Access,
    /// The provider's own ID, once it has one.
    pub native_id: Option<String>,
    /// Set if we made a worktree for this thread. `cwd` is then inside it.
    #[serde(default)]
    pub worktree: Option<Worktree>,
    /// Its agent may give work to other agents.
    #[serde(default)]
    pub delegate: bool,
    /// The turn that delegated this thread's work, if one did.
    #[serde(default)]
    pub parent_turn: Option<String>,
    /// Set if this began as a copy of another thread's conversation.
    #[serde(default)]
    pub forked_from: Option<Origin>,
    /// Without one, the first line of the first prompt serves.
    #[serde(default)]
    pub title: Option<String>,
}

/// The thread that another one was copied from, as it was then.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    pub thread_id: String,
    /// The provider's ID of the conversation to copy.
    pub native_id: String,
    pub cwd: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Worktree {
    /// The `.git` folder it belongs to.
    pub repo: String,
    pub path: String,
    pub branch: String,
}

/// One prompt and what came of it. The ID also identifies the prompt to the agent.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Turn {
    pub id: String,
    pub thread_id: String,
    pub prompt: String,
    pub status: TurnStatus,
    pub native_id: Option<String>,
    pub error: Option<String>,
    /// Both in seconds since 1970. The end is when we learned of it.
    pub created_at: i64,
    pub ended_at: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    pub turn_id: String,
    pub native_id: String,
    pub kind: ItemKind,
    pub status: ItemStatus,
    /// The command, the changed paths, or a tool's name.
    pub title: String,
    pub text: String,
    pub exit_code: Option<i64>,
    /// File under `output/` holding a command's output.
    pub output_file: Option<String>,
    /// The native ID of the subagent that did this, if it was not the agent itself.
    #[serde(default)]
    pub parent: Option<String>,
    /// Known only for what we saw happen.
    #[serde(default)]
    pub started_at: Option<i64>,
    #[serde(default)]
    pub ended_at: Option<i64>,
}

text_enum!(NodeKind {
    Thread = "thread",
    /// A prompt that made its thread start agents. Only there if more than one did.
    Turn = "turn",
    /// One of the provider's own subagents.
    Agent = "agent",
});

text_enum!(NodeStatus {
    /// Without a prompt yet, or with its prompt waiting.
    Waiting = "waiting",
    Working = "working",
    NeedsYou = "needs_you",
    /// The provider does not tell how it went on.
    Started = "started",
    Done = "done",
    Failed = "failed",
    Stopped = "stopped",
    /// We cannot tell what happened.
    Unclear = "unclear",
});

/// Which agent started which: a tree, each node after its parent.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Graph {
    pub nodes: Vec<Node>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    /// Of the thread, turn or item.
    pub id: String,
    pub parent: Option<String>,
    pub kind: NodeKind,
    /// The thread that it is, or is part of.
    pub thread: String,
    pub provider: Provider,
    pub title: String,
    pub status: NodeStatus,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Approval {
    pub id: String,
    pub turn_id: String,
    pub kind: ItemKind,
    pub detail: String,
    pub reason: Option<String>,
    pub status: ApprovalStatus,
    pub decision: Option<Decision>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Turn {
        turn: Turn,
    },
    Item {
        item: Item,
    },
    Text {
        item_id: String,
        text: String,
    },
    Output {
        item_id: String,
        text: String,
    },
    Approval {
        approval: Approval,
    },
    /// The thread's agent gave work to another. From then on, whoever watches also gets the new
    /// thread's approvals, and hears when its turns end.
    Delegated {
        thread: Thread,
        task: String,
    },
    /// Something in the list of threads changed. Only `hub.watch` sends these.
    Thread {
        summary: ThreadSummary,
    },
    /// The client fell behind and must watch again.
    Lagged,
}

/// An event with its place in the daemon's order. `seq` restarts with the daemon.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Envelope {
    pub seq: u64,
    pub thread_id: String,
    pub event: Event,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub seq: u64,
    pub thread: Thread,
    pub turns: Vec<Turn>,
    pub items: Vec<Item>,
    pub approvals: Vec<Approval>,
    /// Threads this one delegated to that are still at work, and their open approvals.
    pub delegated: Vec<(Thread, Vec<Approval>)>,
    /// There are older turns, which `thread.history` returns.
    pub more: bool,
}

/// Some of a thread's turns, oldest first, with their items.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Page {
    pub turns: Vec<Turn>,
    pub items: Vec<Item>,
    /// There are turns older than these.
    pub more: bool,
}

/// The end of what a command printed. It includes every `Output` event up to `seq`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OutputEnd {
    pub seq: u64,
    pub text: String,
    /// Nothing before `text` was left out.
    pub whole: bool,
}

/// All threads that are not archived. Later changes have a higher `seq`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HubSnapshot {
    pub seq: u64,
    pub threads: Vec<ThreadSummary>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ThreadSummary {
    pub thread: Thread,
    pub title: String,
    /// Of the turn at work, or else of the latest. None if there are no turns yet.
    pub status: Option<TurnStatus>,
    pub error: Option<String>,
    /// Those that wait for an answer.
    pub approvals: Vec<Approval>,
    pub archived: bool,
    pub created_at: i64,
    /// When its latest turn was sent, or ended.
    pub updated_at: i64,
    /// The thread that delegated this one.
    pub parent: Option<String>,
    #[serde(default)]
    pub subagents: Subagents,
}

/// The provider's own subagents, in all of a thread's turns. Threads it delegated to are not among them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subagents {
    pub total: u32,
    /// Only Claude tells when one ends. Those of the others never count as working.
    pub working: u32,
}

/// How much of an agent's plan is used.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub provider: Provider,
    pub plan: Option<String>,
    /// The main ones first, and of those the shortest. None for an account without limits.
    pub limits: Vec<Limit>,
    /// 0 if that never worked.
    pub checked_at: i64,
    /// Why the last look failed. The limits are then older.
    pub error: Option<String>,
}

/// A model that a provider offers to this account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    /// What a thread's `model` takes.
    pub id: String,
    pub name: String,
    /// What it is good for, if the provider says.
    pub about: Option<String>,
    /// What a thread's `effort` takes with it, from low to high.
    pub efforts: Vec<String>,
    /// The provider keeps it apart from its current ones.
    pub older: bool,
    /// Another name for the same model, such as the full one of an alias.
    pub same_as: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Limit {
    /// It counts for the provider's own models in general, not only for some.
    pub main: bool,
    /// The models it counts for, if the provider says.
    pub name: Option<String>,
    /// How long it takes until it starts again: 300 for five hours, 10080 for a week.
    pub minutes: i64,
    /// In percent.
    pub used: f64,
    pub resets_at: Option<i64>,
}

/// A conversation that a provider keeps, whoever started it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Session {
    /// The provider's own ID.
    pub id: String,
    pub title: String,
    pub cwd: String,
    /// Seconds since 1970. 0 if the provider does not say.
    pub updated_at: i64,
    /// Started by a program, not by a person. Only Claude tells.
    pub scripted: bool,
    /// The thread that has it, if it is one of ours or was imported.
    pub thread: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionQuery {
    pub provider: Provider,
    /// Only those made for this folder, or one inside it. Antigravity needs one, and leaves out those inside.
    pub folder: Option<String>,
    /// Only those with this in their title or folder.
    pub text: Option<String>,
    #[serde(default)]
    pub scripted: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Sessions {
    /// The latest first.
    pub sessions: Vec<Session>,
    /// How many more there are.
    pub more: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Import {
    pub provider: Provider,
    pub session: String,
    /// The folder of the session. Only Antigravity needs it.
    pub cwd: String,
    /// For the turns that follow, unless there is a thread already.
    pub access: Access,
    /// For the turns that follow. Without one the provider decides, and Codex keeps to the session's own.
    #[serde(default)]
    pub model: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Imported {
    pub thread: Thread,
    /// How many turns were not there before.
    pub turns: usize,
}

const MAX_TITLE: usize = 120;

/// The first line that says something.
pub fn title(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    line.chars().take(MAX_TITLE).collect()
}

/// Seconds since 1970, from a time in UTC such as "2026-12-27T06:41:15.304Z".
pub fn seconds(time: &str) -> Option<i64> {
    let (date, clock) = time.strip_suffix('Z').or(time.strip_suffix("+00:00"))?.split_once('T')?;
    let mut date = date.splitn(3, '-').map(|n| n.parse::<i64>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    let mut clock = clock.split('.').next()?.splitn(3, ':').map(|n| n.parse::<i64>().ok());
    let (hour, minute, second) = (clock.next()??, clock.next()??, clock.next()??);
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Years that begin in March have their leap day at the end.
    let (y, m) = if month > 2 { (year, month - 3) } else { (year - 1, month + 9) };
    let days = y * 365 + y / 4 - y / 100 + y / 400 + (m * 153 + 2) / 5 + day - 1 - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}

/// Seconds since 1970.
pub fn now() -> i64 {
    std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs() as i64)
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_times() {
        assert_eq!(seconds("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(seconds("2024-02-29T12:00:00.5Z"), Some(1_709_208_000));
        assert_eq!(seconds("2026-12-27T06:41:15.304Z"), Some(1_798_353_675));
        assert_eq!(seconds("yesterday"), None);
        assert_eq!(seconds("2026-13-01T00:00:00Z"), None);
    }
}
