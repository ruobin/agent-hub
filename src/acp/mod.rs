//! Antigravity, through `agy acp`, which speaks the Agent Client Protocol. See `docs/antigravity.md`.

mod connection;
mod history;
pub mod protocol;
mod session;

pub use history::{find_prompt, session, sessions};
pub use session::spawn;

use crate::model::Usage;
use anyhow::{Context, Result, anyhow};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;

#[derive(Clone, Debug)]
pub struct AcpConfig {
    pub program: String,
    /// Settings and history for read-only threads, where the user's own "allow" rules must not count.
    pub read_only_dir: PathBuf,
    /// How long the agent may take to stop a turn before we stop the agent.
    pub stop_timeout: Duration,
}

pub async fn usage(config: &AcpConfig, dir: &Path) -> Result<Usage> {
    let mut command = Command::new(&config.program);
    // Otherwise it may start a server that stays.
    command.args(["--no-server", "usage", "--json"]).current_dir(dir);
    let out = command.stdin(std::process::Stdio::null()).kill_on_drop(true).output();
    let out = out.await.with_context(|| format!("cannot start {}", config.program))?;
    let said = String::from_utf8_lossy(&out.stdout);
    crate::usage::antigravity(&said).map_err(|e| {
        let why = String::from_utf8_lossy(&out.stderr);
        // Its own words are better than ours.
        why.lines().rev().find(|l| !l.trim().is_empty()).map_or(e, |l| anyhow!("{}", l.trim()))
    })
}
