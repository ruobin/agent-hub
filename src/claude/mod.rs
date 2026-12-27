//! Claude, through the `claude` program. See `docs/claude.md`.

mod history;
pub mod protocol;
mod session;

pub use history::{find_prompt, session, sessions};
pub use session::spawn;

use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct ClaudeConfig {
    pub program: String,
    /// Where Claude keeps its settings and transcripts.
    pub config_dir: PathBuf,
    /// How long Claude may take to stop a turn before we stop Claude.
    pub stop_timeout: Duration,
}
