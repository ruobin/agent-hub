//! The few app-server messages we use. `tests/schema.rs` checks what we send.

use crate::agent::{AgentItem, Choice, Found};
use crate::delegation::{McpServer, SERVER_NAME};
use crate::model::{Access, Decision, ItemKind, ItemStatus, ModelInfo, Thread, TurnStatus};
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

pub fn initialize() -> Value {
    json!({
        "clientInfo": { "name": "agent-hub", "title": "agent-hub", "version": env!("CARGO_PKG_VERSION") },
        // For `thread/backgroundTerminals/clean`.
        "capabilities": { "experimentalApi": true },
    })
}

fn settings(t: &Thread) -> Map<String, Value> {
    let (sandbox, approvals) = match t.access {
        Access::ReadOnly => ("read-only", "on-request"),
        Access::Workspace => ("workspace-write", "on-request"),
        Access::Full => ("danger-full-access", "never"),
    };
    let mut p = Map::new();
    p.insert("cwd".into(), json!(t.cwd));
    p.insert("sandbox".into(), json!(sandbox));
    p.insert("approvalPolicy".into(), json!(approvals));
    // By default Codex lets another model answer some approvals, and we would never hear of them.
    p.insert("approvalsReviewer".into(), json!("user"));
    if let Some(model) = &t.model {
        p.insert("model".into(), json!(model));
    }
    p
}

/// `thread/start` for a new thread, `thread/resume` for one Codex knows.
pub fn open_thread(t: &Thread, mcp: Option<&McpServer>) -> (&'static str, Value) {
    let mut p = settings(t);
    if let Some(mcp) = mcp {
        // The user allowed these tools by letting the thread delegate.
        let server = json!({
            "command": mcp.command,
            "args": mcp.args,
            "tool_timeout_sec": 3600,
            "default_tools_approval_mode": "approve",
        });
        p.insert("config".into(), json!({ "mcp_servers": { SERVER_NAME: server } }));
    }
    match &t.native_id {
        None => match &t.forked_from {
            None => ("thread/start", p.into()),
            Some(origin) => {
                p.insert("threadId".into(), json!(origin.native_id));
                p.insert("excludeTurns".into(), json!(true));
                ("thread/fork", p.into())
            }
        },
        Some(id) => {
            p.insert("threadId".into(), json!(id));
            // Otherwise Codex sends the whole history, which we already have.
            p.insert("excludeTurns".into(), json!(true));
            ("thread/resume", p.into())
        }
    }
}

pub fn read_thread(thread: &str) -> Value {
    json!({ "threadId": thread, "includeTurns": true })
}

/// A thread's last turn. An empty answer does not prove that there is none: see experiment E9.
pub fn newest_turn(thread: &str) -> Value {
    json!({ "threadId": thread, "limit": 1, "sortDirection": "desc", "itemsView": "full" })
}

/// Looks for our prompt in a list of turns.
pub fn find_prompt(turns: &Value, message_id: &str) -> Result<Found> {
    let turns = turns.as_array().context("Codex sent no turns")?;
    for turn in turns {
        let items = turn["items"].as_array().context("Codex sent a turn without items")?;
        if items.iter().any(|i| i["type"] == "userMessage" && i["clientId"] == message_id) {
            let (status, error) = turn_result(turn);
            return Ok(Found::Turn { status, error, items: items.iter().filter_map(item).collect() });
        }
    }
    Ok(Found::NoPrompt)
}

/// How a turn ended. One still marked as in progress was cut off, since we only ask about turns that are over.
pub fn turn_result(turn: &Value) -> (TurnStatus, Option<String>) {
    let status = match turn["status"].as_str() {
        Some("completed") => TurnStatus::Completed,
        Some("interrupted" | "inProgress") => TurnStatus::Interrupted,
        _ => TurnStatus::Failed,
    };
    (status, turn["error"]["message"].as_str().map(str::to_owned))
}

/// The answer to `model/list`.
pub fn models(v: &Value) -> Result<Vec<ModelInfo>> {
    let all = v["data"].as_array().context("Codex sent no list of models")?;
    let one = |m: &Value| {
        let id = m["model"].as_str()?.to_owned();
        let efforts = m["supportedReasoningEfforts"].as_array().into_iter().flatten();
        Some(ModelInfo {
            name: m["displayName"].as_str().unwrap_or(&id).to_owned(),
            about: m["description"].as_str().map(str::to_owned),
            efforts: efforts.filter_map(|e| Some(e["reasoningEffort"].as_str()?.to_owned())).collect(),
            older: false,
            same_as: None,
            id,
        })
    };
    Ok(all.iter().filter(|m| m["hidden"] != true).filter_map(one).collect())
}

/// Codex keeps the model and effort for the turns that follow.
pub fn start_turn(thread: &str, message_id: &str, text: &str, choice: &Choice) -> Value {
    let mut p = json!({
        "threadId": thread,
        "clientUserMessageId": message_id,
        "input": [{ "type": "text", "text": text }],
    });
    for (name, value) in [("model", &choice.model), ("effort", &choice.effort)] {
        if let Some(value) = value {
            p[name] = json!(value);
        }
    }
    p
}

/// Adds a prompt to a turn that runs. Fails if that is over.
pub fn steer(thread: &str, turn: &str, message_id: &str, text: &str) -> Value {
    let mut p = start_turn(thread, message_id, text, &Choice::default());
    p["expectedTurnId"] = json!(turn);
    p
}

pub fn interrupt(thread: &str, turn: &str) -> Value {
    json!({ "threadId": thread, "turnId": turn })
}

pub fn unsubscribe(thread: &str) -> Value {
    json!({ "threadId": thread })
}

/// The result in an answer to `method`.
pub fn answer(method: &str, mut msg: Value) -> Result<Value> {
    if let Some(e) = msg.get("error") {
        bail!("Codex refused {method}: {}", e["message"].as_str().unwrap_or("no reason given"));
    }
    Ok(msg["result"].take())
}

/// Says no to a request from Codex that nobody can answer.
pub fn refuse(method: &str, id: &Value) -> Value {
    match method {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            json!({ "id": id, "result": approval_answer(Decision::Decline) })
        }
        _ => {
            json!({ "id": id, "error": { "code": -32601, "message": format!("{method} is not supported") } })
        }
    }
}

pub fn clean_terminals(thread: &str) -> Value {
    json!({ "threadId": thread })
}

pub fn approval_answer(decision: Decision) -> Value {
    let word = match decision {
        Decision::Accept => "accept",
        Decision::AcceptForSession => "acceptForSession",
        Decision::Decline => "decline",
    };
    json!({ "decision": word })
}

/// Turns a Codex item into ours. `None` for the user's own message, which we already have.
pub fn item(v: &Value) -> Option<AgentItem> {
    let text = |key: &str| v[key].as_str().unwrap_or_default().to_owned();
    let mut item = AgentItem {
        native_id: v["id"].as_str()?.to_owned(),
        kind: ItemKind::Other,
        status: match v["status"].as_str() {
            Some("inProgress") => ItemStatus::InProgress,
            Some("failed") => ItemStatus::Failed,
            Some("declined") => ItemStatus::Declined,
            _ => ItemStatus::Completed,
        },
        title: String::new(),
        text: None,
        exit_code: None,
        parent: None,
        output: None,
    };
    match v["type"].as_str()? {
        "userMessage" => return None,
        "agentMessage" => {
            item.kind = ItemKind::Message;
            item.text = Some(text("text"));
        }
        "reasoning" => {
            item.kind = ItemKind::Reasoning;
            let parts: Vec<_> = v["summary"].as_array()?.iter().filter_map(Value::as_str).collect();
            item.text = Some(parts.join("\n\n"));
        }
        "commandExecution" => {
            item.kind = ItemKind::Command;
            item.title = text("command");
            item.exit_code = v["exitCode"].as_i64();
            item.output = v["aggregatedOutput"].as_str().map(str::to_owned);
        }
        "fileChange" => {
            item.kind = ItemKind::FileChange;
            let changes = v["changes"].as_array()?;
            let all = |key: &str, sep: &str| {
                changes.iter().filter_map(|c| c[key].as_str()).collect::<Vec<_>>().join(sep)
            };
            item.title = all("path", ", ");
            item.text = Some(all("diff", "\n"));
        }
        "mcpToolCall" => item.title = format!("{}.{}", text("server"), text("tool")),
        "webSearch" => item.title = format!("web search: {}", text("query")),
        "plan" => {
            item.title = "plan".into();
            item.text = Some(text("text"));
        }
        // A subagent may be reported as either or both of these. Its own ID makes them one item.
        "collabAgentToolCall" if v["tool"] == "spawnAgent" && item.status != ItemStatus::Failed => {
            // Until it has started there is no ID, and maybe no subagent.
            started_agent(&mut item, v["receiverThreadIds"][0].as_str()?, text("prompt"));
        }
        "subAgentActivity" if v["kind"] == "started" => {
            started_agent(&mut item, v["agentThreadId"].as_str()?, text("agentPath"));
        }
        other => item.title = other.to_owned(),
    }
    Some(item)
}

fn started_agent(item: &mut AgentItem, id: &str, title: String) {
    item.native_id = format!("agent-{id}");
    item.kind = ItemKind::Agent;
    item.status = ItemStatus::Completed;
    item.title = title;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Made from Codex's schema. The real one has not started a subagent for us yet.
    #[test]
    fn a_subagent_is_one_item_however_it_is_reported() {
        let call = |status: &str, to: &[&str]| {
            json!({ "type": "collabAgentToolCall", "id": "c", "tool": "spawnAgent", "status": status,
                "prompt": "look", "senderThreadId": "s", "receiverThreadIds": to, "agentsStates": {} })
        };
        assert!(item(&call("inProgress", &[])).is_none());
        let spawned = item(&call("completed", &["t"])).unwrap();
        assert_eq!((spawned.kind, spawned.title.as_str()), (ItemKind::Agent, "look"));
        let mut activity = json!({ "type": "subAgentActivity", "id": "a", "kind": "started",
            "agentThreadId": "t", "agentPath": "/root/look" });
        assert_eq!(item(&activity).unwrap().native_id, spawned.native_id);
        activity["kind"] = json!("completed");
        assert_eq!(item(&activity).unwrap().kind, ItemKind::Other);
        assert_eq!(item(&call("failed", &[])).unwrap().kind, ItemKind::Other);
    }
}
