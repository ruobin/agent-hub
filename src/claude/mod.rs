//! Claude, through the `claude` program. See `docs/claude.md`.

mod history;
pub mod protocol;
mod session;

pub use history::{find_prompt, session, sessions};
pub use session::spawn;

use crate::child::AgentProcess;
use crate::model::{ModelInfo, Usage, new_id};
use crate::process;
use crate::store::Store;
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;

const USAGE_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Debug)]
pub struct ClaudeConfig {
    pub program: String,
    /// Where Claude keeps its settings and transcripts.
    pub config_dir: PathBuf,
    /// How long Claude may take to stop a turn before we stop Claude.
    pub stop_timeout: Duration,
}

pub async fn usage(config: &ClaudeConfig, store: &Store, dir: &Path) -> Result<Usage> {
    crate::usage::claude(&ask(config, store, dir, "get_usage").await?)
}

pub async fn models(config: &ClaudeConfig, store: &Store, dir: &Path) -> Result<Vec<ModelInfo>> {
    protocol::models(&ask(config, store, dir, "initialize").await?)
}

/// Asks a Claude of its own, which gets no prompt and leaves no session.
async fn ask(config: &ClaudeConfig, store: &Store, dir: &Path, what: &'static str) -> Result<Value> {
    let mut command = Command::new(&config.program);
    command.args(["-p", "--input-format=stream-json", "--output-format=stream-json", "--verbose"]);
    // Without the user's hooks and MCP servers, which would only cost time.
    command.args(["--no-session-persistence", "--strict-mcp-config", "--setting-sources="]);
    command.args(["--session-id", &new_id()]).current_dir(dir);
    session::leave_out(&mut command);
    let mut process = AgentProcess::start("Claude", command, store, std::future::pending()).await?;
    // Also ends it if nobody waits any more.
    let (done_tx, done) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let answer = tokio::time::timeout(USAGE_TIMEOUT, answer_to(&mut process, what)).await;
        let answer = answer.unwrap_or_else(|_| Err(anyhow!("Claude did not answer")));
        let AgentProcess { mut child, mut lines, tracked, last_words, .. } = process;
        tokio::spawn(async move { while lines.recv().await.is_some() {} });
        process::terminate(&mut child).await;
        tracked.stop_rest().await;
        let answer = match answer {
            Ok(answer) => Ok(answer),
            Err(e) => Err(anyhow!(last_words.add_to(format!("{e:#}")).await)),
        };
        let _ = done_tx.send(answer);
    });
    done.await?
}

async fn answer_to(process: &mut AgentProcess, what: &str) -> Result<Value> {
    // Everything else has to wait for the first.
    let first = "initialize";
    for kind in std::iter::once(first).chain((what != first).then_some(what)) {
        let line = protocol::control(kind, json!({ "subtype": kind }));
        process.out.send(format!("{line}\n")).await.map_err(|_| anyhow!("Claude stopped reading"))?;
    }
    while let Some(line) = process.lines.recv().await {
        let mut line = line?;
        let answer = &mut line["response"];
        if answer["request_id"] == what {
            if answer["subtype"] != "success" {
                bail!("Claude did not tell: {}", answer["error"].as_str().unwrap_or("no reason given"));
            }
            return Ok(answer["response"].take());
        }
    }
    bail!("Claude exited")
}
