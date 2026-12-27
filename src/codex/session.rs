//! One thread's use of the shared Codex process.

use super::protocol;
use super::server::{Codex, Link};
use crate::agent::{AgentCommand, AgentEvent, AgentHandle, Found};
use crate::delegation::McpServer;
use crate::model::{ItemKind, ItemStatus, Thread, TurnStatus};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, sleep_until, timeout};

const OPEN_TIMEOUT: Duration = Duration::from_secs(60);
const READ_TIMEOUT: Duration = Duration::from_secs(60);

enum Pending {
    StartTurn,
    Add,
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
    /// A prompt that we sent during the turn, until Codex takes it up.
    added: Option<String>,
}

struct Session {
    link: Link,
    thread: Thread,
    /// The thread's ID at Codex.
    native_id: String,
    stop_timeout: Duration,
    events: mpsc::Sender<AgentEvent>,
    pending: HashMap<u64, Pending>,
    /// Requests from Codex waiting for the user, by key.
    questions: HashMap<String, Value>,
    turn: Option<ActiveTurn>,
}

pub fn spawn(codex: Arc<Codex>, thread: Thread, mcp: Option<McpServer>) -> AgentHandle {
    let (commands_tx, commands) = mpsc::channel(64);
    let (events_tx, events) = mpsc::channel(256);
    tokio::spawn(async move {
        let (error, gone) = run(&codex, thread, mcp, commands, &events_tx).await;
        let _ = events_tx.send(AgentEvent::Exited { error, gone }).await;
    });
    AgentHandle { commands: commands_tx, events }
}

/// Runs until asked to shut down or until something breaks. Returns what broke, and whether
/// everything Codex had started is certainly gone.
async fn run(
    codex: &Codex,
    thread: Thread,
    mcp: Option<McpServer>,
    mut commands: mpsc::Receiver<AgentCommand>,
    events: &mpsc::Sender<AgentEvent>,
) -> (Option<String>, bool) {
    // Opening waits for Codex, so a shutdown must be able to cut it short.
    let mut early = Vec::new();
    let mut open = Box::pin(Session::open(codex, thread, mcp, events.clone()));
    let opened = loop {
        tokio::select! {
            r = &mut open => break r,
            c = commands.recv() => match c {
                None | Some(AgentCommand::Shutdown) => return (None, true),
                Some(c) => early.push(c),
            },
        }
    };
    let mut session = match opened {
        Ok(session) => session,
        // Nothing was asked of it yet, so nothing is running.
        Err(e) => return (Some(format!("{e:#}")), true),
    };
    let mut result = session.serve(early, &mut commands).await;
    if result.is_ok() && !session.link.close_if_last() {
        result = session.leave().await;
    }
    match result {
        Ok(()) => {
            session.link.release().await;
            (None, true)
        }
        // We cannot tell what this thread is still doing, and only ending Codex settles that.
        Err(e) => {
            session.link.conn.kill(&format!("{e:#}"));
            let (why, gone) = session.link.finish().await;
            (Some(why), gone)
        }
    }
}

/// Asks Codex what became of a prompt. Reading does not start or change anything.
pub async fn find_prompt(codex: &Codex, thread: &Thread, message_id: &str) -> Result<Found> {
    let native_id = thread.native_id.as_ref().context("Codex never named the thread")?;
    let mut tries = 0;
    loop {
        tries += 1;
        let mut link = codex.connect().await?;
        let read = timeout(READ_TIMEOUT, look_for(&mut link, native_id, message_id)).await;
        // Another thread may have brought the process down, which says nothing about this one.
        let again = tries == 1 && link.is_closed();
        link.release().await;
        if again {
            continue;
        }
        return match read.context("Codex took over 60 seconds to read its history")? {
            Ok(found) => Ok(found),
            Err(e) if e.to_string().contains("thread not loaded") => Ok(Found::NoThread),
            Err(e) => Err(e),
        };
    }
}

async fn look_for(link: &mut Link, native_id: &str, message_id: &str) -> Result<Found> {
    // Ours is normally the last turn, and a long thread's full history can be over 100 MB.
    let newest = link.call("thread/turns/list", protocol::newest_turn(native_id)).await;
    if let Ok(found @ Found::Turn { .. }) =
        newest.and_then(|reply| protocol::find_prompt(&reply["data"], message_id))
    {
        return Ok(found);
    }
    // Only the full history can show that a prompt is absent, which may lead to sending it again.
    let reply = link.call("thread/read", protocol::read_thread(native_id)).await?;
    protocol::find_prompt(&reply["thread"]["turns"], message_id)
}

impl Session {
    async fn open(
        codex: &Codex,
        thread: Thread,
        mcp: Option<McpServer>,
        events: mpsc::Sender<AgentEvent>,
    ) -> Result<Self> {
        let mut link = codex.connect().await?;
        let (method, params) = protocol::open_thread(&thread, mcp.as_ref());
        let mut tries = 0;
        let reply = loop {
            tries += 1;
            match timeout(OPEN_TIMEOUT, link.call(method, params.clone())).await {
                Ok(Ok(reply)) => break reply,
                // Codex can refuse a thread for a moment while it is still unloading it.
                Ok(Err(_)) if tries < 3 && method == "thread/resume" && !link.is_closed() => {
                    sleep(Duration::from_millis(500)).await;
                }
                Ok(Err(e)) => return Err(e),
                Err(_) => {
                    link.conn.kill("Codex took over 60 seconds to open a thread");
                    return Err(anyhow!(link.finish().await.0));
                }
            }
        };
        let native_id = reply["thread"]["id"].as_str().context("Codex did not name the thread")?.to_owned();
        link.follow(&native_id);
        let session = Self {
            link,
            thread,
            native_id: native_id.clone(),
            stop_timeout: codex.config.stop_timeout,
            events,
            pending: HashMap::new(),
            questions: HashMap::new(),
            turn: None,
        };
        session.emit(AgentEvent::ThreadReady { native_id }).await;
        Ok(session)
    }

    async fn serve(
        &mut self,
        early: Vec<AgentCommand>,
        commands: &mut mpsc::Receiver<AgentCommand>,
    ) -> Result<()> {
        for c in early {
            self.on_command(c).await?;
        }
        loop {
            let stop_by = self.turn.as_ref().and_then(|t| t.stop_by);
            tokio::select! {
                biased;
                c = commands.recv() => match c {
                    None | Some(AgentCommand::Shutdown) => return Ok(()),
                    Some(c) => self.on_command(c).await?,
                },
                _ = sleep_until(stop_by.unwrap_or_else(Instant::now)), if stop_by.is_some() => {
                    bail!("Codex did not stop a turn in time, so it was shut down");
                }
                msg = self.link.recv() => self.on_message(msg?).await?,
            }
        }
    }

    /// Leaves nothing of this thread running in a process that others still use.
    async fn leave(&mut self) -> Result<()> {
        let limit = self.stop_timeout;
        let leave = async {
            if self.turn.is_some() {
                self.on_command(AgentCommand::Interrupt).await?;
                while self.turn.is_some() {
                    let msg = self.link.recv().await?;
                    self.on_message(msg).await?;
                }
            } else {
                let params = protocol::clean_terminals(&self.native_id);
                self.link.call("thread/backgroundTerminals/clean", params).await?;
            }
            // Codex then unloads the thread, which frees its memory.
            self.link.call("thread/unsubscribe", protocol::unsubscribe(&self.native_id)).await
        };
        timeout(limit, leave).await.context("Codex did not let go of a thread, so it was shut down")??;
        Ok(())
    }

    /// If the thread is no longer listening, its end of the commands closes and we stop anyway.
    async fn emit(&self, event: AgentEvent) {
        let _ = self.events.send(event).await;
    }

    async fn on_command(&mut self, command: AgentCommand) -> Result<()> {
        match command {
            AgentCommand::StartTurn { message_id, text } => {
                let effort = self.thread.effort.as_deref();
                let params = protocol::start_turn(&self.native_id, &message_id, &text, effort);
                let id = self.link.request("turn/start", params).await?;
                self.pending.insert(id, Pending::StartTurn);
                self.turn = Some(ActiveTurn::default());
            }
            AgentCommand::Add { message_id, text } => {
                if let Some(turn) = &mut self.turn
                    && let (Some(id), None) = (&turn.native_id, turn.stop_by)
                {
                    let params = protocol::steer(&self.native_id, id, &message_id, &text);
                    turn.added = Some(message_id);
                    let id = self.link.request("turn/steer", params).await?;
                    self.pending.insert(id, Pending::Add);
                }
            }
            AgentCommand::Interrupt => {
                let Some(turn) = &mut self.turn else { return Ok(()) };
                if turn.stop_by.is_none() {
                    turn.stop_by = Some(Instant::now() + self.stop_timeout);
                    self.send_interrupt().await?;
                }
            }
            AgentCommand::Answer { key, decision } => {
                if let Some(id) = self.questions.remove(&key) {
                    let answer = protocol::approval_answer(decision);
                    self.link.write(json!({ "id": id, "result": answer })).await?;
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
            let id = self.link.request("turn/interrupt", params).await?;
            self.pending.insert(id, Pending::Interrupt);
        }
        Ok(())
    }

    async fn turn_named(&mut self, id: &str) -> Result<()> {
        match &mut self.turn {
            Some(turn) if turn.native_id.is_none() => turn.native_id = Some(id.to_owned()),
            _ => return Ok(()),
        }
        self.emit(AgentEvent::TurnStarted { native_id: id.to_owned() }).await;
        self.send_interrupt().await
    }

    async fn end_turn(&mut self, status: TurnStatus, error: Option<String>) {
        self.turn = None;
        self.questions.clear();
        self.emit(AgentEvent::TurnEnded { status, error, next: None }).await;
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
                self.end_turn(TurnStatus::Failed, Some(format!("Codex refused the prompt: {e}"))).await;
                Ok(())
            }
            (Pending::StartTurn, None) => match msg["result"]["turn"]["id"].as_str() {
                Some(id) => self.turn_named(id).await,
                None => bail!("Codex did not name the turn"),
            },
            // It is only taken up once Codex shows it in the turn. If the turn has just ended, it never is.
            (Pending::Add, e) => {
                tracing::debug!("turn/steer: {}", e.unwrap_or("accepted"));
                Ok(())
            }
            // The turn may have just ended. If not, the stop deadline takes over.
            (Pending::Interrupt, Some(e)) => {
                tracing::debug!("turn/interrupt: {e}");
                Ok(())
            }
            (Pending::Interrupt, None) => Ok(()),
            (Pending::Clean, Some(e)) => bail!("Codex could not stop the turn's commands: {e}"),
            (Pending::Clean, None) => {
                if let Some((status, error)) = self.turn.as_mut().and_then(|t| t.ended.take()) {
                    self.end_turn(status, error).await;
                }
                Ok(())
            }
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
                tracing::info!("declined unsupported request {method}");
                return self.link.write(protocol::refuse(method, id)).await;
            }
        };
        if self.turn.is_none() {
            // Nobody is watching for this one.
            return self.link.write(protocol::refuse(method, id)).await;
        }
        let key = id.to_string();
        self.questions.insert(key.clone(), id.clone());
        self.emit(AgentEvent::ApprovalRequested { key, kind, detail, reason: text("reason") }).await;
        Ok(())
    }

    async fn on_notification(&mut self, method: &str, p: &Value) -> Result<()> {
        if method == "serverRequest/resolved" {
            let key = p["requestId"].to_string();
            self.questions.remove(&key);
            self.emit(AgentEvent::ApprovalClosed { key }).await;
            return Ok(());
        }
        // We also hear about threads that our own subagents run.
        if p["threadId"] != self.native_id.as_str() {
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
                    self.emit(AgentEvent::ItemStarted(item)).await;
                }
            }
            "item/completed" if p["item"]["type"] == "userMessage" => {
                let added = self
                    .turn
                    .as_mut()
                    .and_then(|t| t.added.take_if(|id| p["item"]["clientId"] == id.as_str()));
                if let Some(message_id) = added {
                    self.emit(AgentEvent::Joined { message_id }).await;
                }
            }
            "item/completed" => {
                if let Some(mut item) = protocol::item(&p["item"]) {
                    if item.status == ItemStatus::InProgress {
                        item.status = ItemStatus::Completed;
                    }
                    self.emit(AgentEvent::ItemCompleted(item)).await;
                }
            }
            "item/agentMessage/delta" | "item/reasoning/summaryTextDelta" | "item/plan/delta" => {
                let (native_id, text) = delta();
                self.emit(AgentEvent::TextDelta { native_id, text }).await;
            }
            "item/reasoning/summaryPartAdded" if p["summaryIndex"].as_u64() > Some(0) => {
                let (native_id, _) = delta();
                self.emit(AgentEvent::TextDelta { native_id, text: "\n\n".into() }).await;
            }
            "item/commandExecution/outputDelta" => {
                let (native_id, text) = delta();
                self.emit(AgentEvent::CommandOutput { native_id, text }).await;
            }
            "turn/completed" => {
                let (status, error) = protocol::turn_result(&p["turn"]);
                let turn = self.turn.as_mut().expect("checked above");
                if turn.stop_by.is_none() {
                    self.end_turn(status, error).await;
                    return Ok(());
                }
                // Codex ends the turn but leaves its command running. Stop that before saying so.
                turn.ended = Some((status, error));
                let id = self
                    .link
                    .request("thread/backgroundTerminals/clean", protocol::clean_terminals(&self.native_id))
                    .await?;
                self.pending.insert(id, Pending::Clean);
            }
            _ => {}
        }
        Ok(())
    }
}
