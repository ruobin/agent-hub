//! The few `stream-json` messages we use, and Claude's content blocks as our items.

use crate::agent::AgentItem;
use crate::delegation::{McpServer, SERVER_NAME, TOOLS};
use crate::model::{Access, Decision, ItemKind, ItemStatus, ModelInfo, Thread, TurnStatus};
use anyhow::{Context, Result};
use serde_json::{Value, json};

/// Claude puts this in the tool's result, so a refusal can be told from a failure later.
const DENIED: &str = "The user said no.";
const MAX_ERROR: usize = 2000;

/// `resume` says whether `session` already exists.
pub fn args(t: &Thread, mcp: Option<&McpServer>, session: &str, resume: bool) -> Vec<String> {
    let mode = match t.access {
        Access::ReadOnly => "default",
        Access::Workspace => "acceptEdits",
        Access::Full => "bypassPermissions",
    };
    let mut args: Vec<String> = [
        "-p",
        "--input-format=stream-json",
        "--output-format=stream-json",
        "--verbose",
        "--include-partial-messages",
        "--replay-user-messages",
        "--permission-prompt-tool=stdio",
        "--permission-mode",
        mode,
        // The first needs a form we do not have. The others start turns that nobody asked for.
        "--disallowedTools=AskUserQuestion,Monitor,ScheduleWakeup",
        if resume { "--resume" } else { "--session-id" },
        session,
    ]
    .map(str::to_owned)
    .into();
    if let Some(origin) = t.forked_from.as_ref().filter(|_| !resume) {
        args.extend(["--resume", &origin.native_id, "--fork-session"].map(str::to_owned));
    }
    if t.access == Access::ReadOnly {
        // "Ask" beats the "allow" rules in the user's own settings.
        let ask = ["Bash", "Edit", "Write", "NotebookEdit", "mcp__*"];
        args.push(format!("--settings={}", json!({ "permissions": { "ask": ask } })));
    }
    if let Some(mcp) = mcp {
        let server = json!({ "command": mcp.command, "args": mcp.args, "timeout": 3_600_000 });
        args.push(format!("--mcp-config={}", json!({ "mcpServers": { SERVER_NAME: server } })));
    }
    for (name, value) in [("model", &t.model), ("effort", &t.effort)] {
        args.extend(value.as_ref().map(|v| format!("--{name}={v}")));
    }
    args
}

/// Whether this asks to use a tool of ours.
pub fn is_ours(request: &Value) -> bool {
    let name = request["tool_name"].as_str().and_then(|n| n.strip_prefix("mcp__")?.strip_prefix(SERVER_NAME));
    name.and_then(|n| n.strip_prefix("__")).is_some_and(|n| TOOLS.contains(&n))
}

pub fn control(id: &str, request: Value) -> Value {
    json!({ "type": "control_request", "request_id": id, "request": request })
}

/// The answer to `initialize` lists them.
pub fn models(v: &Value) -> Result<Vec<ModelInfo>> {
    let all = v["models"].as_array().context("Claude sent no list of models")?;
    let one = |m: &Value| {
        let id = m["value"].as_str()?.to_owned();
        let efforts = m["supportedEffortLevels"].as_array().into_iter().flatten();
        Some(ModelInfo {
            name: m["displayName"].as_str().unwrap_or(&id).to_owned(),
            about: m["description"].as_str().map(str::to_owned),
            efforts: efforts.filter_map(|e| Some(e.as_str()?.to_owned())).collect(),
            older: m["overflow"] == true,
            same_as: m["resolvedModel"].as_str().filter(|r| *r != id).map(str::to_owned),
            id,
        })
    };
    // One of the others under another name.
    Ok(all.iter().filter(|m| m["value"] != "default").filter_map(one).collect())
}

pub fn set_model(model: Option<&str>) -> Value {
    json!({ "subtype": "set_model", "model": model.unwrap_or("default") })
}

/// For this Claude only. The user's settings stay as they are.
pub fn set_effort(effort: Option<&str>) -> Value {
    json!({ "subtype": "apply_flag_settings", "settings": { "effortLevel": effort } })
}

pub fn prompt(session: &str, message_id: &str, text: &str) -> Value {
    json!({
        "type": "user",
        "uuid": message_id,
        "session_id": session,
        "parent_tool_use_id": null,
        "message": { "role": "user", "content": [{ "type": "text", "text": text }] },
    })
}

/// Our answer to a `can_use_tool` request.
pub fn answer(id: &str, request: &Value, decision: Decision) -> Value {
    let response = match decision {
        Decision::Decline => json!({ "behavior": "deny", "message": DENIED }),
        Decision::Accept => json!({ "behavior": "allow", "updatedInput": request["input"] }),
        Decision::AcceptForSession => {
            // Claude suggests saving rules in the user's settings, and switching to a laxer mode.
            // Take only the rules, and only for this session.
            let rules = request["permission_suggestions"].as_array().into_iter().flatten();
            let rules: Vec<_> = rules
                .filter(|s| s["type"] == "addRules")
                .map(|s| {
                    let mut s = s.clone();
                    s["destination"] = json!("session");
                    s
                })
                .collect();
            json!({ "behavior": "allow", "updatedInput": request["input"], "updatedPermissions": rules })
        }
    };
    json!({
        "type": "control_response",
        "response": { "subtype": "success", "request_id": id, "response": response },
    })
}

/// Answers a request that nobody can.
pub fn refuse(id: &str, request: &Value) -> Value {
    if request["subtype"] == "can_use_tool" {
        return answer(id, request, Decision::Decline);
    }
    let error = format!("{} is not supported", request["subtype"].as_str().unwrap_or("this request"));
    json!({
        "type": "control_response",
        "response": { "subtype": "error", "request_id": id, "error": error },
    })
}

/// How a turn ended, from its `result` message.
pub fn turn_result(msg: &Value) -> (TurnStatus, Option<String>) {
    if msg["terminal_reason"].as_str().is_some_and(|r| r.starts_with("aborted")) {
        return (TurnStatus::Interrupted, None);
    }
    if msg["subtype"] == "success" && msg["is_error"] != true {
        return (TurnStatus::Completed, None);
    }
    let errors: Vec<_> = msg["errors"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let why = match msg["result"].as_str() {
        Some(result) if !result.is_empty() => result.to_owned(),
        _ if !errors.is_empty() => errors.join("\n"),
        _ => msg["subtype"].as_str().unwrap_or("Claude gave no reason").to_owned(),
    };
    (TurnStatus::Failed, Some(why))
}

/// Text or thinking. The ID must be the same live and in the transcript.
pub fn text_id(message: &str, block: u64) -> String {
    format!("{message}:{block}")
}

pub fn text_item(native_id: String, kind: ItemKind, text: Option<String>) -> AgentItem {
    let status = if text.is_some() { ItemStatus::Completed } else { ItemStatus::InProgress };
    AgentItem {
        native_id,
        kind,
        status,
        title: String::new(),
        text,
        exit_code: None,
        parent: None,
        output: None,
    }
}

fn lines(sign: char, text: &str) -> String {
    text.lines().map(|l| format!("{sign}{l}\n")).collect()
}

/// A `tool_use` block, not finished yet.
pub fn tool_item(block: &Value) -> Option<AgentItem> {
    let (name, input) = (block["name"].as_str()?, &block["input"]);
    let field = |key: &str| input[key].as_str().filter(|s| !s.is_empty());
    let mut item = text_item(block["id"].as_str()?.to_owned(), ItemKind::Other, None);
    match name {
        "Bash" => {
            item.kind = ItemKind::Command;
            item.title = field("command").unwrap_or_default().to_owned();
        }
        "Edit" | "Write" | "NotebookEdit" => {
            item.kind = ItemKind::FileChange;
            item.title = field("file_path").or_else(|| field("notebook_path")).unwrap_or_default().to_owned();
            let new = ["new_string", "content", "new_source"].into_iter().find_map(field);
            let old = lines('-', field("old_string").unwrap_or_default());
            item.text = Some(old + &lines('+', new.unwrap_or_default()));
        }
        "Agent" | "Task" => {
            item.kind = ItemKind::Agent;
            item.title = field("description").unwrap_or("Agent").to_owned();
        }
        _ => {
            let about = ["description", "file_path", "path", "pattern", "query", "url", "skill"];
            item.title = match about.into_iter().find_map(field) {
                Some(about) => format!("{name}: {about}"),
                None => name.to_owned(),
            };
        }
    }
    Some(item)
}

/// Adds a `tool_result` block to the item of its `tool_use`.
pub fn finish_tool(item: &mut AgentItem, block: &Value) {
    let text = match &block["content"] {
        Value::String(s) => s.clone(),
        content => {
            let parts = content.as_array().into_iter().flatten().filter_map(|b| b["text"].as_str());
            parts.collect::<Vec<_>>().join("\n")
        }
    };
    let failed = block["is_error"] == true;
    if failed && text.contains(DENIED) {
        item.status = ItemStatus::Declined;
        return;
    }
    item.status = if failed { ItemStatus::Failed } else { ItemStatus::Completed };
    if item.kind == ItemKind::Command {
        let code = text.strip_prefix("Exit code ").and_then(|t| t.lines().next()?.parse().ok());
        item.exit_code = if failed { code } else { Some(0) };
        item.output = Some(match (failed, code) {
            (true, Some(_)) => text.split_once('\n').map_or("", |(_, rest)| rest).to_owned(),
            _ => text,
        });
    } else if failed {
        let why: String = text.chars().take(MAX_ERROR).collect();
        item.text = Some(format!("{}{why}", item.text.take().unwrap_or_default()));
    }
}
