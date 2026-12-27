//! What Antigravity remembers of a prompt. Only Antigravity can tell, so this starts one for a moment.

use super::AcpConfig;
use super::connection::Connection;
use super::protocol::{self, Texts};
use crate::agent::{AgentItem, Found};
use crate::model::{ItemStatus, Thread, TurnStatus};
use crate::store::Store;
use anyhow::{Result, bail};
use serde_json::Value;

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
            // Cut off, or stopped, which it reports as a failure without an exit code.
            let cut_off =
                item.status == ItemStatus::Failed && item.output.is_some() && item.exit_code.is_none();
            if item.status == ItemStatus::InProgress || cut_off {
                item.status = ItemStatus::Interrupted;
            }
            match self.items.iter_mut().find(|i| i.native_id == item.native_id) {
                Some(old) => *old = item,
                None => self.items.push(item),
            }
        }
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
    }
}
