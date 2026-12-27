//! Antigravity, through `agy acp`, which speaks the Agent Client Protocol. See `docs/antigravity.md`.

mod connection;
mod history;
pub mod protocol;
mod session;

pub use history::{find_prompt, session, sessions};
pub use session::spawn;

use crate::model::{ModelInfo, Usage};
use anyhow::{Context, Result, bail};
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
    crate::usage::antigravity(&ask(config, dir, &["usage", "--json"]).await?)
}

pub async fn models(config: &AcpConfig, dir: &Path) -> Result<Vec<ModelInfo>> {
    let all = protocol::models(&ask(config, dir, &["models"]).await?);
    if all.is_empty() {
        bail!("Antigravity sent no list of models");
    }
    Ok(all)
}

/// Runs `agy` for one answer.
async fn ask(config: &AcpConfig, dir: &Path, what: &[&str]) -> Result<String> {
    let mut command = Command::new(&config.program);
    // Otherwise it may start a server that stays.
    command.arg("--no-server").args(what).current_dir(dir);
    let out = command.stdin(std::process::Stdio::null()).kill_on_drop(true).output();
    let out = out.await.with_context(|| format!("cannot start {}", config.program))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let why = String::from_utf8_lossy(&out.stderr);
    bail!("{}", why.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("agy failed").trim())
}
