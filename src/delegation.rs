//! One agent giving work to another. See `docs/delegation.md`.

use crate::hub::Hub;
use crate::model::*;
use crate::store;
use crate::worktree;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::{Instant, timeout_at};

/// Each task uses the user's plan, so one turn cannot go on starting them.
const MAX_PER_TURN: u32 = 10;
pub const MAX_WAIT: u64 = 600;
/// Antigravity gives up on a tool after 3 minutes.
const ANTIGRAVITY_WAIT: u64 = 150;
/// Most of an answer is worth reading, but one agent should not flood another.
const MAX_TEXT: usize = 20_000;

/// The MCP server that an agent gets, which is this program again.
#[derive(Clone, Debug)]
pub struct McpServer {
    pub command: String,
    pub args: Vec<String>,
}

pub const SERVER_NAME: &str = "agent-hub";
pub const TOOLS: [&str; 3] = ["delegate_task", "thread_wait", "thread_read"];

#[derive(Deserialize)]
pub struct Task {
    agent: Provider,
    task: String,
    model: Option<String>,
    access: Option<Access>,
    share_folder: Option<bool>,
}

fn rank(access: Access) -> u8 {
    match access {
        Access::ReadOnly => 0,
        Access::Workspace => 1,
        Access::Full => 2,
    }
}

/// The end of a long text, which is where an answer's conclusion is.
fn tail(text: &str) -> String {
    let count = text.chars().count();
    if count <= MAX_TEXT {
        return text.to_owned();
    }
    let end: String = text.chars().skip(count - MAX_TEXT).collect();
    format!("[the first {} characters were left out]\n{end}", count - MAX_TEXT)
}

async fn brief(child: &store::Child) -> Value {
    let turn = child.turn.as_ref();
    let status = match turn {
        _ if child.open_approvals > 0 => "waiting for the user's approval",
        Some(turn) => turn.status.as_str(),
        None => "not started",
    };
    let mut v = json!({ "thread_id": child.thread.id, "agent": child.thread.provider, "status": status });
    if turn.is_some_and(|t| t.status.is_over()) {
        let last = child.items.iter().rev().find(|i| i.kind == ItemKind::Message);
        v["answer"] = json!(last.map(|i| tail(&i.text)));
    }
    if let Some(e) = turn.and_then(|t| t.error.as_ref()) {
        v["error"] = json!(e);
    }
    if let Some(w) = &child.thread.worktree {
        v["branch"] = json!(w.branch);
        v["folder"] = json!(child.thread.cwd);
        // It may have switched branches, whatever we told it.
        if is_over(child)
            && let Ok((branch, uncommitted)) = worktree::state(Path::new(&w.path)).await
        {
            v["branch"] = json!(branch);
            v["uncommitted_files"] = json!(uncommitted);
        }
    }
    v
}

fn is_over(child: &store::Child) -> bool {
    child.turn.as_ref().is_none_or(|t| t.status.is_over())
}

impl Hub {
    pub async fn delegate(self: &Arc<Self>, parent: String, task: Task) -> Result<Value> {
        // The caller may leave, but a half-started task must not be left behind.
        let hub = self.clone();
        tokio::spawn(async move { hub.start_task(parent, task).await }).await?
    }

    async fn start_task(self: Arc<Self>, parent: String, task: Task) -> Result<Value> {
        if task.task.trim().is_empty() {
            bail!("the task is empty");
        }
        // Held to the end, so that tasks started together are counted, and a stop finds this one.
        let _one_at_a_time = self.delegating.lock().await;
        let id = parent.clone();
        let (parent, turn, running, started) = self
            .store
            .read(move |db, _| {
                let parent = store::thread(db, &id)?.context("no such thread")?;
                let turn = store::current_turn(db, &id)?;
                let started = turn.as_ref().map(|t| store::count_delegated(db, t)).transpose()?;
                Ok((parent, turn, store::running_delegated(db)?, started.unwrap_or(0)))
            })
            .await?;
        if !parent.delegate || parent.parent_turn.is_some() {
            bail!("this thread may not delegate");
        }
        let turn = turn.context("this thread has no turn running")?;
        if running >= self.config.max_delegated {
            bail!("{running} delegated tasks are running, which is the limit. Wait for one to finish");
        }
        if started >= MAX_PER_TURN {
            bail!("this turn has already started {started} tasks, which is the limit");
        }
        let wanted = task.access.unwrap_or(parent.access);
        let access = if rank(wanted) > rank(parent.access) { parent.access } else { wanted };
        let share = task.share_folder.unwrap_or(access == Access::ReadOnly);
        let thread = Thread {
            id: new_id(),
            provider: task.agent,
            cwd: parent.cwd.clone(),
            model: task.model,
            effort: None,
            access,
            native_id: None,
            worktree: None,
            delegate: false,
            parent_turn: Some(turn),
            forked_from: None,
            title: Some(title(&task.task)),
        };
        let mut prompt = format!(
            "Another agent gave you this task. It sees only your last message, so put your whole answer there.\n\n{}",
            task.task
        );
        let mut note = "It works in your folder.";
        let thread = if share {
            self.new_thread(thread).await?
        } else {
            prompt += "\n\nYou already have a Git worktree and a branch of your own: the current folder. Work \
                       only there, even if the task names another folder. If you change files, commit them to \
                       the current branch when you are done. Do not make another branch, merge or push.";
            note = "It works on a branch of its own, made from your last commit. It does not see your \
                    uncommitted changes. If it leaves changes uncommitted, they are in its folder.";
            let made = self.new_thread_in_worktree(thread, None).await;
            made.context("cannot make a worktree; set share_folder to let it work in your folder")?
        };
        let (id, child, text) = (parent.id, thread.clone(), task.task);
        // Before the prompt, so that whoever watches the parent hears of the child's first approval.
        self.store
            .write(move |tx| {
                tx.emit(&id, Event::Delegated { thread: child, task: text });
                Ok(())
            })
            .await?;
        self.send(&thread.id, new_id(), prompt, false).await?;
        let mut reply = json!({ "thread_id": thread.id, "access": access, "note": note });
        if let Some(w) = &thread.worktree {
            reply["branch"] = json!(w.branch);
            reply["folder"] = json!(thread.cwd);
        }
        Ok(reply)
    }

    /// The parent's delegated threads: those named, or else those of its current turn.
    async fn children(&self, parent: &str, ids: Option<Vec<String>>) -> Result<Vec<store::Child>> {
        let parent = parent.to_owned();
        self.store
            .read(move |db, _| {
                let Some(ids) = ids else {
                    let turn =
                        store::current_turn(db, &parent)?.context("this thread has no turn running")?;
                    return store::children(db, &parent, Some(&turn));
                };
                let mut all = store::children(db, &parent, None)?;
                for id in &ids {
                    if !all.iter().any(|c| c.thread.id == *id) {
                        bail!("you have not delegated to a thread {id}");
                    }
                }
                all.retain(|c| ids.contains(&c.thread.id));
                Ok(all)
            })
            .await
    }

    /// Waits until all of them are done, or `seconds` have passed. Returns how they stand.
    pub async fn wait_for_children(
        &self,
        parent: &str,
        ids: Option<Vec<String>>,
        seconds: u64,
    ) -> Result<Value> {
        let id = parent.to_owned();
        let thread = self.store.read(move |db, _| store::thread(db, &id)).await?.context("no such thread")?;
        let longest = if thread.provider == Provider::Antigravity { ANTIGRAVITY_WAIT } else { MAX_WAIT };
        let end = Instant::now() + Duration::from_secs(seconds.min(longest));
        let mut events = self.store.subscribe();
        loop {
            let children = self.children(parent, ids.clone()).await?;
            let done = children.iter().all(is_over);
            if done || Instant::now() >= end {
                let threads = futures_util::future::join_all(children.iter().map(brief)).await;
                return Ok(json!({ "all_done": done, "threads": threads }));
            }
            // Look again whenever one of them ends.
            loop {
                match timeout_at(end, events.recv()).await {
                    Ok(Ok(e)) => {
                        let ended = matches!(&e.event, Event::Turn { turn } if turn.status.is_over());
                        if ended && children.iter().any(|c| c.thread.id == e.thread_id) {
                            break;
                        }
                    }
                    Ok(Err(RecvError::Lagged(_))) | Err(_) => break,
                    Ok(Err(RecvError::Closed)) => bail!("the daemon is stopping"),
                }
            }
        }
    }

    /// What a delegated thread has done so far.
    pub async fn read_child(&self, parent: &str, id: String) -> Result<Value> {
        let children = self.children(parent, Some(vec![id])).await?;
        let child = children.first().context("no such thread")?;
        let steps: Vec<_> = child
            .items
            .iter()
            .filter(|i| i.kind != ItemKind::Reasoning)
            .map(|i| match i.kind {
                ItemKind::Message => i.text.clone(),
                ItemKind::Prompt => format!("[the user added] {}", i.text),
                kind => format!("[{} {}] {}", kind.as_str(), i.status.as_str(), i.title),
            })
            .collect();
        let mut v = brief(child).await;
        v.as_object_mut().expect("an object").remove("answer");
        v["steps"] = json!(tail(&steps.join("\n\n")));
        Ok(v)
    }

    /// Stops what a thread has delegated. Call this once the thread itself has stopped.
    pub(crate) async fn stop_children(&self, parent: &str) -> Result<()> {
        // A task being started counts too, so let it finish starting.
        let _one_at_a_time = self.delegating.lock().await;
        let id = parent.to_owned();
        let children = self.store.read(move |db, _| store::children(db, &id, None)).await?;
        let running = children.iter().filter(|c| !is_over(c));
        for done in futures_util::future::join_all(running.map(|c| self.stop_one(&c.thread.id))).await {
            done?;
        }
        Ok(())
    }
}

/// The server for a thread, if it may delegate.
pub fn server(thread: &Thread, program: &Path, home: &Path) -> Option<McpServer> {
    let text = |p: &Path| p.to_string_lossy().into_owned();
    thread.delegate.then(|| McpServer {
        command: text(program),
        args: vec!["mcp".into(), thread.id.clone(), text(home)],
    })
}
