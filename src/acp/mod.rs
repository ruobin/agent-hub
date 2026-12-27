//! Antigravity, through `agy acp`, which speaks the Agent Client Protocol. See `docs/antigravity.md`.

mod connection;
mod history;
pub mod protocol;
mod session;

pub use history::{find_prompt, session, sessions};
pub use session::spawn;

use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct AcpConfig {
    pub program: String,
    /// Settings and history for read-only threads, where the user's own "allow" rules must not count.
    pub read_only_dir: PathBuf,
    /// How long the agent may take to stop a turn before we stop the agent.
    pub stop_timeout: Duration,
}
