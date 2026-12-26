//! The only task that changes a thread. It takes requests and agent events one at a time.

use crate::agent::{AgentCommand, AgentEvent, AgentHandle, AgentItem, Found};
use crate::codex;
use crate::hub::Config;
use crate::model::*;
use crate::output::OutputFile;
use crate::process::{self, crash_point};
use crate::store::{self, Store};
use anyhow::{Result, anyhow, bail};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep_until};

const FLUSH_EVERY: Duration = Duration::from_millis(100);
const FLUSH_BYTES: usize = 32 * 1024;
/// A command needs a moment to start before it can be recorded, and may start others later.
const RECORD_AFTER: Duration = Duration::from_millis(300);
const RECORD_EVERY: Duration = Duration::from_secs(10);
/// How long an agent gets to save its history and exit after its daemon dies. Codex needs about 0.3 s.
const EXIT_GRACE: Duration = Duration::from_secs(2);
/// A prompt that was lost once is sent again. Lost twice, it may be what kills the agent.
const MAX_ATTEMPTS: i64 = 2;

pub type Reply<T> = oneshot::Sender<Result<T>>;

pub enum Request {
    Send {
        turn_id: String,
        prompt: String,
        reply: Reply<Turn>,
    },
    Answer {
        approval_id: String,
        decision: Decision,
        reply: Reply<()>,
    },
    /// Replies once the current turn and its commands have stopped.
    Stop {
        reply: Reply<()>,
    },
    Shutdown {
        done: oneshot::Sender<()>,
    },
}

enum Piece {
    Text(String),
    Output(String),
}

struct Actor {
    store: Store,
    config: Arc<Config>,
    thread: Thread,
    agent: Option<AgentHandle>,
    /// The agent has opened the thread and can take a prompt.
    ready: bool,
    turn: Option<Turn>,
    /// This turn's items, by the agent's ID.
    items: HashMap<String, Item>,
    outputs: Arc<Mutex<HashMap<String, OutputFile>>>,
    /// Open approvals, by the agent's key.
    approvals: HashMap<String, Approval>,
    /// Streamed text waiting to be written together.
    pieces: Vec<(String, Piece)>,
    piece_bytes: usize,
    flush_at: Instant,
    idle_at: Instant,
    /// When to next record what the agent has running.
    record_at: Option<Instant>,
    stopping: Vec<Reply<()>>,
    stop_requested: bool,
}

/// Runs until shut down, or until storage fails. The hub then starts a fresh one when needed.
pub async fn run(store: Store, config: Arc<Config>, thread: Thread, mut requests: mpsc::Receiver<Request>) {
    let mut actor = Actor {
        store,
        config,
        thread,
        agent: None,
        ready: false,
        turn: None,
        items: HashMap::new(),
        outputs: Arc::default(),
        approvals: HashMap::new(),
        pieces: Vec::new(),
        piece_bytes: 0,
        flush_at: Instant::now(),
        idle_at: Instant::now(),
        record_at: None,
        stopping: Vec::new(),
        stop_requested: false,
    };
    match actor.main_loop(&mut requests).await {
        Ok(done) => {
            actor.close_agent().await;
            if let Err(e) =
                actor.end_turn(TurnStatus::Interrupted, Some("the daemon was shut down".into())).await
            {
                tracing::error!("thread {}: {e:#}", actor.thread.id);
            }
            if let Some(done) = done {
                let _ = done.send(());
            }
        }
        Err(e) => {
            tracing::error!("thread {} stopped: {e:#}", actor.thread.id);
            requests.close();
            actor.close_agent().await;
        }
    }
}

impl Actor {
    async fn main_loop(
        &mut self,
        requests: &mut mpsc::Receiver<Request>,
    ) -> Result<Option<oneshot::Sender<()>>> {
        self.settle("agent-hub stopped during this turn", EXIT_GRACE).await?;
        self.next_turn().await?;
        loop {
            let has_agent = self.agent.is_some();
            let idle = has_agent && self.ready && self.turn.is_none();
            tokio::select! {
                biased;
                r = requests.recv() => match r {
                    None => return Ok(None),
                    Some(Request::Shutdown { done }) => return Ok(Some(done)),
                    Some(r) => self.on_request(r).await?,
                },
                _ = sleep_until(self.flush_at), if !self.pieces.is_empty() => self.flush().await?,
                e = next_event(&mut self.agent), if has_agent => {
                    self.on_event(e.unwrap_or(AgentEvent::Exited { error: Some("the agent's task failed".into()) })).await?;
                }
                _ = sleep_until(self.record_at.unwrap_or(self.idle_at)), if self.record_at.is_some() => {
                    self.record_processes();
                }
                _ = sleep_until(self.idle_at), if idle => self.close_agent().await,
            }
        }
    }

    /// Finds out what became of turns whose agent died, by asking a new agent for its history.
    /// See `docs/recovery.md`.
    async fn settle(&mut self, why: &str, grace: Duration) -> Result<()> {
        // First make sure nothing is still working on them.
        let gone = self.stop_leftovers(grace).await?;
        let id = self.thread.id.clone();
        for turn in self.store.read(move |db, _| store::abandoned_turns(db, &id)).await? {
            let found = codex::find_prompt(self.thread.clone(), self.config.codex.clone(), &turn.id).await;
            tracing::info!(
                "turn {}: {why}; found {}",
                turn.id,
                match &found {
                    Ok(Found::Turn { status, .. }) => status.as_str(),
                    Ok(Found::NoPrompt) => "no record of the prompt",
                    Ok(Found::NoThread) => "no record of the thread",
                    Err(_) => "no readable history",
                }
            );
            match found {
                Ok(Found::Turn { status, error, items }) => {
                    self.import(turn, status, error.or_else(|| Some(why.to_owned())), items).await?;
                }
                Ok(Found::NoPrompt) => self.lost_prompt(turn, gone, false, why).await?,
                Ok(Found::NoThread) => self.lost_prompt(turn, gone, true, why).await?,
                Err(e) => {
                    let why = format!("{why}, and its outcome is unknown: {e:#}");
                    self.finish(turn, TurnStatus::NeedsReview, Some(why)).await?;
                }
            }
        }
        Ok(())
    }

    async fn finish(&self, mut turn: Turn, status: TurnStatus, error: Option<String>) -> Result<()> {
        self.store.write(move |tx| tx.end_turn(&mut turn, status, error)).await
    }

    /// Fills in what the agent's history knows and we do not.
    async fn import(
        &self,
        mut turn: Turn,
        status: TurnStatus,
        error: Option<String>,
        items: Vec<AgentItem>,
    ) -> Result<()> {
        let dir = self.config.output_dir();
        // A finished turn needs no explanation.
        let error = error.filter(|_| status != TurnStatus::Completed);
        self.store
            .write(move |tx| {
                let old = store::items(&tx.db, &turn.id)?;
                for new in items {
                    let old = old.iter().find(|i| i.native_id == new.native_id);
                    let mut item = make_item(&turn.id, old, &new);
                    // The last words before a crash may have reached only us.
                    if let Some(old) = old
                        && old.text.starts_with(&item.text)
                    {
                        item.text = old.text.clone();
                    }
                    if let (None, Some(output)) = (&item.output_file, new.output.filter(|o| !o.is_empty())) {
                        let name = format!("{}.log", item.id);
                        let mut file = OutputFile::create(&dir.join(&name))?;
                        file.write(output.as_bytes())?;
                        file.finish()?;
                        item.output_file = Some(name);
                    }
                    tx.save_item(&turn.thread_id, &item)?;
                }
                tx.end_turn(&mut turn, status, error)
            })
            .await
    }

    /// The agent has no record of the prompt. Send it again if that is safe.
    async fn lost_prompt(&mut self, mut turn: Turn, gone: bool, no_thread: bool, why: &str) -> Result<()> {
        let why = why.to_owned();
        let forget_thread = self
            .store
            .write(move |tx| {
                let sql = "SELECT attempts, stopping,
                             EXISTS (SELECT 1 FROM item WHERE turn_id = turn.id),
                             EXISTS (SELECT 1 FROM turn o WHERE o.thread_id = turn.thread_id
                                     AND o.id <> turn.id AND o.native_id IS NOT NULL)
                           FROM turn WHERE id = ?1";
                let (attempts, stopping, has_items, has_history): (i64, bool, bool, bool) =
                    tx.db.query_row(sql, [&turn.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
                let review = |problem: &str| Some(format!("{why}, and {problem}"));
                let (status, error) = if !gone {
                    (TurnStatus::NeedsReview, review("its agent may still be running"))
                } else if has_items {
                    (TurnStatus::NeedsReview, review("the agent did some work but has no record of it"))
                } else if no_thread && has_history {
                    (TurnStatus::NeedsReview, review("the agent has lost this thread's history"))
                } else if stopping {
                    (TurnStatus::Interrupted, None)
                } else if attempts >= MAX_ATTEMPTS {
                    (TurnStatus::NeedsReview, review("the prompt was already sent twice"))
                } else {
                    turn.native_id = None;
                    turn.status = TurnStatus::Queued;
                    tx.save_turn(&turn)?;
                    if no_thread {
                        // The agent never saved the thread, so start it afresh.
                        tx.db
                            .execute("UPDATE thread SET native_id = NULL WHERE id = ?1", [&turn.thread_id])?;
                    }
                    return Ok(no_thread);
                };
                tx.end_turn(&mut turn, status, error)?;
                Ok(false)
            })
            .await?;
        if forget_thread {
            self.thread.native_id = None;
        }
        Ok(())
    }

    /// Ends what this thread's agents left running. Returns whether we know that nothing is left.
    async fn stop_leftovers(&self, grace: Duration) -> Result<bool> {
        let id = self.thread.id.clone();
        let ids = self.store.read(move |db, _| store::processes(db, &id)).await?;
        if ids.is_empty() {
            // Nothing was recorded, so there may be something we do not know of.
            return Ok(false);
        }
        let gone = process::stop_leftovers(ids.clone(), grace).await;
        if gone {
            let id = self.thread.id.clone();
            self.store.write(move |tx| store::forget_processes(&tx.db, &id, &ids)).await?;
        } else {
            tracing::warn!("thread {}: some of the agent's processes could not be stopped", self.thread.id);
        }
        Ok(gone)
    }

    /// Notes what the agent has running, in the background, so it can be stopped if the agent dies.
    fn record_processes(&mut self) {
        let busy = |i: &Item| i.kind == ItemKind::Command && i.status == ItemStatus::InProgress;
        self.record_at = self.items.values().any(busy).then(|| Instant::now() + RECORD_EVERY);
        let Some(pid) = self.agent.as_ref().and_then(|a| a.pid) else { return };
        let (store, id) = (self.store.clone(), self.thread.id.clone());
        tokio::spawn(async move {
            let ids = process::tree(pid as i32).await;
            if let Err(e) = store.write(move |tx| store::add_processes(&tx.db, &id, &ids)).await {
                tracing::warn!("could not record an agent's processes: {e:#}");
            }
        });
    }

    async fn on_request(&mut self, request: Request) -> Result<()> {
        match request {
            Request::Send { turn_id, prompt, reply } => {
                crash_point("before save");
                let turn = Turn {
                    id: turn_id,
                    thread_id: self.thread.id.clone(),
                    prompt,
                    status: TurnStatus::Queued,
                    native_id: None,
                    error: None,
                };
                let saved = self
                    .store
                    .write(move |tx| {
                        // The client picks the ID, so a repeated request finds the first one.
                        if let Some(old) = store::turn(&tx.db, &turn.id)? {
                            if old.thread_id != turn.thread_id || old.prompt != turn.prompt {
                                bail!("turn {} already exists with a different prompt", turn.id);
                            }
                            return Ok(old);
                        }
                        tx.save_turn(&turn)?;
                        Ok(turn)
                    })
                    .await;
                crash_point("queued");
                let _ = reply.send(saved);
                self.next_turn().await
            }
            Request::Answer { approval_id, decision, reply } => {
                let Some(key) =
                    self.approvals.iter().find(|(_, a)| a.id == approval_id).map(|(k, _)| k.clone())
                else {
                    let _ = reply.send(Err(anyhow!("that approval is no longer open")));
                    return Ok(());
                };
                let mut approval = self.approvals.remove(&key).expect("just found");
                approval.status = ApprovalStatus::Answered;
                approval.decision = Some(decision);
                self.save_approval(approval).await?;
                self.tell(AgentCommand::Answer { key, decision });
                let _ = reply.send(Ok(()));
                Ok(())
            }
            Request::Stop { reply } => {
                // Prompts still waiting would otherwise start as soon as this turn ends.
                let thread_id = self.thread.id.clone();
                self.store
                    .write(move |tx| {
                        for mut turn in store::queued_turns(&tx.db, &thread_id)? {
                            tx.end_turn(&mut turn, TurnStatus::Interrupted, None)?;
                        }
                        Ok(())
                    })
                    .await?;
                let Some(id) = self.turn.as_ref().map(|t| t.id.clone()) else {
                    let _ = reply.send(Ok(()));
                    return Ok(());
                };
                // Saved, so that a crash now does not lead to the prompt being sent again.
                self.store
                    .write(move |tx| Ok(tx.db.execute("UPDATE turn SET stopping = 1 WHERE id = ?1", [id])?))
                    .await?;
                self.stopping.push(reply);
                self.stop_requested = true;
                self.tell(AgentCommand::Interrupt);
                Ok(())
            }
            Request::Shutdown { .. } => unreachable!("handled by the main loop"),
        }
    }

    /// Never waits, because the agent may be waiting for us. A full queue means it is stuck,
    /// and dropping the handle ends it.
    fn tell(&mut self, command: AgentCommand) {
        if let Some(agent) = &self.agent
            && let Err(e) = agent.commands.try_send(command)
        {
            tracing::warn!("thread {}: the agent is not taking commands: {e}", self.thread.id);
        }
    }

    /// Starts the oldest waiting prompt, and first an agent if there is none.
    async fn next_turn(&mut self) -> Result<()> {
        if self.turn.is_some() {
            return Ok(());
        }
        let thread_id = self.thread.id.clone();
        let ready = self.ready;
        let next = self
            .store
            .write(move |tx| {
                let Some(mut turn) = store::queued_turns(&tx.db, &thread_id)?.into_iter().next() else {
                    return Ok(None);
                };
                // Saved before the prompt leaves, so "queued" always means "never sent".
                if ready {
                    turn.status = TurnStatus::Starting;
                    tx.save_turn(&turn)?;
                    tx.db.execute("UPDATE turn SET attempts = attempts + 1 WHERE id = ?1", [&turn.id])?;
                }
                Ok(Some(turn))
            })
            .await?;
        let Some(turn) = next else { return Ok(()) };
        if ready {
            crash_point("starting");
            self.tell(AgentCommand::StartTurn { message_id: turn.id.clone(), text: turn.prompt.clone() });
            self.turn = Some(turn);
        } else if self.agent.is_none() {
            match codex::spawn(self.thread.clone(), self.config.codex.clone()) {
                Ok(agent) => {
                    // Known before any prompt is sent, so recovery can tell when it is gone.
                    if let Some(pid) = agent.pid {
                        let (id, ids) = (self.thread.id.clone(), process::tree(pid as i32).await);
                        self.store.write(move |tx| store::add_processes(&tx.db, &id, &ids)).await?;
                    }
                    self.agent = Some(agent);
                }
                Err(e) => self.fail_queued(format!("{e:#}")).await?,
            }
        }
        Ok(())
    }

    /// An agent that will not start would fail every waiting prompt in turn, so end them all.
    async fn fail_queued(&mut self, error: String) -> Result<()> {
        let thread_id = self.thread.id.clone();
        self.store
            .write(move |tx| {
                for mut turn in store::queued_turns(&tx.db, &thread_id)? {
                    tx.end_turn(&mut turn, TurnStatus::Failed, Some(error.clone()))?;
                }
                Ok(())
            })
            .await
    }

    async fn on_event(&mut self, event: AgentEvent) -> Result<()> {
        match event {
            AgentEvent::TextDelta { native_id, text } => {
                return self.add_piece(&native_id, text.len(), Piece::Text(text)).await;
            }
            AgentEvent::CommandOutput { native_id, text } => {
                return self.add_piece(&native_id, text.len(), Piece::Output(text)).await;
            }
            _ => self.flush().await?,
        }
        match event {
            AgentEvent::TextDelta { .. } | AgentEvent::CommandOutput { .. } => unreachable!("handled above"),
            AgentEvent::ThreadReady { native_id } => {
                let (id, native) = (self.thread.id.clone(), native_id.clone());
                self.store
                    .write(move |tx| {
                        tx.db.execute("UPDATE thread SET native_id = ?2 WHERE id = ?1", [id, native])?;
                        Ok(())
                    })
                    .await?;
                self.thread.native_id = Some(native_id);
                self.ready = true;
                self.idle_at = Instant::now() + self.config.idle;
                self.next_turn().await
            }
            AgentEvent::TurnStarted { native_id } => {
                let Some(turn) = &mut self.turn else { return Ok(()) };
                turn.native_id = Some(native_id);
                turn.status = TurnStatus::Running;
                let turn = turn.clone();
                self.store.write(move |tx| tx.save_turn(&turn)).await
            }
            AgentEvent::ItemStarted(item) => {
                if item.kind == ItemKind::Command {
                    self.record_at = Some(Instant::now() + RECORD_AFTER);
                }
                self.save_item(item).await
            }
            AgentEvent::ItemCompleted(item) => self.save_item(item).await,
            AgentEvent::ApprovalRequested { key, kind, detail, reason } => {
                let Some(turn) = &self.turn else { return Ok(()) };
                let approval = Approval {
                    id: new_id(),
                    turn_id: turn.id.clone(),
                    kind,
                    detail,
                    reason,
                    status: ApprovalStatus::Open,
                    decision: None,
                };
                self.approvals.insert(key, approval.clone());
                self.save_approval(approval).await
            }
            AgentEvent::ApprovalClosed { key } => match self.approvals.remove(&key) {
                Some(mut approval) => {
                    approval.status = ApprovalStatus::Expired;
                    self.save_approval(approval).await
                }
                None => Ok(()),
            },
            AgentEvent::TurnEnded { status, error } => {
                self.end_turn(status, error).await?;
                self.idle_at = Instant::now() + self.config.idle;
                self.next_turn().await
            }
            AgentEvent::Exited { error } => {
                self.agent = None;
                let was_ready = std::mem::take(&mut self.ready);
                let error = error.unwrap_or_else(|| "the agent exited".into());
                self.record_at = None;
                if !was_ready {
                    self.stop_leftovers(Duration::ZERO).await?;
                    return self.fail_queued(error).await;
                }
                if self.stop_requested || self.turn.is_none() {
                    self.stop_leftovers(Duration::ZERO).await?;
                    self.end_turn(TurnStatus::Interrupted, Some(error)).await?;
                } else {
                    self.release_turn().await?;
                    self.settle(&error, Duration::ZERO).await?;
                    // A stop may have come in meanwhile.
                    self.clear_turn();
                }
                self.next_turn().await
            }
        }
    }

    async fn save_item(&mut self, new: AgentItem) -> Result<()> {
        let Some(turn) = &self.turn else { return Ok(()) };
        let mut item = make_item(&turn.id, self.items.get(&new.native_id), &new);
        // Output that was not streamed comes with the finished item.
        if item.output_file.is_none()
            && let Some(output) = new.output.filter(|o| !o.is_empty())
        {
            item.output_file = Some(format!("{}.log", item.id));
            self.pieces.push((item.id.clone(), Piece::Output(output)));
            self.flush().await?;
        }
        self.items.insert(new.native_id, item.clone());
        let (thread_id, outputs) = (self.thread.id.clone(), self.outputs.clone());
        self.store
            .write(move |tx| {
                if item.status != ItemStatus::InProgress
                    && let Some(file) = outputs.lock().unwrap().remove(&item.id)
                {
                    file.finish()?;
                }
                tx.save_item(&thread_id, &item)
            })
            .await
    }

    async fn save_approval(&self, approval: Approval) -> Result<()> {
        let thread_id = self.thread.id.clone();
        self.store.write(move |tx| tx.save_approval(&thread_id, &approval)).await
    }

    async fn add_piece(&mut self, native_id: &str, bytes: usize, piece: Piece) -> Result<()> {
        let Some(item) = self.items.get_mut(native_id) else { return Ok(()) };
        if matches!(piece, Piece::Output(_)) && item.output_file.is_none() {
            item.output_file = Some(format!("{}.log", item.id));
            let (thread_id, item) = (self.thread.id.clone(), item.clone());
            self.store.write(move |tx| tx.save_item(&thread_id, &item)).await?;
        }
        let id = &self.items[native_id].id;
        if self.pieces.is_empty() {
            self.flush_at = Instant::now() + FLUSH_EVERY;
        }
        match (self.pieces.last_mut(), piece) {
            (Some((last, Piece::Text(all))), Piece::Text(more)) if last == id => all.push_str(&more),
            (Some((last, Piece::Output(all))), Piece::Output(more)) if last == id => all.push_str(&more),
            (_, piece) => self.pieces.push((id.clone(), piece)),
        }
        self.piece_bytes += bytes;
        if self.piece_bytes >= FLUSH_BYTES { self.flush().await } else { Ok(()) }
    }

    async fn flush(&mut self) -> Result<()> {
        self.piece_bytes = 0;
        if self.pieces.is_empty() {
            return Ok(());
        }
        let pieces = std::mem::take(&mut self.pieces);
        let (thread_id, outputs, dir) =
            (self.thread.id.clone(), self.outputs.clone(), self.config.output_dir());
        self.store
            .write(move |tx| {
                for (item_id, piece) in pieces {
                    match piece {
                        Piece::Text(text) => tx.append_text(&thread_id, &item_id, text)?,
                        Piece::Output(text) => {
                            let mut files = outputs.lock().unwrap();
                            if !files.contains_key(&item_id) {
                                let file = OutputFile::create(&dir.join(format!("{item_id}.log")))?;
                                files.insert(item_id.clone(), file);
                            }
                            files.get_mut(&item_id).expect("just added").write(text.as_bytes())?;
                            tx.emit(&thread_id, Event::Output { item_id, text });
                        }
                    }
                }
                Ok(())
            })
            .await
    }

    /// Lets go of the current turn without deciding how it ended.
    async fn release_turn(&mut self) -> Result<Option<Turn>> {
        self.flush().await?;
        let outputs = self.outputs.clone();
        self.store
            .write(move |_| {
                for (_, file) in outputs.lock().unwrap().drain() {
                    file.finish()?;
                }
                Ok(())
            })
            .await?;
        Ok(self.turn.take())
    }

    fn clear_turn(&mut self) {
        self.items.clear();
        self.approvals.clear();
        self.stop_requested = false;
        for reply in self.stopping.drain(..) {
            let _ = reply.send(Ok(()));
        }
    }

    async fn end_turn(&mut self, status: TurnStatus, error: Option<String>) -> Result<()> {
        if let Some(turn) = self.release_turn().await? {
            self.finish(turn, status, error).await?;
        }
        self.clear_turn();
        Ok(())
    }

    /// Ends the agent and waits for it, so its commands are gone too.
    async fn close_agent(&mut self) {
        self.ready = false;
        if let Some(mut agent) = self.agent.take() {
            let _ = agent.commands.try_send(AgentCommand::Shutdown);
            drop(agent.commands);
            while let Some(event) = agent.events.recv().await {
                if matches!(event, AgentEvent::Exited { .. }) {
                    break;
                }
            }
            self.record_at = None;
            if let Err(e) = self.stop_leftovers(Duration::ZERO).await {
                tracing::warn!("thread {}: {e:#}", self.thread.id);
            }
        }
    }
}

/// Our record of an agent's item, keeping what an earlier version of it already had.
fn make_item(turn_id: &str, old: Option<&Item>, new: &AgentItem) -> Item {
    Item {
        id: old.map_or_else(new_id, |i| i.id.clone()),
        turn_id: turn_id.to_owned(),
        native_id: new.native_id.clone(),
        kind: new.kind,
        status: new.status,
        title: new.title.clone(),
        text: new.text.clone().unwrap_or_default(),
        exit_code: new.exit_code,
        output_file: old.and_then(|i| i.output_file.clone()),
    }
}

async fn next_event(agent: &mut Option<AgentHandle>) -> Option<AgentEvent> {
    match agent {
        Some(agent) => agent.events.recv().await,
        None => None,
    }
}
