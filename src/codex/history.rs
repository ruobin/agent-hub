//! Codex's own sessions, and its limits. Codex reads them without starting or changing anything.

use super::protocol;
use super::server::{Codex, Link};
use crate::agent::{PastSession, PastTurn};
use crate::model::{ModelInfo, Session, Usage, title};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::timeout;

const TIMEOUT: Duration = Duration::from_secs(60);
const PAGE: usize = 100;
const MAX_SESSIONS: usize = 5000;
/// Turns come with all their output, so not too many at once.
const PAGE_TURNS: usize = 20;

/// Every session that a person started, or that a program did for them. Not those of subagents.
pub async fn sessions(codex: &Codex) -> Result<Vec<Session>> {
    let mut link = codex.connect().await?;
    let read = timeout(TIMEOUT, list(&mut link)).await;
    link.release().await;
    read.context("Codex took over 60 seconds to list its sessions")?
}

async fn list(link: &mut Link) -> Result<Vec<Session>> {
    let (mut all, mut cursor) = (Vec::new(), Value::Null);
    loop {
        let query = json!({
            "limit": PAGE, "sortKey": "updated_at", "modelProviders": [], "cursor": cursor,
            "sourceKinds": ["cli", "vscode", "exec", "appServer", "unknown"],
        });
        let mut page = link.call("thread/list", query).await?;
        let threads = page["data"].as_array().context("Codex sent no list of sessions")?;
        all.extend(threads.iter().filter_map(session_row));
        let empty = threads.is_empty();
        cursor = page["nextCursor"].take();
        if cursor.is_null() || empty || all.len() >= MAX_SESSIONS {
            return Ok(all);
        }
    }
}

pub async fn usage(codex: &Codex) -> Result<Usage> {
    let mut link = codex.connect().await?;
    let read = timeout(TIMEOUT, link.call("account/rateLimits/read", json!({}))).await;
    link.release().await;
    crate::usage::codex(&read.context("Codex did not answer")??)
}

pub async fn models(codex: &Codex) -> Result<Vec<ModelInfo>> {
    let mut link = codex.connect().await?;
    let read = timeout(TIMEOUT, link.call("model/list", json!({}))).await;
    link.release().await;
    protocol::models(&read.context("Codex did not answer")??)
}

fn name(t: &Value) -> Option<&str> {
    t["name"].as_str().filter(|n| !n.trim().is_empty())
}

fn session_row(t: &Value) -> Option<Session> {
    Some(Session {
        id: t["id"].as_str()?.to_owned(),
        title: title(name(t).or(t["preview"].as_str()).unwrap_or_default()),
        cwd: t["cwd"].as_str()?.to_owned(),
        updated_at: t["updatedAt"].as_i64().unwrap_or_default(),
        scripted: false,
        thread: None,
    })
}

/// All of a session, to show it here.
pub async fn session(codex: &Codex, id: &str) -> Result<PastSession> {
    let mut link = codex.connect().await?;
    let read = read(&mut link, id).await;
    link.release().await;
    read
}

async fn read(link: &mut Link, id: &str) -> Result<PastSession> {
    let about = json!({ "threadId": id, "includeTurns": false });
    let about = timeout(TIMEOUT, link.call("thread/read", about)).await.context("Codex did not answer")??;
    let thread = &about["thread"];
    let cwd = thread["cwd"].as_str().context("the session has no folder")?.to_owned();
    let title = name(thread).map(title);
    let (mut turns, mut cursor) = (Vec::new(), Value::Null);
    loop {
        let query = json!({
            "threadId": id, "limit": PAGE_TURNS, "sortDirection": "asc", "itemsView": "full", "cursor": cursor,
        });
        let page = timeout(TIMEOUT, link.call("thread/turns/list", query)).await;
        let mut page = page.context("Codex took over 60 seconds to read the session")??;
        let data = page["data"].as_array().context("Codex sent no turns")?;
        for turn in data {
            add(&mut turns, turn)?;
        }
        let next = page["nextCursor"].take();
        if next.is_null() {
            return Ok(PastSession { cwd, title, turns });
        }
        if next == cursor {
            bail!("Codex keeps sending the same turns");
        }
        cursor = next;
    }
}

fn add(turns: &mut Vec<PastTurn>, turn: &Value) -> Result<()> {
    let items = turn["items"].as_array().context("Codex sent a turn without items")?;
    let part = |c: &Value| match c["type"].as_str()? {
        "text" => c["text"].as_str().map(|t| t.trim().to_owned()),
        "image" | "localImage" => Some("[image]".into()),
        _ => None,
    };
    // More than one if the user added something while Codex worked.
    let said = items.iter().filter(|i| i["type"] == "userMessage");
    let said = said.flat_map(|i| i["content"].as_array().into_iter().flatten()).filter_map(part);
    let prompt = said.filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n\n");
    let (status, error) = protocol::turn_result(turn);
    let items: Vec<_> = items.iter().filter_map(protocol::item).collect();
    let time = |key: &str| turn[key].as_i64();
    let created_at = time("startedAt").unwrap_or_default();
    let ended_at = time("completedAt").unwrap_or(created_at);
    // Codex did this by itself, such as making its history shorter.
    if prompt.is_empty()
        && let Some(last) = turns.last_mut()
    {
        last.items.extend(items);
        last.ended_at = ended_at.max(last.ended_at);
        return Ok(());
    }
    turns.push(PastTurn {
        native_id: turn["id"].as_str().context("Codex sent a turn without an ID")?.to_owned(),
        prompt: if prompt.is_empty() { "(no prompt)".into() } else { prompt },
        created_at,
        ended_at,
        status,
        error,
        items,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::TurnStatus;

    #[test]
    fn reads_turns_with_none_or_several_prompts() {
        let user = |text: &str| json!({ "type": "userMessage", "id": text, "content": [{ "type": "text", "text": text }] });
        let said = json!({ "type": "agentMessage", "id": "m", "text": "yes" });
        let turn = |id: &str, status: &str, items: Vec<Value>| json!({ "id": id, "status": status, "error": null, "startedAt": 5, "completedAt": 9, "items": items });
        let mut turns = Vec::new();
        add(&mut turns, &turn("1", "completed", vec![user("do it"), said.clone(), user("faster")])).unwrap();
        add(&mut turns, &turn("2", "completed", vec![said.clone()])).unwrap();
        add(&mut turns, &turn("3", "inProgress", vec![user("more")])).unwrap();
        assert_eq!(turns.len(), 2);
        assert_eq!((turns[0].prompt.as_str(), turns[0].items.len()), ("do it\n\nfaster", 2));
        assert_eq!((turns[1].native_id.as_str(), turns[1].status), ("3", TurnStatus::Interrupted));
    }
}
