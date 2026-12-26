//! One `codex app-server` process, shared by every thread. It starts when the first thread needs it and
//! closes when the last one lets go.

use super::protocol;
use crate::child::{AgentProcess, LAST_LINES, Schedule, Tracked};
use crate::process;
use crate::store::Store;
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep_until, timeout};

const START_TIMEOUT: Duration = Duration::from_secs(60);
const EXIT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
pub struct SessionConfig {
    pub program: String,
    pub env: Vec<(String, String)>,
    /// How long Codex may take to stop a turn before we stop Codex.
    pub stop_timeout: Duration,
}

pub struct Codex {
    pub config: SessionConfig,
    /// Where the process runs. Each thread names its own folder.
    dir: PathBuf,
    store: Store,
    current: tokio::sync::Mutex<Option<Arc<Connection>>>,
}

impl Codex {
    pub fn new(config: SessionConfig, store: Store, dir: PathBuf) -> Arc<Self> {
        Arc::new(Self { config, dir, store, current: Default::default() })
    }

    /// Joins the running process, or starts one.
    pub(super) async fn connect(&self) -> Result<Link> {
        // Held while starting, so that threads opening together share one process. If the first gives
        // up, dropping its link closes the process and the next one starts afresh.
        let mut current = self.current.lock().await;
        if let Some(link) = current.as_ref().and_then(Link::join) {
            return Ok(link);
        }
        let mut link = self.start().await?;
        let hello = async {
            link.call("initialize", protocol::initialize()).await?;
            link.write(json!({ "method": "initialized" })).await
        };
        match timeout(START_TIMEOUT, hello).await {
            Ok(done) => done?,
            Err(_) => {
                link.conn.kill("Codex took over 60 seconds to start");
                return Err(anyhow!(link.finish().await.0));
            }
        }
        link.conn.started.store(true, Ordering::Relaxed);
        *current = Some(link.conn.clone());
        Ok(link)
    }

    /// Waits for a process that is closing, if there is one.
    pub async fn closed(&self) {
        if let Some(conn) = self.current.lock().await.as_ref() {
            conn.wait_if_closing().await;
        }
    }

    async fn start(&self) -> Result<Link> {
        let mut command = Command::new(&self.config.program);
        command.arg("app-server").envs(self.config.env.iter().cloned()).current_dir(&self.dir);
        let (stop, mut stopping) = watch::channel(Stop::No);
        // Closing stdin tells Codex to save, stop its commands and exit.
        let close = async move {
            stop_asked(&mut stopping).await;
        };
        let process = AgentProcess::start("Codex", command, &self.store, close).await?;
        let AgentProcess { mut child, out, lines, tracked, last_words } = process;
        let conn = Arc::new(Connection {
            tracked,
            out,
            stop,
            next_id: AtomicU64::new(1),
            started: AtomicBool::new(false),
            routes: Mutex::default(),
            exit: OnceLock::new(),
            closed: watch::channel(false).0,
        });
        let link = Link::join(&conn).expect("just started");
        tokio::spawn(async move {
            let result = conn.pump(&mut child, lines).await;
            let clean = result.is_ok();
            let mut error = match result {
                Ok(()) => "Codex was closed".to_owned(),
                Err(e) => format!("{e:#}"),
            };
            conn.end(&mut child, clean).await;
            if !clean {
                error = last_words.add_to(error).await;
            }
            let gone = conn.tracked.clone().stop_rest().await;
            let _ = conn.exit.set((error, gone));
            conn.closed.send_replace(true);
        });
        Ok(link)
    }
}

enum Stop {
    No,
    Close,
    Kill(String),
}

/// Waits until the process should end. Returns why, if something is wrong.
async fn stop_asked(stop: &mut watch::Receiver<Stop>) -> Option<String> {
    match stop.wait_for(|s| !matches!(s, Stop::No)).await.as_deref() {
        Ok(Stop::Kill(why)) => Some(why.clone()),
        _ => None,
    }
}

async fn until_closed(closed: &mut watch::Receiver<bool>) {
    let _ = closed.wait_for(|closed| *closed).await;
}

type Inbox = mpsc::Sender<Value>;

#[derive(Default)]
struct Routes {
    /// Codex's thread IDs, including those of subagents, and who hears about them.
    threads: HashMap<String, Inbox>,
    /// Who waits for which answer.
    requests: HashMap<u64, Inbox>,
    links: usize,
    closing: bool,
}

pub(super) struct Connection {
    tracked: Arc<Tracked>,
    out: mpsc::Sender<String>,
    stop: watch::Sender<Stop>,
    next_id: AtomicU64,
    started: AtomicBool,
    routes: Mutex<Routes>,
    /// Why it ended, and whether all it started is certainly gone.
    exit: OnceLock<(String, bool)>,
    closed: watch::Sender<bool>,
}

impl Connection {
    /// Ends the process for every thread. The first reason counts.
    pub(super) fn kill(&self, why: &str) {
        self.routes.lock().unwrap().closing = true;
        self.stop.send_if_modified(|stop| {
            let first = matches!(stop, Stop::No);
            if first {
                *stop = Stop::Kill(why.to_owned());
            }
            first
        });
    }

    fn close(&self, routes: &mut Routes) {
        routes.closing = true;
        self.stop.send_if_modified(|stop| {
            let first = matches!(stop, Stop::No);
            if first {
                *stop = Stop::Close;
            }
            first
        });
    }

    async fn wait_if_closing(&self) {
        if self.routes.lock().unwrap().closing {
            until_closed(&mut self.closed.subscribe()).await;
        }
    }

    /// Passes messages on until asked to close (`Ok`) or until something breaks (`Err`).
    ///
    /// Watches the process and not only its output, which a surviving command can hold open.
    async fn pump(
        self: &Arc<Self>,
        child: &mut Child,
        mut lines: mpsc::Receiver<Result<Value>>,
    ) -> Result<()> {
        let mut stop = self.stop.subscribe();
        let mut exited: Option<Instant> = None;
        let mut look = Schedule::new();
        // Running commands, and the thread each belongs to.
        let mut commands: HashMap<String, String> = HashMap::new();
        let gone = || match self.started.load(Ordering::Relaxed) {
            true => anyhow!("Codex exited unexpectedly"),
            false => anyhow!("Codex exited while starting"),
        };
        loop {
            tokio::select! {
                biased;
                why = stop_asked(&mut stop) => match why {
                    Some(why) => bail!("{why}"),
                    None => break,
                },
                _ = look.due(!commands.is_empty()) => {
                    tokio::spawn(self.tracked.clone().record());
                }
                // It may have said something just before, so read that first.
                _ = child.wait(), if exited.is_none() => exited = Some(Instant::now() + LAST_LINES),
                _ = sleep_until(exited.unwrap_or_else(Instant::now)), if exited.is_some() => return Err(gone()),
                line = lines.recv() => {
                    let msg = line.ok_or_else(gone)??;
                    let p = &msg["params"];
                    let thread = p["threadId"].as_str().unwrap_or_default();
                    match msg["method"].as_str() {
                        Some(m @ ("item/started" | "item/completed")) if p["item"]["type"] == "commandExecution" => {
                            let id = p["item"]["id"].as_str().unwrap_or_default();
                            if m == "item/started" {
                                commands.insert(id.to_owned(), thread.to_owned());
                                look.expect();
                            } else {
                                commands.remove(id);
                            }
                        }
                        // Codex then runs shells of its own, to learn the user's environment.
                        Some("thread/started" | "turn/started") => look.expect(),
                        Some("turn/completed") => commands.retain(|_, t| t != thread),
                        _ => {}
                    }
                    self.route(msg).await?;
                }
            }
        }
        // Keep reading, or Codex could block on a full pipe and never exit.
        tokio::spawn(async move { while lines.recv().await.is_some() {} });
        Ok(())
    }

    /// A thread that falls behind makes everyone wait, which is what bounds memory.
    async fn route(&self, msg: Value) -> Result<()> {
        let (method, id, p) = (msg["method"].as_str(), msg.get("id"), &msg["params"]);
        let inbox = {
            let mut routes = self.routes.lock().unwrap();
            match method {
                None => id.and_then(Value::as_u64).and_then(|id| routes.requests.remove(&id)),
                Some(method) => {
                    // A subagent's approvals belong to the thread that started it.
                    if method == "thread/started"
                        && let (Some(child), Some(parent)) =
                            (p["thread"]["id"].as_str(), p["thread"]["parentThreadId"].as_str())
                        && let Some(inbox) = routes.threads.get(parent).cloned()
                    {
                        routes.threads.insert(child.to_owned(), inbox);
                    }
                    p["threadId"].as_str().and_then(|t| routes.threads.get(t)).cloned()
                }
            }
        };
        match (inbox, method, id) {
            // It may have just let go, which is fine.
            (Some(inbox), Some(method), Some(id)) => {
                let refusal = protocol::refuse(method, id);
                if inbox.send(msg).await.is_err() { self.write(refusal).await } else { Ok(()) }
            }
            (Some(inbox), ..) => {
                let _ = inbox.send(msg).await;
                Ok(())
            }
            // Codex waits for an answer, so silence would hang the turn.
            (None, Some(method), Some(id)) => self.write(protocol::refuse(method, id)).await,
            (None, ..) => Ok(()),
        }
    }

    /// Lets Codex save its history and stop its commands, or else ends it.
    async fn end(&self, child: &mut Child, clean: bool) {
        self.close(&mut self.routes.lock().unwrap());
        if !clean || timeout(EXIT_TIMEOUT, child.wait()).await.is_err() {
            process::terminate(child).await;
        }
    }

    async fn write(&self, msg: Value) -> Result<()> {
        self.out.send(format!("{msg}\n")).await.map_err(|_| anyhow!("Codex stopped reading"))
    }
}

/// One user of the shared process. Dropping the last one closes it.
pub(super) struct Link {
    pub conn: Arc<Connection>,
    inbox: mpsc::Receiver<Value>,
    address: Inbox,
    closed: watch::Receiver<bool>,
}

impl Link {
    fn join(conn: &Arc<Connection>) -> Option<Self> {
        let mut routes = conn.routes.lock().unwrap();
        if routes.closing {
            return None;
        }
        routes.links += 1;
        let (address, inbox) = mpsc::channel(256);
        Some(Self { conn: conn.clone(), inbox, address, closed: conn.closed.subscribe() })
    }

    /// Asks for everything Codex says about a thread.
    pub fn follow(&self, native_id: &str) {
        self.conn.routes.lock().unwrap().threads.insert(native_id.to_owned(), self.address.clone());
    }

    /// The next message, or why there will be none.
    pub async fn recv(&mut self) -> Result<Value> {
        tokio::select! {
            biased;
            Some(msg) = self.inbox.recv() => Ok(msg),
            _ = until_closed(&mut self.closed) => {
                Err(anyhow!(self.conn.exit.get().map_or("Codex exited", |(why, _)| why.as_str()).to_owned()))
            }
        }
    }

    pub async fn write(&self, msg: Value) -> Result<()> {
        self.conn.write(msg).await
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<u64> {
        let id = self.conn.next_id.fetch_add(1, Ordering::Relaxed);
        self.conn.routes.lock().unwrap().requests.insert(id, self.address.clone());
        self.write(json!({ "id": id, "method": method, "params": params })).await?;
        Ok(id)
    }

    /// Sends a request and waits for its answer, ignoring anything else.
    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.request(method, params).await?;
        loop {
            let msg = self.recv().await?;
            if msg.get("method").is_none() && msg["id"] == id {
                return protocol::answer(method, msg);
            }
        }
    }

    pub fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    /// Closes the process if nobody else uses it. Returns whether it is closing.
    pub fn close_if_last(&self) -> bool {
        let mut routes = self.conn.routes.lock().unwrap();
        if routes.links == 1 {
            self.conn.close(&mut routes);
        }
        routes.closing
    }

    /// Lets go. If that closed the process, waits until it and its commands are gone.
    pub async fn release(self) {
        let conn = self.conn.clone();
        drop(self);
        conn.wait_if_closing().await;
    }

    /// Waits for a process that is ending. Returns why, and whether all it started is certainly gone.
    pub async fn finish(self) -> (String, bool) {
        let conn = self.conn.clone();
        // First, or a full inbox could hold up the end.
        drop(self);
        until_closed(&mut conn.closed.subscribe()).await;
        conn.exit.get().cloned().unwrap_or_else(|| ("Codex exited".into(), false))
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let mut routes = self.conn.routes.lock().unwrap();
        routes.threads.retain(|_, a| !a.same_channel(&self.address));
        routes.requests.retain(|_, a| !a.same_channel(&self.address));
        routes.links -= 1;
        if routes.links == 0 {
            self.conn.close(&mut routes);
        }
    }
}
