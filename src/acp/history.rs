//! What Antigravity remembers of a prompt. Only Antigravity can tell, so this starts one for a moment.

use super::AcpConfig;
use super::connection::Connection;
use super::protocol::{self, Texts};
use crate::agent::{AgentItem, Found, PastSession, PastTurn};
use crate::model::{Access, ItemStatus, Provider, Session, Thread, TurnStatus, new_id, now, seconds, title};
use crate::store::Store;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

pub const NO_SESSION: i64 = -32002;

/// Collects one turn from a replayed history.
struct Replay<'a> {
    turn: &'a str,
    found: bool,
    /// The last thing said was part of our prompt, or came after it.
    reading: bool,
    texts: Texts,
    items: Vec<AgentItem>,
}

impl Replay<'_> {
    fn end_text(&mut self) {
        self.items.extend(self.texts.close());
    }

    fn add(&mut self, u: &Value) {
        if u["sessionUpdate"] == "user_message_chunk" {
            self.end_text();
            // The mark is the last part of a prompt, so any other part begins the next one.
            self.reading = protocol::is_mark(u["content"]["text"].as_str().unwrap_or_default(), self.turn);
            self.found |= self.reading;
        } else if !self.reading {
        } else if let Some((kind, text)) = protocol::chunk(u) {
            if !self.texts.continues(u, kind) {
                self.end_text();
            }
            self.texts.add(u, kind, text);
        } else if protocol::is_tool(u)
            && let Some(mut item) = protocol::tool_item(u)
        {
            self.end_text();
            settle(&mut item);
            match self.items.iter_mut().find(|i| i.native_id == item.native_id) {
                Some(old) => *old = item,
                None => self.items.push(item),
            }
        }
    }
}

/// Cut off, or stopped, which it reports as a failure without an exit code.
fn settle(item: &mut AgentItem) {
    let cut_off = item.status == ItemStatus::Failed && item.output.is_some() && item.exit_code.is_none();
    if item.status == ItemStatus::InProgress || cut_off {
        item.status = ItemStatus::Interrupted;
    }
}

const MAX_SESSIONS: usize = 5000;

/// A connection that belongs to no thread of ours.
async fn visit(config: &AcpConfig, store: &Store, cwd: &str) -> Result<Connection> {
    let thread = Thread {
        id: new_id(),
        provider: Provider::Antigravity,
        cwd: cwd.to_owned(),
        model: None,
        effort: None,
        // Read-only threads have a history of their own.
        access: Access::Workspace,
        native_id: None,
        worktree: None,
        delegate: false,
        parent_turn: None,
        forked_from: None,
        title: None,
    };
    Connection::open(config, store, &thread).await
}

/// The sessions of one folder. To list all of them took over 40 seconds with 9,000.
pub async fn sessions(config: &AcpConfig, store: &Store, folder: &str) -> Result<Vec<Session>> {
    let mut c = visit(config, store, folder).await?;
    let found = list(&mut c, folder).await;
    c.close(None).await;
    found
}

async fn list(c: &mut Connection, folder: &str) -> Result<Vec<Session>> {
    c.initialize().await?;
    let (mut all, mut query) = (Vec::new(), json!({ "cwd": folder }));
    loop {
        let mut page = c.must("session/list", query.clone()).await?;
        let sessions = page["sessions"].as_array().context("Antigravity sent no list of sessions")?;
        all.extend(sessions.iter().filter_map(|s| {
            let updated_at = s["updatedAt"].as_str().and_then(seconds).unwrap_or_default();
            Some(Session {
                id: s["sessionId"].as_str()?.to_owned(),
                title: title(s["title"].as_str().unwrap_or_default()),
                cwd: s["cwd"].as_str()?.to_owned(),
                updated_at,
                scripted: false,
                thread: None,
            })
        }));
        let next = page["nextCursor"].take();
        if next.is_null() || next == query["cursor"] || all.len() >= MAX_SESSIONS {
            return Ok(all);
        }
        query["cursor"] = next;
    }
}

/// All of a session, to show it here.
pub async fn session(config: &AcpConfig, store: &Store, id: &str, cwd: &str) -> Result<PastSession> {
    let mut c = visit(config, store, cwd).await?;
    let read = read(&mut c, id, cwd).await;
    c.close(None).await;
    read
}

async fn read(c: &mut Connection, id: &str, cwd: &str) -> Result<PastSession> {
    // The replay has neither times nor a title.
    let about = list(c, cwd).await?.into_iter().find(|s| s.id == id);
    let mut all = Whole::default();
    match c.ask("session/load", protocol::open(cwd, Some(id), None), |u| all.add(u)).await? {
        Ok(_) => {}
        Err(e) if e["code"] == NO_SESSION => bail!("Antigravity no longer has this session"),
        Err(e) => bail!("cannot read Antigravity's history: {}", protocol::why(&e)),
    }
    let at = about.as_ref().map(|s| s.updated_at).filter(|at| *at > 0).unwrap_or_else(now);
    let title = about.map(|s| s.title).filter(|t| !t.is_empty());
    Ok(PastSession { cwd: cwd.to_owned(), title, turns: all.end(at) })
}

/// Collects all turns from a replayed history.
#[derive(Default)]
struct Whole {
    /// Each prompt, and what followed.
    turns: Vec<(String, Vec<AgentItem>)>,
    in_prompt: bool,
    texts: Texts,
}

impl Whole {
    fn end_text(&mut self) {
        if let (Some(text), Some((_, items))) = (self.texts.close(), self.turns.last_mut()) {
            items.push(text);
        }
    }

    fn add(&mut self, u: &Value) {
        if u["sessionUpdate"] == "user_message_chunk" {
            self.end_text();
            if !self.in_prompt {
                self.turns.push(Default::default());
                self.in_prompt = true;
            }
            let text = u["content"]["text"].as_str().unwrap_or_default();
            if !protocol::has_mark(text)
                && let Some((prompt, _)) = self.turns.last_mut()
            {
                prompt.push_str(text);
            }
        } else if let Some((kind, text)) = protocol::chunk(u) {
            self.in_prompt = false;
            if !self.texts.continues(u, kind) {
                self.end_text();
            }
            self.texts.add(u, kind, text);
        } else if protocol::is_tool(u)
            && let Some(mut item) = protocol::tool_item(u)
        {
            self.in_prompt = false;
            self.end_text();
            settle(&mut item);
            let Some((_, items)) = self.turns.last_mut() else { return };
            match items.iter_mut().find(|i| i.native_id == item.native_id) {
                Some(old) => *old = item,
                None => items.push(item),
            }
        }
    }

    fn end(mut self, at: i64) -> Vec<PastTurn> {
        self.end_text();
        let turn = |(n, (prompt, items)): (usize, (String, Vec<AgentItem>))| PastTurn {
            native_id: format!("past-{n}"),
            prompt: prompt.trim().to_owned(),
            created_at: at,
            ended_at: at,
            // It does not say how a turn ended.
            status: TurnStatus::Completed,
            error: None,
            items,
        };
        self.turns.into_iter().enumerate().map(turn).collect()
    }
}

pub async fn find_prompt(config: &AcpConfig, store: &Store, thread: &Thread, turn: &str) -> Result<Found> {
    let Some(session) = thread.native_id.as_deref() else { return Ok(Found::NoThread) };
    let mut connection = Connection::open(config, store, thread).await?;
    let found = load(&mut connection, thread, session, turn).await;
    connection.close(None).await;
    found
}

async fn load(c: &mut Connection, thread: &Thread, session: &str, turn: &str) -> Result<Found> {
    c.initialize().await?;
    let mut replay = Replay { turn, found: false, reading: false, texts: Texts::default(), items: vec![] };
    let params = protocol::open(&thread.cwd, Some(session), None);
    let loaded = c.ask("session/load", params, |u| replay.add(u)).await?;
    replay.end_text();
    match loaded {
        Ok(_) if replay.found => Ok(Found::Turn {
            // It does not say how a turn ended. Antigravity stops when its daemon dies, so this one did not
            // get to its end, unless that was in the very last moment.
            status: TurnStatus::Interrupted,
            error: None,
            items: replay.items,
        }),
        Ok(_) => Ok(Found::NoPrompt),
        Err(e) if e["code"] == NO_SESSION => Ok(Found::NoThread),
        Err(e) => bail!("cannot read Antigravity's history: {}", protocol::why(&e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_only_the_turn_asked_for() {
        let say = |who: &str, text: &str| json!({ "sessionUpdate": who, "messageId": "s", "content": { "text": text } });
        let user = |text: &str| say("user_message_chunk", text);
        let tool = json!({ "sessionUpdate": "tool_call", "toolCallId": "t", "kind": "execute", "status": "failed",
                           "title": "sleep 9", "content": [{ "content": { "text": "stopped" } }] });
        let lines = [
            user("same"),
            user("\nResource link: note (agent-hub:turn/one)\n"),
            say("agent_message_chunk", "first "),
            say("agent_message_chunk", "answer"),
            user("same"),
            user("\nResource link: note (agent-hub:turn/two)\n"),
            say("agent_thought_chunk", "hm"),
            say("agent_message_chunk", "one moment"),
            tool,
            say("agent_message_chunk", "after"),
            user("from elsewhere"),
            say("agent_message_chunk", "not ours"),
        ];
        let read = |turn| {
            let mut r = Replay { turn, found: false, reading: false, texts: Texts::default(), items: vec![] };
            lines.iter().for_each(|l| r.add(l));
            r.end_text();
            let items = r.items.into_iter().map(|i| (i.native_id, i.status, i.text.unwrap_or_default()));
            (r.found, items.collect::<Vec<_>>())
        };
        let done = |id: &str, text: &str| (id.to_owned(), ItemStatus::Completed, text.to_owned());
        assert_eq!(read("one"), (true, vec![done("s:message", "first answer")]));
        let (found, items) = read("two");
        assert!(found);
        assert_eq!(items[..2], [done("s:reasoning", "hm"), done("s:message", "one moment")]);
        assert_eq!((items[2].1, &items[3]), (ItemStatus::Interrupted, &done("s:message:2", "after")));
        assert_eq!(read("three"), (false, vec![]));
        let mut all = Whole::default();
        lines.iter().for_each(|l| all.add(l));
        let all: Vec<_> = all.end(7).into_iter().map(|t| (t.prompt, t.items.len())).collect();
        assert_eq!(all, [("same".into(), 1), ("same".into(), 4), ("from elsewhere".into(), 1)]);
    }
}
