//! One `codex app-server` process serving one thread.

use super::protocol;
use crate::agent::{AgentCommand, AgentEvent, AgentHandle, Found};
use crate::model::{ItemKind, ItemStatus, Thread, TurnStatus};
use crate::process;
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until, timeout};

const MAX_LINE: u64 = 64 * 1024 * 1024;
const OPEN_TIMEOUT: Duration = Duration::from_secs(60);
const EXIT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long to keep reading after Codex has exited.
const LAST_LINES: Duration = Duration::from_millis(300);
const READ_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug)]
pub struct SessionConfig {
    pub program: String,
    pub env: Vec<(String, String)>,
    /// How long Codex may take to stop a turn before we stop Codex.
    pub stop_timeout: Duration,
}

enum Pending {
    StartTurn,
    Interrupt,
    Clean,
}

#[derive(Default)]
struct ActiveTurn {
    native_id: Option<String>,
    /// Set once a stop is asked for.
    stop_by: Option<Instant>,
    /// How the turn ended, held back until its commands are stopped too.
    ended: Option<(TurnStatus, Option<String>)>,
}

struct Session {
    thread: Thread,
    config: SessionConfig,
    /// The thread's ID at Codex.
    native_id: String,
    stdin: Option<mpsc::Sender<String>>,
    lines: mpsc::Receiver<Result<Value>>,
    commands: mpsc::Receiver<AgentCommand>,
    events: mpsc::Sender<AgentEvent>,
    next_id: u64,
    pending: HashMap<u64, Pending>,
    /// Requests from Codex waiting for the user, by key.
    questions: HashMap<String, Value>,
    turn: Option<ActiveTurn>,
}

/// A started process, before anything has been said to it.
struct Started {
    child: Child,
    session: Session,
    handle: AgentHandle,
    last_words: Arc<Mutex<VecDeque<String>>>,
    stderr_done: JoinHandle<()>,
}

fn start(thread: Thread, config: SessionConfig) -> Result<Started> {
    let mut child = Command::new(&config.program)
        .arg("app-server")
        .envs(config.env.iter().cloned())
        .current_dir(&thread.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .with_context(|| format!("cannot start {} in {}", config.program, thread.cwd))?;

    let (stdin_tx, mut stdin_rx) = mpsc::channel::<String>(64);
    let mut stdin = child.stdin.take().expect("piped");
    tokio::spawn(async move {
        while let Some(line) = stdin_rx.recv().await {
            if stdin.write_all(line.as_bytes()).await.is_err() {
                break;
            }
        }
        // Dropping stdin here tells Codex to save and exit.
    });

    let (lines_tx, lines) = mpsc::channel(256);
    let stdout = child.stdout.take().expect("piped");
    tokio::spawn(async move {
        let mut stdout = BufReader::new(stdout);
        loop {
            let mut buf = Vec::new();
            let line = match (&mut stdout).take(MAX_LINE).read_until(b'\n', &mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) if n as u64 == MAX_LINE => Err(anyhow!("Codex sent a line over 64 MB")),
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

    let (commands_tx, commands) = mpsc::channel(64);
    let (events_tx, events) = mpsc::channel(256);
    let session = Session {
        native_id: String::new(),
        thread,
        config,
        stdin: Some(stdin_tx),
        lines,
        commands,
        events: events_tx,
        next_id: 0,
        pending: HashMap::new(),
        questions: HashMap::new(),
        turn: None,
    };
    let handle = AgentHandle { pid: child.id(), commands: commands_tx, events };
    Ok(Started { child, session, handle, last_words, stderr_done })
}

pub fn spawn(thread: Thread, config: SessionConfig) -> Result<AgentHandle> {
    let Started { mut child, mut session, handle, last_words, stderr_done } = start(thread, config)?;
    tokio::spawn(async move {
        let result = session.run(&mut child).await;
        session.close(&mut child, result.is_ok()).await;
        let error = match result {
            Ok(()) => None,
            Err(e) => {
                // A command can outlive Codex and hold stderr open, so do not wait long.
                let _ = timeout(Duration::from_millis(200), stderr_done).await;
                let words = Vec::from(last_words.lock().unwrap().clone()).join("\n");
                Some(if words.is_empty() { format!("{e:#}") } else { format!("{e:#}\n{words}") })
            }
        };
        let _ = session.events.send(AgentEvent::Exited { error }).await;
    });
    Ok(handle)
}

/// Asks a new Codex process what became of a prompt. Reading does not start or change anything.
pub async fn find_prompt(thread: Thread, config: SessionConfig, message_id: &str) -> Result<Found> {
    let native_id = thread.native_id.clone().context("Codex never named the thread")?;
    let Started { mut child, mut session, handle: _handle, .. } = start(thread, config)?;
    let read = async {
        session.handshake().await?;
        match session.request_now("thread/read", protocol::read_thread(&native_id)).await {
            Ok(reply) => protocol::find_prompt(&reply["thread"], message_id),
            Err(e) if e.to_string().contains("thread not loaded") => Ok(Found::NoThread),
            Err(e) => Err(e),
        }
    };
    let found = tokio::select! {
        r = timeout(READ_TIMEOUT, read) => r,
        _ = child.wait() => Ok(Err(anyhow!("Codex exited while reading its history"))),
    };
    session.close(&mut child, true).await;
    found.context("Codex took over 60 seconds to read its history")?
}

impl Session {
    /// Runs until asked to shut down (`Ok`) or until something breaks (`Err`).
    ///
    /// Watches the process and not only its output, which a surviving command can hold open.
    async fn run(&mut self, child: &mut Child) -> Result<()> {
        // Opening waits for Codex, so a shutdown must be able to cut it short.
        let mut early = Vec::new();
        let mut commands = std::mem::replace(&mut self.commands, mpsc::channel(1).1);
        let mut open = Box::pin(timeout(OPEN_TIMEOUT, self.open()));
        loop {
            tokio::select! {
                r = &mut open => {
                    r.context("Codex took over 60 seconds to start")??;
                    break;
                }
                c = commands.recv() => match c {
                    None | Some(AgentCommand::Shutdown) => return Ok(()),
                    Some(c) => early.push(c),
                },
                _ = child.wait() => bail!("Codex exited while starting"),
            }
        }
        drop(open);
        self.commands = commands;
        for c in early {
            self.on_command(c).await?;
        }
        let mut exited: Option<Instant> = None;
        loop {
            let stop_by = self.turn.as_ref().and_then(|t| t.stop_by);
            tokio::select! {
                biased;
                c = self.commands.recv() => match c {
                    None | Some(AgentCommand::Shutdown) => return Ok(()),
                    Some(c) => self.on_command(c).await?,
                },
                _ = sleep_until(stop_by.unwrap_or_else(Instant::now)), if stop_by.is_some() => {
                    bail!("Codex did not stop the turn in time, so it was shut down");
                }
                // It may have said something just before, so read that first.
                _ = child.wait(), if exited.is_none() => exited = Some(Instant::now() + LAST_LINES),
                _ = sleep_until(exited.unwrap_or_else(Instant::now)), if exited.is_some() => {
                    bail!("Codex exited unexpectedly");
                }
                line = self.lines.recv() => {
                    let msg = line.ok_or_else(|| anyhow!("Codex exited unexpectedly"))??;
                    self.on_message(msg).await?;
                }
            }
        }
    }

    async fn handshake(&mut self) -> Result<()> {
        self.request_now("initialize", protocol::initialize()).await?;
        self.write(json!({ "method": "initialized" })).await
    }

    async fn open(&mut self) -> Result<()> {
        self.handshake().await?;
        let (method, params) = protocol::open_thread(&self.thread);
        let reply = self.request_now(method, params).await?;
        let id = reply["thread"]["id"].as_str().context("Codex did not name the thread")?;
        self.native_id = id.to_owned();
        self.emit(AgentEvent::ThreadReady { native_id: id.to_owned() }).await
    }

    /// Closing stdin lets Codex save its history and stop its commands.
    async fn close(&mut self, child: &mut Child, clean: bool) {
        self.stdin = None;
        if clean {
            let gone = timeout(EXIT_TIMEOUT, async {
                loop {
                    // Keep reading, or Codex could block on a full pipe and never exit.
                    tokio::select! {
                        _ = child.wait() => break,
                        Some(_) = self.lines.recv() => {}
                    }
                }
            });
            if gone.await.is_ok() {
                return;
            }
        }
        process::terminate(child).await;
    }

    async fn emit(&self, event: AgentEvent) -> Result<()> {
        self.events.send(event).await.map_err(|_| anyhow!("the thread is gone"))
    }

    async fn write(&self, msg: Value) -> Result<()> {
        let stdin = self.stdin.as_ref().context("Codex is closing")?;
        stdin.send(format!("{msg}\n")).await.map_err(|_| anyhow!("Codex stopped reading"))
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<u64> {
        self.next_id += 1;
        self.write(json!({ "id": self.next_id, "method": method, "params": params })).await?;
        Ok(self.next_id)
    }

    /// Sends a request and waits for its answer. Only used before the first turn.
    async fn request_now(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.request(method, params).await?;
        loop {
            let mut msg = self.lines.recv().await.ok_or_else(|| anyhow!("Codex exited while starting"))??;
            if msg.get("method").is_none() && msg["id"] == id {
                if let Some(e) = msg.get("error") {
                    bail!("Codex refused {method}: {}", e["message"].as_str().unwrap_or("no reason given"));
                }
                return Ok(msg["result"].take());
            }
            self.on_message(msg).await?;
        }
    }

    async fn on_command(&mut self, command: AgentCommand) -> Result<()> {
        match command {
            AgentCommand::StartTurn { message_id, text } => {
                let effort = self.thread.effort.as_deref();
                let params = protocol::start_turn(&self.native_id, &message_id, &text, effort);
                let id = self.request("turn/start", params).await?;
                self.pending.insert(id, Pending::StartTurn);
                self.turn = Some(ActiveTurn::default());
            }
            AgentCommand::Interrupt => {
                let Some(turn) = &mut self.turn else { return Ok(()) };
                if turn.stop_by.is_none() {
                    turn.stop_by = Some(Instant::now() + self.config.stop_timeout);
                    self.send_interrupt().await?;
                }
            }
            AgentCommand::Answer { key, decision } => {
                if let Some(id) = self.questions.remove(&key) {
                    self.write(json!({ "id": id, "result": protocol::approval_answer(decision) })).await?;
                }
            }
            AgentCommand::Shutdown => {}
        }
        Ok(())
    }

    /// Needs the turn's ID, so an early stop waits until Codex has named the turn.
    async fn send_interrupt(&mut self) -> Result<()> {
        let Some(turn) = &self.turn else { return Ok(()) };
        if let (Some(_), Some(id)) = (turn.stop_by, &turn.native_id) {
            let params = protocol::interrupt(&self.native_id, id);
            let id = self.request("turn/interrupt", params).await?;
            self.pending.insert(id, Pending::Interrupt);
        }
        Ok(())
    }

    async fn turn_named(&mut self, id: &str) -> Result<()> {
        match &mut self.turn {
            Some(turn) if turn.native_id.is_none() => turn.native_id = Some(id.to_owned()),
            _ => return Ok(()),
        }
        self.emit(AgentEvent::TurnStarted { native_id: id.to_owned() }).await?;
        self.send_interrupt().await
    }

    async fn end_turn(&mut self, status: TurnStatus, error: Option<String>) -> Result<()> {
        self.turn = None;
        self.questions.clear();
        self.emit(AgentEvent::TurnEnded { status, error }).await
    }

    async fn on_message(&mut self, msg: Value) -> Result<()> {
        match (msg["method"].as_str(), msg.get("id")) {
            (Some(method), Some(id)) => self.on_request(method, id, &msg["params"]).await,
            (Some(method), None) => self.on_notification(method, &msg["params"]).await,
            (None, _) => self.on_response(&msg).await,
        }
    }

    async fn on_response(&mut self, msg: &Value) -> Result<()> {
        let Some(pending) = msg["id"].as_u64().and_then(|id| self.pending.remove(&id)) else {
            return Ok(());
        };
        let error = msg.get("error").map(|e| e["message"].as_str().unwrap_or("no reason given"));
        match (pending, error) {
            (Pending::StartTurn, Some(e)) => {
                self.end_turn(TurnStatus::Failed, Some(format!("Codex refused the prompt: {e}"))).await
            }
            (Pending::StartTurn, None) => match msg["result"]["turn"]["id"].as_str() {
                Some(id) => self.turn_named(id).await,
                None => bail!("Codex did not name the turn"),
            },
            // The turn may have just ended. If not, the stop deadline takes over.
            (Pending::Interrupt, Some(e)) => {
                tracing::debug!("turn/interrupt: {e}");
                Ok(())
            }
            (Pending::Interrupt, None) => Ok(()),
            (Pending::Clean, Some(e)) => bail!("Codex could not stop the turn's commands: {e}"),
            (Pending::Clean, None) => match self.turn.as_mut().and_then(|t| t.ended.take()) {
                Some((status, error)) => self.end_turn(status, error).await,
                None => Ok(()),
            },
        }
    }

    async fn on_request(&mut self, method: &str, id: &Value, p: &Value) -> Result<()> {
        let text = |key: &str| p[key].as_str().map(str::to_owned);
        let (kind, detail) = match method {
            "item/commandExecution/requestApproval" => {
                (ItemKind::Command, text("command").unwrap_or_else(|| "network access".into()))
            }
            "item/fileChange/requestApproval" => (
                ItemKind::FileChange,
                text("grantRoot").map_or("edit files".into(), |r| format!("edit files in {r}")),
            ),
            _ => {
                // Codex waits for an answer, so silence would hang the turn.
                tracing::info!("declined unsupported request {method}");
                let error = json!({ "code": -32601, "message": format!("{method} is not supported") });
                return self.write(json!({ "id": id, "error": error })).await;
            }
        };
        if self.turn.is_none() {
            // Nobody is watching for this one.
            let answer = protocol::approval_answer(crate::model::Decision::Decline);
            return self.write(json!({ "id": id, "result": answer })).await;
        }
        let key = id.to_string();
        self.questions.insert(key.clone(), id.clone());
        self.emit(AgentEvent::ApprovalRequested { key, kind, detail, reason: text("reason") }).await
    }

    async fn on_notification(&mut self, method: &str, p: &Value) -> Result<()> {
        if method == "serverRequest/resolved" {
            let key = p["requestId"].to_string();
            self.questions.remove(&key);
            return self.emit(AgentEvent::ApprovalClosed { key }).await;
        }
        // Codex also reports on threads its own subagents run.
        if self.native_id.is_empty() || p["threadId"] != self.native_id.as_str() {
            return Ok(());
        }
        if method == "turn/started" {
            return match p["turn"]["id"].as_str() {
                Some(id) => self.turn_named(id).await,
                None => Ok(()),
            };
        }
        let turn_id = if method == "turn/completed" { &p["turn"]["id"] } else { &p["turnId"] };
        let ours = self.turn.as_ref().and_then(|t| t.native_id.as_deref());
        if ours.is_none() || turn_id.as_str() != ours {
            return Ok(());
        }
        let delta = || {
            let field = |key: &str| p[key].as_str().unwrap_or_default().to_owned();
            (field("itemId"), field("delta"))
        };
        match method {
            "item/started" => {
                if let Some(mut item) = protocol::item(&p["item"]) {
                    item.status = ItemStatus::InProgress;
                    self.emit(AgentEvent::ItemStarted(item)).await?;
                }
            }
            "item/completed" => {
                if let Some(mut item) = protocol::item(&p["item"]) {
                    if item.status == ItemStatus::InProgress {
                        item.status = ItemStatus::Completed;
                    }
                    self.emit(AgentEvent::ItemCompleted(item)).await?;
                }
            }
            "item/agentMessage/delta" | "item/reasoning/summaryTextDelta" | "item/plan/delta" => {
                let (native_id, text) = delta();
                self.emit(AgentEvent::TextDelta { native_id, text }).await?;
            }
            "item/reasoning/summaryPartAdded" if p["summaryIndex"].as_u64() > Some(0) => {
                let (native_id, _) = delta();
                self.emit(AgentEvent::TextDelta { native_id, text: "\n\n".into() }).await?;
            }
            "item/commandExecution/outputDelta" => {
                let (native_id, text) = delta();
                self.emit(AgentEvent::CommandOutput { native_id, text }).await?;
            }
            "turn/completed" => {
                let (status, error) = protocol::turn_result(&p["turn"]);
                let turn = self.turn.as_mut().expect("checked above");
                if turn.stop_by.is_none() {
                    return self.end_turn(status, error).await;
                }
                // Codex ends the turn but leaves its command running. Stop that before saying so.
                turn.ended = Some((status, error));
                let id = self
                    .request("thread/backgroundTerminals/clean", protocol::clean_terminals(&self.native_id))
                    .await?;
                self.pending.insert(id, Pending::Clean);
            }
            _ => {}
        }
        Ok(())
    }
}
