//! One `agy acp` process, serving one thread.

use super::AcpConfig;
use super::connection::Connection;
use super::history::NO_SESSION;
use super::protocol::{self, Texts};
use crate::agent::{AgentCommand, AgentEvent, AgentHandle, Choice};
use crate::child::{LAST_LINES, Schedule};
use crate::delegation::McpServer;
use crate::model::{Decision, ItemKind, ItemStatus, Thread, TurnStatus};
use crate::store::Store;
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until};

struct Turn {
    id: String,
    /// The request that carries the prompt. Its answer ends the turn.
    request: u64,
    /// The agent has said something about it.
    started: bool,
    /// Set once a stop is asked for.
    stop_by: Option<Instant>,
    texts: Texts,
    /// A prompt that we sent during the turn, and its request.
    added: Option<(String, u64)>,
}

struct Session {
    connection: Connection,
    id: String,
    /// What the agent works with.
    choice: Choice,
    stop_timeout: Duration,
    /// The user allowed our tools by letting the thread delegate.
    delegates: bool,
    events: mpsc::Sender<AgentEvent>,
    turn: Option<Turn>,
    /// Requests from the agent waiting for the user, by their ID.
    questions: HashMap<String, Value>,
    look: Schedule,
}

pub fn spawn(
    config: AcpConfig,
    store: Store,
    thread: Thread,
    has_history: bool,
    mcp: Option<McpServer>,
) -> AgentHandle {
    let (commands_tx, mut commands) = mpsc::channel(64);
    let (events_tx, events) = mpsc::channel(256);
    tokio::spawn(async move {
        let (error, gone) = match Connection::open(&config, &store, &thread).await {
            Ok(mut connection) => {
                let started = tokio::select! {
                    r = start(&mut connection, &thread, has_history, mcp.as_ref()) => r.map(Some),
                    () = shutdown(&mut commands) => Ok(None),
                };
                match started {
                    Ok(Some(id)) => {
                        let mut session = Session {
                            connection,
                            id,
                            choice: Choice::of(&thread),
                            stop_timeout: config.stop_timeout,
                            delegates: mcp.is_some(),
                            events: events_tx.clone(),
                            turn: None,
                            questions: HashMap::new(),
                            look: Schedule::new(),
                        };
                        let result = session.serve(&mut commands).await;
                        session.connection.close(result.err().map(|e| format!("{e:#}"))).await
                    }
                    Ok(None) => connection.close(None).await,
                    Err(e) => connection.close(Some(format!("{e:#}"))).await,
                }
            }
            // Nothing was asked of it yet, so nothing is running.
            Err(e) => (Some(format!("{e:#}")), true),
        };
        let _ = events_tx.send(AgentEvent::Exited { error, gone }).await;
    });
    AgentHandle { commands: commands_tx, events }
}

async fn shutdown(commands: &mut mpsc::Receiver<AgentCommand>) {
    while !matches!(commands.recv().await, None | Some(AgentCommand::Shutdown)) {}
}

/// Opens the thread's session, or a new one, and returns its ID.
async fn start(
    c: &mut Connection,
    thread: &Thread,
    has_history: bool,
    mcp: Option<&McpServer>,
) -> Result<String> {
    c.initialize().await?;
    let mut session = None;
    if let Some(id) = &thread.native_id {
        let params = protocol::open(&thread.cwd, Some(id), mcp);
        // Resuming is quick but does not say why it fails. Loading does.
        let mut opened = c.ask("session/resume", params.clone(), |_| {}).await?;
        if opened.is_err() {
            opened = c.ask("session/load", params, |_| {}).await?;
        }
        match opened {
            Ok(_) => session = Some(id.clone()),
            Err(e) if e["code"] == NO_SESSION => {}
            Err(e) => bail!("Antigravity cannot open this thread: {}", protocol::why(&e)),
        }
    }
    if has_history && session.is_none() {
        bail!("Antigravity no longer has this thread's history, so start a new thread");
    }
    let id = match session {
        Some(id) => id,
        None => {
            let (method, from) = match &thread.forked_from {
                Some(origin) => ("session/fork", Some(origin.native_id.as_str())),
                None => ("session/new", None),
            };
            let r = c.must(method, protocol::open(&thread.cwd, from, mcp)).await?;
            r["sessionId"].as_str().ok_or_else(|| anyhow!("Antigravity gave the session no ID"))?.to_owned()
        }
    };
    if let Some(mode) = protocol::mode(thread.access) {
        c.must("session/set_mode", json!({ "sessionId": id, "modeId": mode })).await?;
    }
    choose(c, &id, &Choice::of(thread)).await?;
    Ok(id)
}

/// Sets the model and effort. Without one, what the session has stays.
async fn choose(c: &mut Connection, id: &str, choice: &Choice) -> Result<()> {
    if let Some(model) = &choice.model {
        // Either one name for the model and its effort, as `agy models` lists them, or the model's alone.
        let named = json!({ "sessionId": id, "modelId": model });
        if c.ask("session/set_model", named, |_| {}).await?.is_err() {
            let option = json!({ "sessionId": id, "configId": "model", "value": model });
            if let Err(e) = c.ask("session/set_config_option", option, |_| {}).await? {
                bail!("{}. Run agy models to see which there are", protocol::why(&e));
            }
        }
    }
    if let Some(effort) = &choice.effort {
        let option = json!({ "sessionId": id, "configId": "thought_level", "value": effort });
        if let Err(e) = c.ask("session/set_config_option", option, |_| {}).await? {
            bail!("Antigravity does not take effort {effort} for this model: {}", protocol::why(&e));
        }
    }
    Ok(())
}

impl Session {
    async fn serve(&mut self, commands: &mut mpsc::Receiver<AgentCommand>) -> Result<()> {
        self.emit(AgentEvent::ThreadReady { native_id: self.id.clone() }).await;
        let mut exited: Option<Instant> = None;
        loop {
            let stop_by = self.turn.as_ref().and_then(|t| t.stop_by);
            let busy = self.turn.is_some();
            let at = |t: Option<Instant>| sleep_until(t.unwrap_or_else(Instant::now));
            let process = &mut self.connection.process;
            tokio::select! {
                biased;
                c = commands.recv() => match c {
                    None | Some(AgentCommand::Shutdown) => return Ok(()),
                    Some(c) => self.on_command(c).await?,
                },
                _ = at(stop_by), if stop_by.is_some() => {
                    bail!("Antigravity did not stop a turn in time, so it was shut down");
                }
                _ = self.look.due(busy) => {
                    tokio::spawn(process.tracked.clone().record());
                }
                // It may have said something just before, so read that first.
                _ = process.child.wait(), if exited.is_none() => exited = Some(Instant::now() + LAST_LINES),
                _ = at(exited), if exited.is_some() => bail!("Antigravity exited unexpectedly"),
                line = process.lines.recv() => {
                    let msg = line.ok_or_else(|| anyhow!("Antigravity exited unexpectedly"))??;
                    self.on_message(&msg).await?;
                }
            }
        }
    }

    /// If the thread is no longer listening, its end of the commands closes and we stop anyway.
    async fn emit(&self, event: AgentEvent) {
        let _ = self.events.send(event).await;
    }

    async fn on_command(&mut self, command: AgentCommand) -> Result<()> {
        match command {
            AgentCommand::StartTurn { message_id, text, choice } => {
                if choice != self.choice {
                    if let Err(e) = choose(&mut self.connection, &self.id, &choice).await {
                        // Half of it may have worked, so the next prompt sets both again.
                        self.choice = Choice { model: Some(String::new()), effort: None };
                        let (status, error) = (TurnStatus::Failed, Some(format!("{e:#}")));
                        self.emit(AgentEvent::TurnEnded { status, error, next: None }).await;
                        return Ok(());
                    }
                    self.choice = choice;
                }
                let params = protocol::prompt(&self.id, &message_id, &text);
                let request = self.connection.send("session/prompt", params).await?;
                self.turn = Some(Turn {
                    id: message_id,
                    request,
                    started: false,
                    stop_by: None,
                    texts: Texts::default(),
                    added: None,
                });
            }
            AgentCommand::Add { message_id, text } => {
                if let Some(turn) = &mut self.turn
                    && turn.stop_by.is_none()
                {
                    let params = protocol::prompt(&self.id, &message_id, &text);
                    turn.added = Some((message_id, self.connection.send("session/prompt", params).await?));
                }
            }
            AgentCommand::Interrupt => {
                let Some(turn) = &mut self.turn else { return Ok(()) };
                if turn.stop_by.is_none() {
                    turn.stop_by = Some(Instant::now() + self.stop_timeout);
                    let params = json!({ "sessionId": self.id });
                    self.connection.write(json!({ "method": "session/cancel", "params": params })).await?;
                }
            }
            AgentCommand::Answer { key, decision } => {
                if let Some(msg) = self.questions.remove(&key) {
                    self.connection.write(protocol::answer(&msg["id"], &msg["params"], decision)).await?;
                    self.look.expect();
                }
            }
            AgentCommand::Shutdown => {}
        }
        Ok(())
    }

    async fn on_message(&mut self, msg: &Value) -> Result<()> {
        let ours = msg["params"]["sessionId"] == self.id.as_str();
        match (msg["method"].as_str(), msg.get("id")) {
            (Some("session/request_permission"), Some(id)) => {
                let params = &msg["params"];
                if !ours || self.turn.is_none() {
                    return self.connection.write(protocol::answer(id, params, Decision::Decline)).await;
                }
                self.started().await;
                if self.delegates && protocol::is_ours(params) {
                    return self.connection.write(protocol::answer(id, params, Decision::Accept)).await;
                }
                self.on_question(id.to_string(), msg).await;
            }
            (Some(method), Some(id)) => {
                tracing::info!("declined Antigravity's request {method}");
                self.connection.write(protocol::unsupported(id)).await?;
            }
            (Some("session/update"), None) if ours && self.turn.is_some() => {
                self.on_update(&msg["params"]["update"]).await;
            }
            // The agent then answers the first request at once, and does the rest of the work under the second.
            (None, Some(id)) if self.turn.as_ref().is_some_and(|t| t.added.is_some() && *id == t.request) => {
                self.started().await;
                let turn = self.turn.as_mut().expect("checked above");
                if let Some((message_id, request)) = turn.added.take() {
                    turn.request = request;
                    self.emit(AgentEvent::Joined { message_id }).await;
                }
            }
            // It did not take it, so the turn goes on without it.
            (None, Some(id))
                if self.turn.as_ref().and_then(|t| t.added.as_ref()).is_some_and(|a| *id == a.1) =>
            {
                self.turn.as_mut().expect("checked above").added = None;
            }
            (None, Some(id)) if self.turn.as_ref().is_some_and(|t| *id == t.request) => {
                let (status, error) = protocol::turn_result(msg);
                if status != TurnStatus::Failed {
                    self.started().await;
                }
                self.end_text().await;
                self.turn = None;
                self.questions.clear();
                self.emit(AgentEvent::TurnEnded { status, error, next: None }).await;
            }
            _ => {}
        }
        Ok(())
    }

    /// Nothing confirms a prompt as such, but whatever the agent says next is about it.
    async fn started(&mut self) {
        if let Some(turn) = &mut self.turn
            && !turn.started
        {
            turn.started = true;
            let native_id = turn.id.clone();
            self.emit(AgentEvent::TurnStarted { native_id }).await;
        }
    }

    async fn end_text(&mut self) {
        if let Some(item) = self.turn.as_mut().and_then(|t| t.texts.close()) {
            self.emit(AgentEvent::ItemCompleted(item)).await;
        }
    }

    async fn on_question(&mut self, key: String, msg: &Value) {
        let Some(item) = protocol::tool_item(&msg["params"]["toolCall"]) else { return };
        let detail = match item.kind {
            ItemKind::FileChange => format!("edit {}", item.title),
            ItemKind::Agent => format!("start a subagent: {}", item.title),
            _ => item.title,
        };
        let reason = msg["params"]["toolCall"]["rawInput"]["toolSummary"].as_str().map(str::to_owned);
        self.questions.insert(key.clone(), msg.clone());
        self.emit(AgentEvent::ApprovalRequested { key, kind: item.kind, detail, reason }).await;
    }

    async fn on_update(&mut self, u: &Value) {
        if let Some((kind, text)) = protocol::chunk(u) {
            self.started().await;
            if !self.turn.as_ref().is_some_and(|t| t.texts.continues(u, kind)) {
                self.end_text().await;
            }
            let texts = &mut self.turn.as_mut().expect("checked by the caller").texts;
            let (native_id, begins) = texts.add(u, kind, text);
            if begins {
                self.emit(AgentEvent::ItemStarted(protocol::text_item(native_id.clone(), kind, None))).await;
            }
            self.emit(AgentEvent::TextDelta { native_id, text: text.to_owned() }).await;
        } else if protocol::is_tool(u)
            && let Some(mut item) = protocol::tool_item(u)
        {
            self.started().await;
            self.end_text().await;
            let stopping = self.turn.as_ref().is_some_and(|t| t.stop_by.is_some());
            if item.status == ItemStatus::Failed && stopping {
                item.status = ItemStatus::Interrupted;
            }
            self.look.expect();
            let done = item.status != ItemStatus::InProgress;
            self.emit(if done { AgentEvent::ItemCompleted(item) } else { AgentEvent::ItemStarted(item) })
                .await;
        }
    }
}
