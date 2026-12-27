//! The only task that changes a thread. It takes requests and agent events one at a time.

use crate::agent::{AgentCommand, AgentEvent, AgentHandle, AgentItem, Choice, Found};
use crate::hub::Config;
use crate::model::*;
use crate::output::{OutputFile, Outputs};
use crate::process::crash_point;
use crate::providers::Providers;
use crate::store::{self, Store, Tx};
use crate::worktree;
use anyhow::{Result, anyhow, bail};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep_until};

const FLUSH_EVERY: Duration = Duration::from_millis(100);
const FLUSH_BYTES: usize = 32 * 1024;
/// A prompt that was lost once is sent again. Lost twice, it may be what kills the agent.
const MAX_ATTEMPTS: i64 = 2;
/// Codex may die while opening a thread because of another thread, so try again once.
const MAX_STARTS: u32 = 2;

const DELEGATED_IDLE: Duration = Duration::from_secs(5);

pub type Reply<T> = oneshot::Sender<Result<T>>;

pub enum Request {
    Send {
        turn_id: String,
        prompt: String,
        /// Bring it into the turn that runs, if there is one, instead of waiting for its end.
        now: bool,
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
    RemoveWorktree {
        ignored: bool,
        reply: Reply<Worktree>,
    },
    /// Closes the agent, which would not see what happens to its session elsewhere.
    Rest {
        /// To use from now on.
        model: Option<String>,
        reply: Reply<()>,
    },
    /// From the next prompt on.
    Choose {
        choice: Choice,
        reply: Reply<Thread>,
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
    providers: Arc<Providers>,
    thread: Thread,
    agent: Option<AgentHandle>,
    /// The agent has opened the thread and can take a prompt.
    ready: bool,
    /// Attempts since an agent last opened the thread.
    starts: u32,
    turn: Option<Turn>,
    /// This turn's items, by the agent's ID.
    items: HashMap<String, Item>,
    /// What the user added to this turn and the agent has not taken up, in order.
    added: VecDeque<Item>,
    /// The agent has the first of them.
    adding: bool,
    /// Shared by all threads.
    outputs: Outputs,
    /// Open approvals, by the agent's key.
    approvals: HashMap<String, Approval>,
    /// Streamed text waiting to be written together.
    pieces: Vec<(String, Piece)>,
    piece_bytes: usize,
    flush_at: Instant,
    idle_at: Instant,
    stopping: Vec<Reply<()>>,
    stop_requested: bool,
}

/// Runs until shut down, or until storage fails. The hub then starts a fresh one when needed.
pub async fn run(
    store: Store,
    config: Arc<Config>,
    providers: Arc<Providers>,
    outputs: Outputs,
    thread: Thread,
    mut requests: mpsc::Receiver<Request>,
) {
    let mut actor = Actor {
        store,
        config,
        providers,
        thread,
        agent: None,
        ready: false,
        starts: 0,
        turn: None,
        items: HashMap::new(),
        added: VecDeque::new(),
        adding: false,
        outputs,
        approvals: HashMap::new(),
        pieces: Vec::new(),
        piece_bytes: 0,
        flush_at: Instant::now(),
        idle_at: Instant::now(),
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
            for item in actor.items.values() {
                actor.outputs.lock().unwrap().remove(&item.id);
            }
            actor.close_agent().await;
        }
    }
}

impl Actor {
    async fn main_loop(
        &mut self,
        requests: &mut mpsc::Receiver<Request>,
    ) -> Result<Option<oneshot::Sender<()>>> {
        let gone = self.providers.leftovers_gone().await;
        self.settle("agent-hub stopped during this turn", gone).await?;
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
                    self.on_event(e.unwrap_or(AgentEvent::Exited { error: Some("the agent's task failed".into()), gone: false })).await?;
                }
                _ = sleep_until(self.idle_at), if idle => self.close_agent().await,
            }
        }
    }

    /// Finds out what became of turns whose agent died, from the agent's own history.
    /// `gone` says whether everything the old one started has certainly ended. See `docs/recovery.md`.
    async fn settle(&mut self, why: &str, gone: bool) -> Result<()> {
        let id = self.thread.id.clone();
        for turn in self.store.read(move |db, _| store::abandoned_turns(db, &id)).await? {
            let found = self.providers.find_prompt(&self.thread, &turn.id).await;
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
                save_history(tx, &turn, items, &dir)?;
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

    async fn on_request(&mut self, request: Request) -> Result<()> {
        match request {
            Request::Send { turn_id, prompt, now: true, reply }
                if self.turn.is_some() && !self.stop_requested =>
            {
                self.add(turn_id, prompt, reply).await
            }
            Request::Send { turn_id, prompt, reply, .. } => {
                crash_point("before save");
                if !std::path::Path::new(&self.thread.cwd).is_dir() {
                    let mut why = format!("the thread's folder is gone: {}", self.thread.cwd);
                    if let Some(w) = &self.thread.worktree {
                        why = format!("{why}. Its commits are on branch {}", w.branch);
                    }
                    let _ = reply.send(Err(anyhow!(why)));
                    return Ok(());
                }
                let turn = Turn {
                    id: turn_id,
                    thread_id: self.thread.id.clone(),
                    prompt,
                    status: TurnStatus::Queued,
                    native_id: None,
                    error: None,
                    created_at: now(),
                    ended_at: None,
                };
                let saved = self
                    .store
                    .write(move |tx| {
                        if let Some(old) = sent_before(tx, &turn.id, &turn.thread_id, &turn.prompt)? {
                            return Ok(old);
                        }
                        tx.save_turn(&turn)?;
                        tx.set_archived(&turn.thread_id, false)?;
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
            Request::RemoveWorktree { ignored, reply } => {
                let _ = reply.send(self.remove_worktree(ignored).await);
                Ok(())
            }
            Request::Rest { model, reply } => {
                if self.turn.is_some() {
                    let _ = reply.send(Err(anyhow!("the thread is working; stop it first")));
                    return Ok(());
                }
                self.close_agent().await;
                if let Some(model) = model {
                    self.thread.model = Some(model.clone());
                    let (id, effort) = (self.thread.id.clone(), self.thread.effort.clone());
                    self.store.write(move |tx| tx.set_model(&id, Some(&model), effort.as_deref())).await?;
                }
                let _ = reply.send(Ok(()));
                Ok(())
            }
            Request::Choose { choice, reply } => {
                let (id, new) = (self.thread.id.clone(), choice.clone());
                self.store
                    .write(move |tx| tx.set_model(&id, new.model.as_deref(), new.effort.as_deref()))
                    .await?;
                (self.thread.model, self.thread.effort) = (choice.model, choice.effort);
                let _ = reply.send(Ok(self.thread.clone()));
                Ok(())
            }
            Request::Shutdown { .. } => unreachable!("handled by the main loop"),
        }
    }

    /// The caller's requests wait meanwhile, so no prompt can start in a folder that is going away.
    async fn remove_worktree(&mut self, ignored: bool) -> Result<Worktree> {
        let Some(w) = self.thread.worktree.clone() else { bail!("this thread has no worktree of its own") };
        let (id, path) = (self.thread.id.clone(), w.path.clone());
        if self.turn.is_some()
            || !self.store.read(move |db, _| store::queued_turns(db, &id)).await?.is_empty()
        {
            bail!("the thread is working; stop it first");
        }
        let id = self.thread.id.clone();
        if let Some(other) = self.store.read(move |db, _| store::busy_in(db, &path, &id)).await? {
            bail!("thread {} is working in this folder; stop it first", &other[..8]);
        }
        // The agent may still have something running there.
        self.close_agent().await;
        worktree::remove(&w, ignored).await?;
        Ok(w)
    }

    /// Delegated work is rarely picked up again, so do not hold on to its agent.
    fn idle(&self) -> Duration {
        let idle = self.config.idle;
        if self.thread.parent_turn.is_some() { idle.min(DELEGATED_IDLE) } else { idle }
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
                let has_history = store::has_history(&tx.db, &thread_id)?;
                Ok(Some((turn, has_history)))
            })
            .await?;
        let Some((turn, has_history)) = next else { return Ok(()) };
        if ready {
            crash_point("starting");
            let mut text = turn.prompt.clone();
            if let Some(origin) = self.thread.forked_from.as_ref().filter(|_| !has_history) {
                text = format!("{}\n\n{text}", about_the_copy(origin, &self.thread));
            }
            let choice = Choice::of(&self.thread);
            self.tell(AgentCommand::StartTurn { message_id: turn.id.clone(), text, choice });
            self.turn = Some(turn);
        } else if self.agent.is_none() {
            self.starts += 1;
            self.agent = Some(self.providers.spawn(self.thread.clone(), has_history));
        }
        Ok(())
    }

    /// Saves what the user wants to add to the turn that runs, and passes it on.
    async fn add(&mut self, id: String, prompt: String, reply: Reply<Turn>) -> Result<()> {
        let turn = self.turn.clone().expect("checked by the caller");
        let item = Item {
            native_id: id.clone(),
            id,
            turn_id: turn.id.clone(),
            kind: ItemKind::Prompt,
            status: ItemStatus::InProgress,
            title: String::new(),
            text: prompt,
            exit_code: None,
            output_file: None,
            parent: None,
            started_at: Some(now()),
            ended_at: None,
        };
        let new = item.clone();
        let saved = self
            .store
            .write(move |tx| {
                if let Some(old) = sent_before(tx, &new.id, &turn.thread_id, &new.text)? {
                    return Ok((old, false));
                }
                tx.save_item(&turn.thread_id, &new)?;
                Ok((turn, true))
            })
            .await;
        if matches!(saved, Ok((_, true))) {
            self.added.push_back(item);
        }
        let _ = reply.send(saved.map(|(turn, _)| turn));
        self.pass_on();
        Ok(())
    }

    /// One at a time, so that it is always clear which one the agent has. A turn must have started first.
    fn pass_on(&mut self) {
        let running = self.turn.as_ref().is_some_and(|t| t.status == TurnStatus::Running);
        if let Some(item) = self.added.front()
            && running
            && !self.adding
            && !self.stop_requested
        {
            let (message_id, text) = (item.id.clone(), item.text.clone());
            self.adding = true;
            self.tell(AgentCommand::Add { message_id, text });
        }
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
                self.starts = 0;
                self.idle_at = Instant::now() + self.idle();
                self.next_turn().await
            }
            AgentEvent::TurnStarted { native_id } => {
                let Some(turn) = &mut self.turn else { return Ok(()) };
                turn.native_id = Some(native_id);
                turn.status = TurnStatus::Running;
                let turn = turn.clone();
                self.store.write(move |tx| tx.save_turn(&turn)).await?;
                self.pass_on();
                Ok(())
            }
            AgentEvent::Joined { message_id } => {
                let Some(mut item) = self.added.pop_front_if(|i| i.id == message_id) else { return Ok(()) };
                item.status = ItemStatus::Completed;
                item.ended_at = Some(now());
                let thread_id = self.thread.id.clone();
                self.store.write(move |tx| tx.save_item(&thread_id, &item)).await?;
                self.adding = false;
                self.pass_on();
                Ok(())
            }
            AgentEvent::ItemStarted(item) | AgentEvent::ItemCompleted(item) => self.save_item(item).await,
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
            AgentEvent::TurnEnded { status, error, next } => {
                self.agent_ended_turn(status, error, next).await?;
                self.idle_at = Instant::now() + self.idle();
                self.next_turn().await
            }
            AgentEvent::Exited { error, gone } => {
                self.agent = None;
                let was_ready = std::mem::take(&mut self.ready);
                let error = error.unwrap_or_else(|| "the agent exited".into());
                if !was_ready {
                    if self.starts < MAX_STARTS {
                        return self.next_turn().await;
                    }
                    self.starts = 0;
                    return self.fail_queued(error).await;
                }
                if self.stop_requested || self.turn.is_none() {
                    self.end_turn(TurnStatus::Interrupted, Some(error)).await?;
                } else {
                    self.release_turn().await?;
                    self.settle(&error, gone).await?;
                    // A stop may have come in meanwhile.
                    self.clear_turn();
                }
                self.next_turn().await
            }
        }
    }

    async fn save_item(&mut self, new: AgentItem) -> Result<()> {
        let Some(turn) = &self.turn else { return Ok(()) };
        let mut item = make_item(&turn.id, self.items.get(&new.native_id), &new, Some(now()));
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
            .stream(move |stream| {
                for (item_id, piece) in pieces {
                    match piece {
                        Piece::Text(text) => stream.text(&thread_id, item_id, text),
                        Piece::Output(text) => {
                            let mut files = outputs.lock().unwrap();
                            if !files.contains_key(&item_id) {
                                let file = OutputFile::create(&dir.join(format!("{item_id}.log")))?;
                                files.insert(item_id.clone(), file);
                            }
                            files.get_mut(&item_id).expect("just added").write(text.as_bytes())?;
                            stream.emit(&thread_id, Event::Output { item_id, text });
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
        let ids: Vec<_> = self.items.values().map(|i| i.id.clone()).collect();
        self.store
            .write(move |_| {
                let mut outputs = outputs.lock().unwrap();
                for file in ids.iter().filter_map(|id| outputs.remove(id)) {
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
        self.added.clear();
        self.adding = false;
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

    /// What the agent did not take up becomes prompts of their own, unless the user stopped it all.
    /// It may have gone on with the first of them already, which is then `next`.
    async fn agent_ended_turn(
        &mut self,
        status: TurnStatus,
        error: Option<String>,
        next: Option<String>,
    ) -> Result<()> {
        let Some(mut turn) = self.release_turn().await? else {
            self.clear_turn();
            return Ok(());
        };
        let stopped = self.stop_requested;
        let mut added = std::mem::take(&mut self.added);
        added.retain(|i| !stopped || next.as_ref() == Some(&i.id));
        let next = self
            .store
            .write(move |tx| {
                tx.end_turn(&mut turn, status, error)?;
                let mut current = None;
                for item in added {
                    let sent = next.as_ref() == Some(&item.id);
                    let new = Turn {
                        id: item.id,
                        thread_id: turn.thread_id.clone(),
                        prompt: item.text,
                        status: if sent { TurnStatus::Starting } else { TurnStatus::Queued },
                        native_id: None,
                        error: None,
                        created_at: now(),
                        ended_at: None,
                    };
                    tx.save_turn(&new)?;
                    if sent {
                        let sql = "UPDATE turn SET attempts = 1, stopping = ?2 WHERE id = ?1";
                        tx.db.execute(sql, (&new.id, stopped))?;
                        current = Some(new);
                    }
                }
                Ok(current)
            })
            .await?;
        if next.is_some() {
            // A stop that came in meanwhile is about this one now.
            self.items.clear();
            self.approvals.clear();
            self.adding = false;
            self.turn = next;
        } else {
            self.clear_turn();
        }
        Ok(())
    }

    /// Closes the thread at the agent and waits for that, so its commands are gone too.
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
        }
    }
}

/// What a copied agent must know, or it would carry on with the work of the first one.
fn about_the_copy(origin: &Origin, thread: &Thread) -> String {
    let place = match &thread.worktree {
        Some(_) => format!(
            "You have a folder of your own, {}, made from the last commit. Changes that were not committed are \
             not in it. Work only there, and not in {}.",
            thread.cwd, origin.cwd
        ),
        None => {
            "You both work in the same folder, so do not touch what the other one may be changing.".into()
        }
    };
    format!(
        "[A note from agent-hub: you are a copy of the agent in this conversation. The other one goes on with what \
         it was doing, so leave that to it and do only what is asked below. {place}]"
    )
}

/// The client picks a prompt's ID, so a repeated request finds the first one, also if that was added to a turn.
fn sent_before(tx: &Tx, id: &str, thread_id: &str, prompt: &str) -> Result<Option<Turn>> {
    let (turn, text) = match store::turn(&tx.db, id)? {
        Some(turn) => (turn.clone(), turn.prompt),
        None => match store::added_to(&tx.db, id)? {
            Some((turn, text)) => (turn, text),
            None => return Ok(None),
        },
    };
    if turn.thread_id != thread_id || text != prompt {
        bail!("turn {id} already exists with a different prompt");
    }
    Ok(Some(turn))
}

/// Saves what an agent's history has of a turn, keeping what only we have.
pub(crate) fn save_history(tx: &mut Tx, turn: &Turn, items: Vec<AgentItem>, dir: &Path) -> Result<()> {
    let old = store::items(&tx.db, &turn.id)?;
    let mut seen = HashMap::new();
    for mut new in items {
        // An ID is only sure to be unique in what we follow live.
        let times = seen.entry(new.native_id.clone()).or_insert(0);
        *times += 1;
        if *times > 1 {
            new.native_id = format!("{}#{times}", new.native_id);
        }
        let old = old.iter().find(|i| i.native_id == new.native_id);
        let mut item = make_item(&turn.id, old, &new, None);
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
    Ok(())
}

/// Our record of an agent's item, keeping what an earlier version of it already had.
fn make_item(turn_id: &str, old: Option<&Item>, new: &AgentItem, at: Option<i64>) -> Item {
    let over = new.status != ItemStatus::InProgress;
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
        parent: new.parent.clone(),
        started_at: old.map_or(at, |i| i.started_at),
        ended_at: old.and_then(|i| i.ended_at).or(at).filter(|_| over),
    }
}

async fn next_event(agent: &mut Option<AgentHandle>) -> Option<AgentEvent> {
    match agent {
        Some(agent) => agent.events.recv().await,
        None => None,
    }
}
