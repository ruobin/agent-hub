//! Sends each thread to the agent it was created for.

use crate::acp::{self, AcpConfig};
use crate::agent::{AgentHandle, Found, PastSession};
use crate::child::Leftovers;
use crate::claude::{self, ClaudeConfig};
use crate::codex::{self, Codex};
use crate::delegation;
use crate::hub::Config;
use crate::model::{ModelInfo, Provider, Session, Thread, Usage};
use crate::store::Store;
use anyhow::{Context, Result};
use std::path::PathBuf;
use std::sync::Arc;

pub struct Providers {
    codex: Arc<Codex>,
    claude: ClaudeConfig,
    antigravity: AcpConfig,
    program: PathBuf,
    home: PathBuf,
    store: Store,
    leftovers: Leftovers,
}

impl Providers {
    /// Also starts stopping whatever an earlier daemon's agents left running.
    pub async fn new(config: &Config, store: Store) -> Result<Arc<Self>> {
        let leftovers = Leftovers::stop(&store).await?;
        let codex = Codex::new(config.codex.clone(), store.clone(), config.home.clone());
        let antigravity = config.antigravity.clone();
        let (claude, program, home) = (config.claude.clone(), config.program.clone(), config.home.clone());
        Ok(Arc::new(Self { codex, claude, antigravity, program, home, store, leftovers }))
    }

    /// Waits for that. Returns whether nothing is certainly left.
    pub async fn leftovers_gone(&self) -> bool {
        self.leftovers.gone().await
    }

    /// `has_history` says whether the agent has confirmed a prompt in this thread before.
    pub fn spawn(&self, thread: Thread, has_history: bool) -> AgentHandle {
        let mcp = delegation::server(&thread, &self.program, &self.home);
        match thread.provider {
            Provider::Codex => codex::spawn(self.codex.clone(), thread, mcp),
            Provider::Claude => {
                claude::spawn(self.claude.clone(), self.store.clone(), thread, has_history, mcp)
            }
            Provider::Antigravity => {
                acp::spawn(self.antigravity.clone(), self.store.clone(), thread, has_history, mcp)
            }
        }
    }

    /// Finds out what became of a prompt, without starting or changing anything.
    pub async fn find_prompt(&self, thread: &Thread, message_id: &str) -> Result<Found> {
        match thread.provider {
            Provider::Codex => codex::find_prompt(&self.codex, thread, message_id).await,
            Provider::Claude => claude::find_prompt(&self.claude, thread, message_id).await,
            Provider::Antigravity => {
                acp::find_prompt(&self.antigravity, &self.store, thread, message_id).await
            }
        }
    }

    /// What the provider keeps, whoever started it.
    pub async fn sessions(&self, provider: Provider, folder: Option<&str>) -> Result<Vec<Session>> {
        match provider {
            Provider::Codex => codex::sessions(&self.codex).await,
            Provider::Claude => claude::sessions(&self.claude).await,
            Provider::Antigravity => {
                let folder =
                    folder.context("choose a folder: Antigravity cannot list all its sessions quickly")?;
                acp::sessions(&self.antigravity, &self.store, folder).await
            }
        }
    }

    pub async fn session(&self, provider: Provider, id: &str, cwd: &str) -> Result<PastSession> {
        match provider {
            Provider::Codex => codex::session(&self.codex, id).await,
            Provider::Claude => claude::session(&self.claude, id).await,
            Provider::Antigravity => acp::session(&self.antigravity, &self.store, id, cwd).await,
        }
    }

    /// How much of the plan is used. Sends no prompt.
    pub async fn usage(&self, provider: Provider) -> Result<Usage> {
        match provider {
            Provider::Codex => codex::usage(&self.codex).await,
            Provider::Claude => claude::usage(&self.claude, &self.store, &self.home).await,
            Provider::Antigravity => acp::usage(&self.antigravity, &self.home).await,
        }
    }

    /// The models it offers. Sends no prompt.
    pub async fn models(&self, provider: Provider) -> Result<Vec<ModelInfo>> {
        match provider {
            Provider::Codex => codex::models(&self.codex).await,
            Provider::Claude => claude::models(&self.claude, &self.store, &self.home).await,
            Provider::Antigravity => acp::models(&self.antigravity, &self.home).await,
        }
    }

    /// Waits for a shared process that is closing, if there is one.
    pub async fn closed(&self) {
        self.codex.closed().await;
    }
}
