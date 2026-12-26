//! One `codex app-server` process, shared by every thread. It starts when the first thread needs it and
//! closes when the last one lets go.

use super::protocol;
use crate::process::{self, ProcessId};
use crate::store::{self, Store};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep_until, timeout};

/// The full history of a long thread is one line. We saw 124 MB.
const MAX_LINE: u64 = 512 * 1024 * 1024;
const START_TIMEOUT: Duration = Duration::from_secs(60);
const EXIT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long to keep reading after Codex has exited.
const LAST_LINES: Duration = Duration::from_millis(300);
/// How long Codex gets to save its history and exit after its daemon dies. It needs about 0.3 s.
const EXIT_GRACE: Duration = Duration::from_secs(2);
/// A command needs a moment to start before it can be recorded, and may start others later.
const RECORD_AFTER: Duration = Duration::from_millis(300);
const RECORD_EVERY: Duration = Duration::from_secs(10);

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
    leftovers: watch::Receiver<Option<bool>>,
}

impl Codex {
    /// Also starts stopping whatever an earlier daemon's Codex left running.
    pub async fn new(config: SessionConfig, store: Store, dir: PathBuf) -> Result<Arc<Self>> {
        // Read before any process of ours is recorded, so only earlier ones are stopped.
        let old = store.read(|db, _| store::processes(db)).await?;
        let (done, leftovers) = watch::channel(None);
        let cleaner = store.clone();
        tokio::spawn(async move {
            let gone = stop_and_forget(&cleaner, old, EXIT_GRACE).await;
            let _ = done.send(Some(gone));
        });
        Ok(Arc::new(Self { config, dir, store, current: Default::default(), leftovers }))
    }

    /// Waits until that is done. Returns whether nothing is certainly left.
    pub async fn leftovers_gone(&self) -> bool {
        self.leftovers.clone().wait_for(Option::is_some).await.is_ok_and(|gone| *gone == Some(true))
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
        let mut child = Command::new(&self.config.program)
            .arg("app-server")
            .envs(self.config.env.iter().cloned())
            .current_dir(&self.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .with_context(|| format!("cannot start {}", self.config.program))?;
        let pid = child.id().context("Codex exited while starting")? as i32;
        // Known before any prompt is sent, so recovery can tell when it is gone.
        let seen = process::tree(pid).await;
        if seen.is_empty() && child.try_wait()?.is_none() {
            process::terminate(&mut child).await;
            bail!("cannot list processes, so Codex could not be cleaned up after a crash");
        }
        let ids = seen.clone();
        self.store.write(move |tx| store::update_processes(&tx.db, &[], &ids)).await?;

        let (out, mut out_rx) = mpsc::channel::<String>(64);
        let (stop, mut stopping) = watch::channel(Stop::No);
        let mut stdin = child.stdin.take().expect("piped");
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    line = out_rx.recv() => match line {
                        Some(line) if stdin.write_all(line.as_bytes()).await.is_ok() => {}
                        _ => break,
                    },
                    _ = stop_asked(&mut stopping) => break,
                }
            }
            // Dropping stdin here tells Codex to save, stop its commands and exit.
        });

        let (lines_tx, lines) = mpsc::channel(256);
        let stdout = child.stdout.take().expect("piped");
        tokio::spawn(async move {
            let mut stdout = BufReader::new(stdout);
            loop {
                let mut buf = Vec::new();
                let line = match (&mut stdout).take(MAX_LINE).read_until(b'\n', &mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) if n as u64 == MAX_LINE => Err(anyhow!("Codex sent a line over 512 MB")),
                    Ok(_) if buf.iter().all(u8::is_ascii_whitespace) => continue,
                    Ok(_) => serde_json::from_slice(&buf).context("Codex sent a line that is not JSON"),
                };
                let failed = line.is_err();
                if lines_tx.send(line).await.is_err() || failed {
                    break;
                }
            }
        });

        // Keep the last few lines of stderr to explain an unexpected exit.
        let last_words = Arc::new(Mutex::new(VecDeque::new()));
        let stderr = child.stderr.take().expect("piped");
        let words = last_words.clone();
        let stderr_done = tokio::spawn(async move {
            let mut stderr = BufReader::new(stderr);
            let mut buf = Vec::new();
            while let Ok(1..) = (&mut stderr).take(8192).read_until(b'\n', &mut buf).await {
                let line = String::from_utf8_lossy(&buf).trim().to_owned();
                buf.clear();
                tracing::debug!(target: "codex", "{line}");
                let mut words = words.lock().unwrap();
                words.push_back(line);
                if words.len() > 5 {
                    words.pop_front();
                }
            }
        });

        let conn = Arc::new(Connection {
            pid,
            store: self.store.clone(),
            out,
            stop,
            next_id: AtomicU64::new(1),
            started: AtomicBool::new(false),
            routes: Mutex::default(),
            seen: tokio::sync::Mutex::new(seen),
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
            // A command can outlive Codex and hold stderr open, so do not wait long.
            let _ = timeout(Duration::from_millis(200), stderr_done).await;
            if !clean {
                for line in last_words.lock().unwrap().iter() {
                    error = format!("{error}\n{line}");
                }
            }
            let seen = conn.seen.lock().await.clone();
            let gone = stop_and_forget(&conn.store, seen, Duration::ZERO).await;
            let _ = conn.exit.set((error, gone));
            conn.closed.send_replace(true);
        });
        Ok(link)
    }
}

/// Ends the processes and what they started. Returns whether all are certainly gone.
async fn stop_and_forget(store: &Store, ids: Vec<ProcessId>, grace: Duration) -> bool {
    let gone = process::stop_leftovers(ids.clone(), grace).await;
    if !gone {
        tracing::warn!("some of Codex's processes could not be stopped");
    } else if let Err(e) = store.write(move |tx| store::update_processes(&tx.db, &ids, &[])).await {
        tracing::warn!("could not forget Codex's processes: {e:#}");
    }
    gone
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
    pid: i32,
    store: Store,
    out: mpsc::Sender<String>,
    stop: watch::Sender<Stop>,
    next_id: AtomicU64,
    started: AtomicBool,
    routes: Mutex<Routes>,
    /// What this process has running, as far as we know.
    seen: tokio::sync::Mutex<Vec<ProcessId>>,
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
        let mut record_at: Option<Instant> = None;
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
                _ = sleep_until(record_at.unwrap_or_else(Instant::now)), if record_at.is_some() => {
                    record_at = (!commands.is_empty()).then(|| Instant::now() + RECORD_EVERY);
                    tokio::spawn(self.clone().record());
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
                                record_at = Some(Instant::now() + RECORD_AFTER);
                            } else {
                                commands.remove(id);
                            }
                        }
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

    /// Notes what Codex has running, so it can be stopped if Codex dies.
    async fn record(self: Arc<Self>) {
        let mut seen = self.seen.lock().await;
        let Some(now) = process::refresh(self.pid, &seen).await else { return };
        let (old, new) = (seen.clone(), now.clone());
        *seen = now;
        if let Err(e) = self.store.write(move |tx| store::update_processes(&tx.db, &old, &new)).await {
            tracing::warn!("could not record Codex's processes: {e:#}");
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
