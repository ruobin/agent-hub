//! The daemon's state: the store and one actor per thread in use.

use crate::acp::AcpConfig;
use crate::actor::{self, Reply, Request};
use crate::agent::Choice;
use crate::claude::ClaudeConfig;
use crate::codex::SessionConfig;
use crate::model::*;
use crate::output::{self, Outputs};
use crate::process::crash_point;
use crate::providers::Providers;
use crate::store::{self, Store};
use crate::worktree;
use anyhow::{Context, Result, anyhow, bail};
use std::collections::HashMap;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

/// How much of a thread goes out at once.
pub const PAGE_TURNS: usize = 20;
pub const PAGE_BYTES: usize = 4 * 1024 * 1024;
const MAX_OUTPUT: u64 = 1024 * 1024;
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(15);

pub struct Config {
    pub home: PathBuf,
    /// How long an agent stays open with nothing to do.
    pub idle: Duration,
    pub codex: SessionConfig,
    pub claude: ClaudeConfig,
    pub antigravity: AcpConfig,
    /// This program, which agents that may delegate run as their MCP server.
    pub program: PathBuf,
    /// How many delegated threads may work at once.
    pub max_delegated: u32,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let user_home = || std::env::home_dir().context("no home folder");
        let home = match std::env::var_os("AGENT_HUB_HOME") {
            Some(dir) => PathBuf::from(dir),
            None => user_home()?.join(".agent-hub"),
        };
        let idle = match std::env::var("AGENT_HUB_IDLE_SECONDS") {
            Ok(s) => s.parse().context("AGENT_HUB_IDLE_SECONDS must be a whole number")?,
            Err(_) => 300,
        };
        let max_delegated = match std::env::var("AGENT_HUB_MAX_DELEGATED") {
            Ok(s) => s.parse().context("AGENT_HUB_MAX_DELEGATED must be a whole number")?,
            Err(_) => 4,
        };
        let antigravity = AcpConfig {
            program: std::env::var("AGENT_HUB_ANTIGRAVITY").unwrap_or_else(|_| "agy".into()),
            read_only_dir: home.join("antigravity"),
            stop_timeout: Duration::from_secs(10),
        };
        Ok(Self {
            home,
            antigravity,
            program: std::env::current_exe()?,
            max_delegated,
            idle: Duration::from_secs(idle),
            codex: SessionConfig {
                program: std::env::var("AGENT_HUB_CODEX").unwrap_or_else(|_| "codex".into()),
                env: Vec::new(),
                stop_timeout: Duration::from_secs(10),
            },
            claude: ClaudeConfig {
                program: std::env::var("AGENT_HUB_CLAUDE").unwrap_or_else(|_| "claude".into()),
                config_dir: match std::env::var_os("CLAUDE_CONFIG_DIR") {
                    Some(dir) => PathBuf::from(dir),
                    None => user_home()?.join(".claude"),
                },
                stop_timeout: Duration::from_secs(10),
            },
        })
    }

    pub fn worktree_dir(&self) -> PathBuf {
        self.home.join("worktrees")
    }

    pub fn output_dir(&self) -> PathBuf {
        self.home.join("output")
    }
}

/// The IDs and the first prompt of a copied thread.
#[derive(serde::Deserialize)]
pub struct Fork {
    pub id: String,
    pub turn_id: String,
    pub prompt: String,
    /// In a new worktree, not in the same folder.
    pub worktree: bool,
}

const KEEP_MODELS: Duration = Duration::from_secs(1800);
const MODELS_TIMEOUT: Duration = Duration::from_secs(25);

/// What each provider said last, and when.
type Models = [tokio::sync::Mutex<Option<(Vec<ModelInfo>, Instant)>>; 3];

pub struct Hub {
    pub store: Store,
    pub(crate) config: Arc<Config>,
    /// Held while a delegated task starts.
    pub(crate) delegating: tokio::sync::Mutex<()>,
    /// Held while a session is imported.
    pub(crate) importing: tokio::sync::Mutex<()>,
    /// Held while a thread is copied.
    forking: tokio::sync::Mutex<()>,
    pub(crate) usage: crate::usage::Cache,
    models: Models,
    pub(crate) providers: Arc<Providers>,
    outputs: Outputs,
    actors: Mutex<HashMap<String, mpsc::Sender<Request>>>,
    /// A client asked the daemon to end.
    ending: tokio::sync::Notify,
    /// Held for as long as the daemon runs, so a second one cannot start.
    _lock: std::fs::File,
}

fn private_dir(path: &Path) -> Result<()> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

impl Hub {
    pub async fn open(mut config: Config) -> Result<Arc<Self>> {
        private_dir(&config.home).with_context(|| format!("cannot use {}", config.home.display()))?;
        // Git reports real paths.
        config.home = config.home.canonicalize()?;
        config.antigravity.read_only_dir = config.home.join("antigravity");
        private_dir(&config.antigravity.read_only_dir)?;
        private_dir(&config.worktree_dir())?;
        private_dir(&config.output_dir())?;
        let lock = std::fs::File::create(config.home.join("lock"))?;
        // A process being started holds a copy of the lock for a moment, so give it time to let go.
        let mut tries = 20;
        while lock.try_lock().is_err() {
            tries -= 1;
            if tries == 0 {
                bail!("another agent-hub daemon is already using {}", config.home.display());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let store = Store::open(&config.home.join("hub.sqlite"))?;
        let providers = Providers::new(&config, store.clone()).await?;
        let hub = Arc::new(Self {
            store,
            config: Arc::new(config),
            delegating: Default::default(),
            importing: Default::default(),
            forking: Default::default(),
            usage: Default::default(),
            models: Default::default(),
            providers,
            outputs: Default::default(),
            actors: Mutex::default(),
            ending: Default::default(),
            _lock: lock,
        });
        hub.warn_about_lost_worktrees().await?;
        // Actors settle what an earlier run left open, and send prompts that never went out.
        for id in hub.store.read(|db, _| store::threads_with_open_turns(db)).await? {
            hub.actor(&id).await?;
        }
        Ok(hub)
    }

    async fn actor(&self, thread_id: &str) -> Result<mpsc::Sender<Request>> {
        let running = |actors: &HashMap<String, mpsc::Sender<Request>>| {
            actors.get(thread_id).filter(|a| !a.is_closed()).cloned()
        };
        if let Some(actor) = running(&self.actors.lock().unwrap()) {
            return Ok(actor);
        }
        let id = thread_id.to_owned();
        let thread = self.store.read(move |db, _| store::thread(db, &id)).await?;
        let thread = thread.ok_or_else(|| anyhow!("no thread {thread_id}"))?;
        let mut actors = self.actors.lock().unwrap();
        // Another request may have started it meanwhile.
        if let Some(actor) = running(&actors) {
            return Ok(actor);
        }
        let (tx, rx) = mpsc::channel(64);
        let (store, config, outputs) = (self.store.clone(), self.config.clone(), self.outputs.clone());
        tokio::spawn(actor::run(store, config, self.providers.clone(), outputs, thread, rx));
        actors.insert(thread_id.to_owned(), tx.clone());
        Ok(tx)
    }

    pub(crate) async fn ask<T>(
        &self,
        thread_id: &str,
        request: impl FnOnce(Reply<T>) -> Request,
    ) -> Result<T> {
        let (tx, rx) = oneshot::channel();
        let stopped = || anyhow!("the thread stopped; see the daemon's log");
        self.actor(thread_id).await?.send(request(tx)).await.map_err(|_| stopped())?;
        rx.await.map_err(|_| stopped())?
    }

    /// A crash between making a worktree and saving its thread leaves one that nobody uses.
    async fn warn_about_lost_worktrees(&self) -> Result<()> {
        let worktrees = self.store.read(|db, _| store::worktrees(db)).await?;
        for dir in std::fs::read_dir(self.config.worktree_dir())? {
            let dir = dir?.path();
            if !worktrees.iter().any(|w| Path::new(&w.path).starts_with(&dir)) {
                tracing::warn!("no thread uses {}; remove it with `git worktree remove`", dir.display());
            }
        }
        Ok(())
    }

    /// Creates a thread in a new worktree of the repository around its folder.
    pub async fn new_thread_in_worktree(
        self: &Arc<Self>,
        mut thread: Thread,
        branch: Option<String>,
    ) -> Result<Thread> {
        // A client that leaves must not interrupt this halfway.
        let hub = self.clone();
        tokio::spawn(async move {
            let short = thread.id.get(..8).context("the thread's ID is too short")?;
            let parent = hub.config.worktree_dir().join(short);
            let branch = branch.unwrap_or_else(|| format!("hub/{short}"));
            let cwd = Path::new(&thread.cwd).canonicalize().context("cannot find the folder")?;
            let (made, cwd) = worktree::add(&cwd, &parent, &branch).await?;
            crash_point("worktree made");
            (thread.worktree, thread.cwd) = (Some(made.clone()), cwd);
            let saved = hub.new_thread(thread).await;
            if saved.is_err() {
                // Nothing has used it yet. Its branch stays, as always.
                worktree::remove(&made, false).await?;
            }
            saved
        })
        .await?
    }

    /// Copies a thread's conversation as it is now, also while its agent works, and gives the copy a prompt.
    /// Asking again with the same IDs changes nothing.
    pub async fn fork(self: &Arc<Self>, from: String, new: Fork) -> Result<Thread> {
        if new.prompt.trim().is_empty() {
            bail!("the prompt is empty");
        }
        let _one_at_a_time = self.forking.lock().await;
        let (id, source) = (new.id.clone(), from.clone());
        let read = self.store.read(move |db, _| {
            Ok((store::thread(db, &id)?, store::thread(db, &source)?, store::has_history(db, &source)?))
        });
        let (old, source, has_history) = read.await?;
        let thread = match old {
            Some(old) if old.forked_from.as_ref().is_some_and(|o| o.thread_id == from) => old,
            Some(_) => bail!("thread {} already exists", new.id),
            None => {
                let source = source.with_context(|| format!("no thread {from}"))?;
                let native_id = source.native_id.filter(|_| has_history);
                let native_id =
                    native_id.context("the agent has not begun yet, so there is nothing to copy")?;
                let thread = Thread {
                    id: new.id,
                    forked_from: Some(Origin { thread_id: from, native_id, cwd: source.cwd.clone() }),
                    native_id: None,
                    worktree: None,
                    parent_turn: None,
                    title: None,
                    ..source
                };
                if new.worktree {
                    self.new_thread_in_worktree(thread, None).await?
                } else {
                    self.new_thread(thread).await?
                }
            }
        };
        self.send(&thread.id, new.turn_id, new.prompt, false).await?;
        Ok(thread)
    }

    /// Deletes the folder of a thread's worktree, unless that would lose something. Keeps the branch.
    pub async fn remove_worktree(&self, thread_id: &str, ignored: bool) -> Result<Worktree> {
        self.ask(thread_id, |reply| Request::RemoveWorktree { ignored, reply }).await
    }

    pub async fn new_thread(&self, thread: Thread) -> Result<Thread> {
        let cwd = Path::new(&thread.cwd);
        if !cwd.is_absolute() || !cwd.is_dir() {
            bail!("{} is not an existing folder with a full path", thread.cwd);
        }
        self.store
            .write(move |tx| {
                tx.add_thread(&thread)?;
                Ok(thread)
            })
            .await
    }

    pub async fn send(&self, thread_id: &str, turn_id: String, prompt: String, now: bool) -> Result<Turn> {
        if prompt.trim().is_empty() {
            bail!("the prompt is empty");
        }
        self.ask(thread_id, |reply| Request::Send { turn_id, prompt, now, reply }).await
    }

    /// Sets the model and effort of a thread, also while its agent works. They count from the next prompt on.
    pub async fn choose_model(&self, thread_id: &str, choice: Choice) -> Result<Thread> {
        let clean = |v: Option<String>| v.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
        let choice = Choice { model: clean(choice.model), effort: clean(choice.effort) };
        self.ask(thread_id, |reply| Request::Choose { choice, reply }).await
    }

    /// The models that a provider offers. Asking it takes some seconds, so an answer serves for a while.
    pub async fn models(&self, provider: Provider) -> Result<Vec<ModelInfo>> {
        let mut known = self.models[provider as usize].lock().await;
        if let Some((all, at)) = &*known
            && at.elapsed() < KEEP_MODELS
        {
            return Ok(all.clone());
        }
        let found = tokio::time::timeout(MODELS_TIMEOUT, self.providers.models(provider)).await;
        let all = found.map_err(|_| anyhow!("no answer within {} seconds", MODELS_TIMEOUT.as_secs()))??;
        *known = Some((all.clone(), Instant::now()));
        Ok(all)
    }

    /// Stops the thread, and then everything it delegated.
    pub async fn stop(&self, thread_id: &str) -> Result<()> {
        self.stop_one(thread_id).await?;
        self.stop_children(thread_id).await
    }

    pub(crate) async fn stop_one(&self, thread_id: &str) -> Result<()> {
        self.ask(thread_id, |reply| Request::Stop { reply }).await
    }

    pub async fn answer(&self, approval_id: String, decision: Decision) -> Result<()> {
        let id = approval_id.clone();
        let found = self.store.read(move |db, _| store::approval(db, &id)).await?;
        let (_, thread_id) = found.ok_or_else(|| anyhow!("no approval {approval_id}"))?;
        self.ask(&thread_id, |reply| Request::Answer { approval_id, decision, reply }).await
    }

    pub async fn snapshot(&self, thread_id: String) -> Result<Snapshot> {
        self.store.read(move |db, seq| store::snapshot(db, seq, &thread_id, PAGE_TURNS, PAGE_BYTES)).await
    }

    /// Turns older than `before`.
    pub async fn history(&self, thread_id: String, before: String) -> Result<Page> {
        self.store.read(move |db, _| store::page(db, &thread_id, Some(&before), PAGE_TURNS, PAGE_BYTES)).await
    }

    pub async fn archive(&self, thread_id: String, archived: bool) -> Result<()> {
        self.store.write(move |tx| tx.archive(&thread_id, archived)).await
    }

    /// The end of what a command printed so far.
    pub async fn output(&self, item_id: String, bytes: u64) -> Result<OutputEnd> {
        let (outputs, dir, max) = (self.outputs.clone(), self.config.output_dir(), bytes.min(MAX_OUTPUT));
        self.store
            .read(move |db, seq| {
                let end = match store::item_file(db, &item_id)? {
                    Some(name) => match outputs.lock().unwrap().get_mut(&item_id) {
                        Some(file) => file.end(max)?,
                        // The item is saved just before the first of its output.
                        None => match output::end_of(&dir.join(name), max) {
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (vec![], true),
                            end => end?,
                        },
                    },
                    None => (vec![], true),
                };
                let (text, whole) = output::text(end);
                Ok(OutputEnd { seq, text, whole })
            })
            .await
    }

    /// Asks the daemon to end, as Ctrl-C does. For one that no terminal shows.
    pub fn ask_to_end(&self) {
        self.ending.notify_one();
    }

    pub async fn asked_to_end(&self) {
        self.ending.notified().await;
    }

    /// Ends every agent, marking turns in progress as interrupted.
    pub async fn shutdown(&self) {
        let actors: Vec<_> = self.actors.lock().unwrap().drain().map(|(_, a)| a).collect();
        let mut waiting = Vec::new();
        for actor in actors {
            let (done, wait) = oneshot::channel();
            if actor.send(Request::Shutdown { done }).await.is_ok() {
                waiting.push(wait);
            }
        }
        let all = async {
            for wait in waiting {
                let _ = wait.await;
            }
            self.providers.closed().await;
        };
        if tokio::time::timeout(SHUTDOWN_TIMEOUT, all).await.is_err() {
            tracing::warn!("some agents did not stop in time");
        }
    }
}
