//! One `agy acp` process, and requests to it that are answered one at a time.

use super::{AcpConfig, protocol};
use crate::child::AgentProcess;
use crate::model::Thread;
use crate::process;
use crate::store::Store;
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::future::pending;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::{Instant, timeout_at};

const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);
const SIGNED_OUT: i64 = -32000;

pub struct Connection {
    pub process: AgentProcess,
    last_id: u64,
}

impl Connection {
    pub async fn open(config: &AcpConfig, store: &Store, thread: &Thread) -> Result<Self> {
        let mut command = Command::new(&config.program);
        command.args(protocol::args(thread, &config.read_only_dir)).current_dir(&thread.cwd);
        let process = AgentProcess::start("Antigravity", command, store, pending()).await?;
        Ok(Self { process, last_id: 0 })
    }

    pub async fn write(&self, mut msg: Value) -> Result<()> {
        msg["jsonrpc"] = json!("2.0");
        self.process.out.send(format!("{msg}\n")).await.map_err(|_| anyhow!("Antigravity stopped reading"))
    }

    pub async fn send(&mut self, method: &str, params: Value) -> Result<u64> {
        self.last_id += 1;
        self.write(json!({ "id": self.last_id, "method": method, "params": params })).await?;
        Ok(self.last_id)
    }

    /// Sends a request and waits for its answer. What the agent says meanwhile goes to `note`.
    /// The inner error is the agent's own.
    pub async fn ask(
        &mut self,
        method: &str,
        params: Value,
        mut note: impl FnMut(&Value),
    ) -> Result<Result<Value, Value>> {
        let id = self.send(method, params).await?;
        let end = Instant::now() + ANSWER_TIMEOUT;
        loop {
            let line = timeout_at(end, self.process.lines.recv()).await;
            let line = line.map_err(|_| anyhow!("Antigravity did not answer {method} in 60 seconds"))?;
            let mut msg = line.ok_or_else(|| anyhow!("Antigravity exited unexpectedly"))??;
            if msg["method"].is_string() {
                match msg.get("id") {
                    Some(id) => self.write(protocol::unsupported(id)).await?,
                    None => note(&msg["params"]["update"]),
                }
            } else if msg["id"] == id {
                return Ok(match msg.get("error") {
                    Some(e) => Err(e.clone()),
                    None => Ok(msg["result"].take()),
                });
            }
        }
    }

    /// For requests that have no reason to fail.
    pub async fn must(&mut self, method: &str, params: Value) -> Result<Value> {
        match self.ask(method, params, |_| {}).await? {
            Ok(result) => Ok(result),
            Err(e) if e["code"] == SIGNED_OUT => bail!("sign in to Antigravity first: run agy"),
            Err(e) => bail!("Antigravity refused {method}: {}", protocol::why(&e)),
        }
    }

    pub async fn initialize(&mut self) -> Result<()> {
        let r = self.must("initialize", protocol::initialize()).await?;
        if r["protocolVersion"] != protocol::VERSION {
            bail!("this Antigravity speaks version {} of its protocol, not 1", r["protocolVersion"]);
        }
        Ok(())
    }

    /// Returns what the agent said last, and whether everything it had started is certainly gone.
    pub async fn close(self, error: Option<String>) -> (Option<String>, bool) {
        let AgentProcess { mut child, mut lines, tracked, last_words, .. } = self.process;
        // Keep reading, or it could block on a full pipe and never exit.
        tokio::spawn(async move { while lines.recv().await.is_some() {} });
        // On SIGTERM it stops its commands and exits.
        process::terminate(&mut child).await;
        let gone = tracked.stop_rest().await;
        match error {
            Some(e) => (Some(last_words.add_to(e).await), gone),
            None => (None, gone),
        }
    }
}
