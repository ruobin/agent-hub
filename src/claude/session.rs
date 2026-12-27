//! One `claude` process, serving one thread.

use super::{ClaudeConfig, history, protocol};
use crate::agent::{AgentCommand, AgentEvent, AgentHandle, AgentItem, Choice};
use crate::child::{AgentProcess, LAST_LINES, Schedule};
use crate::delegation::McpServer;
use crate::model::{Decision, ItemKind, ItemStatus, Thread, TurnStatus, new_id};
use crate::process;
use crate::store::Store;
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::future::pending;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until};

const START_TIMEOUT: Duration = Duration::from_secs(60);
/// Set for programs that Claude Code runs, which a daemon started there passes on.
const NOT_OURS: [&str; 11] = [
    "CLAUDECODE",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_STARTER_READS_FOLDER_SETTINGS",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_CHILD_NOTES_DIR",
    "CLAUDE_PID",
];

const INITIALIZE: &str = "initialize";
const INTERRUPT: &str = "interrupt";

struct Turn {
    id: String,
    /// Claude has taken up our prompt. Until then, what it says is about something else.
    started: bool,
    /// Set once a stop is asked for.
    stop_by: Option<Instant>,
    /// The message being streamed, and its text block, if that is known to the core.
    message: String,
    streaming: Option<String>,
    /// Tools that have not finished.
    tools: HashMap<String, AgentItem>,
}

impl Turn {
    fn new(id: String) -> Self {
        Self {
            id,
            started: false,
            stop_by: None,
            message: String::new(),
            streaming: None,
            tools: HashMap::new(),
        }
    }
}

struct Held {
    /// The requests that Claude has not answered yet.
    waits: Vec<String>,
    prompt: Value,
    choice: Choice,
}

struct Session {
    id: String,
    stop_timeout: Duration,
    /// The user allowed our tools by letting the thread delegate.
    delegates: bool,
    out: mpsc::Sender<String>,
    events: mpsc::Sender<AgentEvent>,
    ready: bool,
    turn: Option<Turn>,
    /// What Claude works with.
    choice: Choice,
    /// The turn's prompt, until Claude has changed to another model or effort.
    held: Option<Held>,
    /// A prompt that we sent during the turn, until Claude takes it up.
    added: Option<String>,
    /// Requests from Claude waiting for the user, by their ID.
    questions: HashMap<String, Value>,
    look: Schedule,
}

pub fn spawn(
    config: ClaudeConfig,
    store: Store,
    thread: Thread,
    has_history: bool,
    mcp: Option<McpServer>,
) -> AgentHandle {
    let (commands_tx, commands) = mpsc::channel(64);
    let (events_tx, events) = mpsc::channel(256);
    tokio::spawn(async move {
        let (error, gone) = match start(&config, &store, &thread, has_history, mcp.as_ref()).await {
            Ok((id, process)) => {
                run(
                    id,
                    Choice::of(&thread),
                    process,
                    config.stop_timeout,
                    mcp.is_some(),
                    commands,
                    &events_tx,
                )
                .await
            }
            // Nothing was asked of it yet, so nothing is running.
            Err(e) => (Some(format!("{e:#}")), true),
        };
        let _ = events_tx.send(AgentEvent::Exited { error, gone }).await;
    });
    AgentHandle { commands: commands_tx, events }
}

async fn start(
    config: &ClaudeConfig,
    store: &Store,
    thread: &Thread,
    has_history: bool,
    mcp: Option<&McpServer>,
) -> Result<(String, AgentProcess)> {
    let mut resume = false;
    if let Some(id) = thread.native_id.clone() {
        let dir = config.config_dir.clone();
        resume = tokio::task::spawn_blocking(move || history::exists(&dir, &id)).await??;
    }
    if has_history && !resume {
        bail!("Claude no longer has this thread's history, so start a new thread");
    }
    if let Some(origin) = thread.forked_from.clone().filter(|_| !resume) {
        let dir = config.config_dir.clone();
        if !tokio::task::spawn_blocking(move || history::exists(&dir, &origin.native_id)).await?? {
            bail!("Claude no longer has the conversation to copy");
        }
    }
    // Claude refuses an ID that it has seen, even if it saved no prompt under it.
    let id = thread.native_id.clone().filter(|_| resume).unwrap_or_else(new_id);
    let mut command = Command::new(&config.program);
    command.args(protocol::args(thread, mcp, &id, resume)).current_dir(&thread.cwd);
    leave_out(&mut command);
    // Otherwise Claude starts turns by itself when background work ends, and work can outlive its turn.
    command.env("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1").env("CLAUDE_CODE_DISABLE_CRON", "1");
    Ok((id, AgentProcess::start("Claude", command, store, pending()).await?))
}

/// What a Claude around us has set for itself.
pub(super) fn leave_out(command: &mut Command) {
    for name in NOT_OURS {
        command.env_remove(name);
    }
}

/// Runs until asked to shut down or until something breaks. Returns what broke, and whether
/// everything Claude had started is certainly gone.
async fn run(
    id: String,
    choice: Choice,
    mut process: AgentProcess,
    stop_timeout: Duration,
    delegates: bool,
    mut commands: mpsc::Receiver<AgentCommand>,
    events: &mpsc::Sender<AgentEvent>,
) -> (Option<String>, bool) {
    let mut session = Session {
        id,
        stop_timeout,
        delegates,
        out: process.out.clone(),
        events: events.clone(),
        ready: false,
        turn: None,
        choice,
        held: None,
        added: None,
        questions: HashMap::new(),
        look: Schedule::new(),
    };
    let result = session.serve(&mut process, &mut commands).await;
    let AgentProcess { mut child, mut lines, tracked, last_words, .. } = process;
    // Keep reading, or Claude could block on a full pipe and never exit.
    tokio::spawn(async move { while lines.recv().await.is_some() {} });
    // On SIGTERM, Claude saves its transcript and stops its commands. Closing stdin would let it carry on.
    process::terminate(&mut child).await;
    let gone = tracked.stop_rest().await;
    match result {
        Ok(()) => (None, gone),
        Err(e) => (Some(last_words.add_to(format!("{e:#}")).await), gone),
    }
}

impl Session {
    async fn serve(
        &mut self,
        process: &mut AgentProcess,
        commands: &mut mpsc::Receiver<AgentCommand>,
    ) -> Result<()> {
        self.write(protocol::control(INITIALIZE, json!({ "subtype": "initialize" }))).await?;
        let start_by = Instant::now() + START_TIMEOUT;
        let mut exited: Option<Instant> = None;
        loop {
            let stop_by = self.turn.as_ref().and_then(|t| t.stop_by);
            let busy = self.turn.is_some();
            let at = |t: Option<Instant>| sleep_until(t.unwrap_or_else(Instant::now));
            tokio::select! {
                biased;
                c = commands.recv() => match c {
                    None | Some(AgentCommand::Shutdown) => return Ok(()),
                    Some(c) => self.on_command(c).await?,
                },
                _ = at(stop_by), if stop_by.is_some() => {
                    bail!("Claude did not stop a turn in time, so it was shut down");
                }
                _ = sleep_until(start_by), if !self.ready => bail!("Claude took over 60 seconds to start"),
                _ = self.look.due(busy) => {
                    tokio::spawn(process.tracked.clone().record());
                }
                // It may have said something just before, so read that first.
                _ = process.child.wait(), if exited.is_none() => exited = Some(Instant::now() + LAST_LINES),
                _ = at(exited), if exited.is_some() => return Err(self.gone()),
                line = process.lines.recv() => {
                    let msg = line.ok_or_else(|| self.gone())??;
                    self.on_message(&msg).await?;
                }
            }
        }
    }

    fn gone(&self) -> anyhow::Error {
        anyhow!(if self.ready { "Claude exited unexpectedly" } else { "Claude exited while starting" })
    }

    async fn write(&self, msg: Value) -> Result<()> {
        self.out.send(format!("{msg}\n")).await.map_err(|_| anyhow!("Claude stopped reading"))
    }

    /// If the thread is no longer listening, its end of the commands closes and we stop anyway.
    async fn emit(&self, event: AgentEvent) {
        let _ = self.events.send(event).await;
    }

    async fn on_command(&mut self, command: AgentCommand) -> Result<()> {
        match command {
            AgentCommand::StartTurn { message_id, text, choice } => {
                let prompt = protocol::prompt(&self.id, &message_id, &text);
                if choice == self.choice {
                    self.write(prompt).await?;
                } else {
                    // Sent only once Claude agrees, or the wrong model could answer it.
                    let mut waits = vec![];
                    for (name, request) in [
                        ("model", protocol::set_model(choice.model.as_deref())),
                        ("effort", protocol::set_effort(choice.effort.as_deref())),
                    ] {
                        let id = format!("{name}-{message_id}");
                        self.write(protocol::control(&id, request)).await?;
                        waits.push(id);
                    }
                    self.held = Some(Held { waits, prompt, choice });
                }
                self.turn = Some(Turn::new(message_id));
            }
            AgentCommand::Add { message_id, text } => {
                if self.held.is_none() && self.turn.as_ref().is_some_and(|t| t.stop_by.is_none()) {
                    self.write(protocol::prompt(&self.id, &message_id, &text)).await?;
                    self.added = Some(message_id);
                }
            }
            AgentCommand::Interrupt if self.held.take().is_some() => {
                self.end_turn(TurnStatus::Interrupted, None).await;
            }
            AgentCommand::Interrupt => {
                let Some(turn) = &mut self.turn else { return Ok(()) };
                if turn.stop_by.is_none() {
                    turn.stop_by = Some(Instant::now() + self.stop_timeout);
                    let request = json!({ "subtype": "interrupt", "cancel_queued": true });
                    self.write(protocol::control(INTERRUPT, request)).await?;
                }
            }
            AgentCommand::Answer { key, decision } => {
                if let Some(request) = self.questions.remove(&key) {
                    self.write(protocol::answer(&key, &request, decision)).await?;
                    self.look.expect();
                }
            }
            AgentCommand::Shutdown => {}
        }
        Ok(())
    }

    async fn end_turn(&mut self, status: TurnStatus, error: Option<String>) {
        // What Claude did not get to during the turn, it takes as the next prompt. A stop drops it.
        let next = self.added.take().filter(|_| self.turn.as_ref().is_some_and(|t| t.stop_by.is_none()));
        self.turn = next.clone().map(Turn::new);
        self.questions.clear();
        self.emit(AgentEvent::TurnEnded { status, error, next }).await;
    }

    async fn on_message(&mut self, msg: &Value) -> Result<()> {
        match msg["type"].as_str() {
            Some("control_response") => self.on_response(&msg["response"]).await?,
            Some("control_request") => self.on_request(msg).await?,
            Some("control_cancel_request") => {
                let key = msg["request_id"].as_str().unwrap_or_default().to_owned();
                self.questions.remove(&key);
                self.emit(AgentEvent::ApprovalClosed { key }).await;
            }
            // What subagents say. Their approvals arrive as requests of our own.
            // Only the subagents that they start in turn are of interest.
            Some(kind) if msg["parent_tool_use_id"].is_string() => {
                if self.turn.as_ref().is_some_and(|t| t.started) {
                    match kind {
                        "assistant" => self.on_nested(msg).await,
                        "user" => self.on_results(&msg["message"]["content"]).await,
                        _ => {}
                    }
                }
            }
            Some("user") if msg["isReplay"] == true => {
                if self.turn.as_ref().is_some_and(|t| t.started)
                    && let Some(message_id) = self.added.take_if(|id| msg["uuid"] == id.as_str())
                {
                    self.emit(AgentEvent::Joined { message_id }).await;
                    return Ok(());
                }
                if let Some(turn) = &mut self.turn
                    && msg["uuid"] == turn.id.as_str()
                {
                    turn.started = true;
                    let native_id = turn.id.clone();
                    self.emit(AgentEvent::TurnStarted { native_id }).await;
                }
            }
            Some(kind) if self.turn.as_ref().is_some_and(|t| t.started) => match kind {
                "stream_event" => self.on_stream(&msg["event"]).await,
                "assistant" => self.on_assistant(&msg["message"]).await,
                "user" => self.on_results(&msg["message"]["content"]).await,
                "result" => {
                    let (status, error) = protocol::turn_result(msg);
                    self.end_turn(status, error).await;
                }
                _ => {}
            },
            _ => {}
        }
        Ok(())
    }

    async fn on_response(&mut self, r: &Value) -> Result<()> {
        match r["request_id"].as_str() {
            Some(INITIALIZE) => {
                if r["subtype"] != "success" {
                    bail!("Claude refused to start: {}", r["error"].as_str().unwrap_or("no reason given"));
                }
                self.ready = true;
                self.emit(AgentEvent::ThreadReady { native_id: self.id.clone() }).await;
            }
            // A prompt that was still waiting is dropped, and then no result follows.
            Some(INTERRUPT) => {
                let mut cancelled = r["response"]["cancelled"].as_array().into_iter().flatten();
                // Nothing follows for what was added either, but the turn itself still ends with a result.
                if self.turn.as_ref().is_some_and(|t| cancelled.any(|id| *id == t.id.as_str())) {
                    self.end_turn(TurnStatus::Interrupted, None).await;
                }
            }
            Some(id) => self.on_choice(id, r).await?,
            None => {}
        }
        Ok(())
    }

    /// Claude has changed to another model or effort, or cannot.
    async fn on_choice(&mut self, id: &str, r: &Value) -> Result<()> {
        let Some(held) = &mut self.held else { return Ok(()) };
        if !held.waits.iter().any(|w| w == id) {
            return Ok(());
        }
        held.waits.retain(|w| w != id);
        if r["subtype"] != "success" {
            self.held = None;
            // Half of it may have worked, so the next prompt sets both again.
            self.choice = Choice { model: Some(String::new()), effort: None };
            let why = r["error"].as_str().unwrap_or("Claude cannot change to this model");
            self.end_turn(TurnStatus::Failed, Some(why.to_owned())).await;
        } else if held.waits.is_empty()
            && let Some(held) = self.held.take()
        {
            self.choice = held.choice;
            self.write(held.prompt).await?;
        }
        Ok(())
    }

    async fn on_request(&mut self, msg: &Value) -> Result<()> {
        let (id, request) = (msg["request_id"].as_str().unwrap_or_default(), &msg["request"]);
        if request["subtype"] != "can_use_tool" || !self.turn.as_ref().is_some_and(|t| t.started) {
            tracing::info!("declined Claude's request {}", request["subtype"]);
            return self.write(protocol::refuse(id, request)).await;
        }
        if self.delegates && protocol::is_ours(request) {
            return self.write(protocol::answer(id, request, Decision::Accept)).await;
        }
        let block = json!({ "id": id, "name": request["tool_name"], "input": request["input"] });
        let item = protocol::tool_item(&block)
            .unwrap_or_else(|| protocol::text_item(id.to_owned(), ItemKind::Other, None));
        let detail = match item.kind {
            ItemKind::FileChange => format!("edit {}", item.title),
            ItemKind::Agent => format!("start a subagent: {}", item.title),
            _ if item.title.is_empty() => "use a tool".into(),
            _ => item.title,
        };
        let reason = ["decision_reason", "description"].into_iter().find_map(|k| request[k].as_str());
        let reason = reason.map(str::to_owned);
        self.questions.insert(id.to_owned(), request.clone());
        self.emit(AgentEvent::ApprovalRequested { key: id.to_owned(), kind: item.kind, detail, reason })
            .await;
        Ok(())
    }

    async fn on_stream(&mut self, event: &Value) {
        let turn = self.turn.as_mut().expect("checked by the caller");
        match event["type"].as_str() {
            Some("message_start") => {
                turn.message = event["message"]["id"].as_str().unwrap_or_default().to_owned();
            }
            Some("content_block_start") => turn.streaming = None,
            Some("content_block_delta") => {
                let delta = &event["delta"];
                let (kind, text) = match delta["type"].as_str() {
                    Some("text_delta") => (ItemKind::Message, &delta["text"]),
                    Some("thinking_delta") => (ItemKind::Reasoning, &delta["thinking"]),
                    _ => return,
                };
                let Some(text) = text.as_str().filter(|t| !t.is_empty()) else { return };
                let id = protocol::text_id(&turn.message, event["index"].as_u64().unwrap_or(0));
                if turn.streaming.as_ref() != Some(&id) {
                    turn.streaming = Some(id.clone());
                    self.emit(AgentEvent::ItemStarted(protocol::text_item(id.clone(), kind, None))).await;
                }
                self.emit(AgentEvent::TextDelta { native_id: id, text: text.to_owned() }).await;
            }
            _ => {}
        }
    }

    /// One finished block, or several if nothing was streamed.
    async fn on_assistant(&mut self, message: &Value) {
        let turn = self.turn.as_mut().expect("checked by the caller");
        let mut events = vec![];
        let mut tool = false;
        for (i, block) in message["content"].as_array().into_iter().flatten().enumerate() {
            let (kind, key) = match block["type"].as_str() {
                Some("text") => (ItemKind::Message, "text"),
                Some("thinking") => (ItemKind::Reasoning, "thinking"),
                Some("tool_use") => {
                    if let Some(item) = protocol::tool_item(block) {
                        tool = true;
                        turn.tools.insert(item.native_id.clone(), item.clone());
                        events.push(AgentEvent::ItemStarted(item));
                    }
                    continue;
                }
                _ => continue,
            };
            let text = block[key].as_str().unwrap_or_default();
            if !text.is_empty() {
                let message = message["id"].as_str().unwrap_or_default();
                let id = turn.streaming.take().unwrap_or_else(|| protocol::text_id(message, i as u64));
                events.push(AgentEvent::ItemCompleted(protocol::text_item(id, kind, Some(text.into()))));
            }
        }
        for event in events {
            self.emit(event).await;
        }
        if tool {
            self.look.expect();
        }
    }

    async fn on_nested(&mut self, msg: &Value) {
        let turn = self.turn.as_mut().expect("checked by the caller");
        let blocks = msg["message"]["content"].as_array().into_iter().flatten();
        let mut started = vec![];
        for mut item in blocks.filter(|b| b["type"] == "tool_use").filter_map(protocol::tool_item) {
            if item.kind == ItemKind::Agent {
                item.parent = msg["parent_tool_use_id"].as_str().map(str::to_owned);
                turn.tools.insert(item.native_id.clone(), item.clone());
                started.push(item);
            }
        }
        for item in started {
            self.emit(AgentEvent::ItemStarted(item)).await;
        }
    }

    async fn on_results(&mut self, content: &Value) {
        let turn = self.turn.as_mut().expect("checked by the caller");
        let mut done = vec![];
        for block in content.as_array().into_iter().flatten() {
            let id = block["tool_use_id"].as_str().unwrap_or_default();
            if let Some(mut item) = turn.tools.remove(id) {
                protocol::finish_tool(&mut item, block);
                if item.status == ItemStatus::Failed && turn.stop_by.is_some() {
                    item.status = ItemStatus::Interrupted;
                }
                done.push(item);
            }
        }
        for item in done {
            self.emit(AgentEvent::ItemCompleted(item)).await;
        }
    }
}
