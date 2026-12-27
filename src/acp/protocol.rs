//! The few ACP messages we use, and the agent's updates as our items.

use crate::agent::AgentItem;
use crate::delegation::{McpServer, SERVER_NAME, TOOLS};
use crate::model::{Access, Decision, ItemKind, ItemStatus, ModelInfo, Thread, TurnStatus};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;

/// From low to high.
const EFFORTS: [&str; 4] = ["low", "medium", "high", "xhigh"];

pub const VERSION: u64 = 1;
/// The agent's history has no IDs for prompts, but it keeps what is attached to them.
const MARK: &str = "agent-hub:turn/";
/// How Antigravity reports that the user said no, both live and in its history.
const DENIED: &str = "user denied permission";
const MAX_ERROR: usize = 2000;

pub fn args(t: &Thread, read_only_dir: &Path) -> Vec<String> {
    let mut args = vec!["acp".to_owned()];
    match t.access {
        // The user's own rules may allow anything, such as a deployment, without asking.
        Access::ReadOnly => args.extend(["--gemini-dir".into(), read_only_dir.display().to_string()]),
        Access::Workspace => {}
        Access::Full => args.push("--dangerously-skip-permissions".into()),
    }
    args
}

pub fn mode(access: Access) -> Option<&'static str> {
    match access {
        Access::ReadOnly => Some("default"),
        Access::Workspace => Some("accept-edits"),
        Access::Full => None,
    }
}

pub fn initialize() -> Value {
    json!({
        "protocolVersion": VERSION,
        "clientInfo": { "name": "agent-hub", "title": "agent-hub", "version": env!("CARGO_PKG_VERSION") },
        "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false },
    })
}

pub fn open(cwd: &str, session: Option<&str>, mcp: Option<&McpServer>) -> Value {
    let server =
        |m: &McpServer| json!({ "name": SERVER_NAME, "command": m.command, "args": m.args, "env": [] });
    let mut p = json!({ "cwd": cwd, "mcpServers": mcp.map(server).into_iter().collect::<Vec<_>>() });
    if let Some(id) = session {
        p["sessionId"] = json!(id);
    }
    p
}

pub fn prompt(session: &str, turn: &str, text: &str) -> Value {
    json!({
        "sessionId": session,
        "prompt": [
            { "type": "text", "text": text },
            { "type": "resource_link", "uri": format!("{MARK}{turn}"), "name": "agent-hub's note to itself, not part of the request" },
        ],
    })
}

/// Whether this part of a prompt in the history marks it as this turn's.
pub fn is_mark(text: &str, turn: &str) -> bool {
    text.contains(&format!("{MARK}{turn}"))
}

pub fn has_mark(text: &str) -> bool {
    text.contains(MARK)
}

pub fn unsupported(id: &Value) -> Value {
    json!({ "id": id, "error": { "code": -32601, "message": "not supported" } })
}

pub fn why(error: &Value) -> String {
    error["message"].as_str().unwrap_or("no reason given").chars().take(MAX_ERROR).collect()
}

/// The agent offers only "once", so a yes for the session is a yes for now.
pub fn answer(id: &Value, params: &Value, decision: Decision) -> Value {
    let kind = if decision == Decision::Decline { "reject_once" } else { "allow_once" };
    let option = params["options"].as_array().into_iter().flatten().find(|o| o["kind"] == kind);
    let outcome = match option {
        Some(o) => json!({ "outcome": "selected", "optionId": o["optionId"] }),
        None => json!({ "outcome": "cancelled" }),
    };
    json!({ "id": id, "result": { "outcome": outcome } })
}

fn is_mcp(call: &Value) -> bool {
    call["name"] == "call_mcp_tool"
}

/// Whether this asks to use a tool of ours.
pub fn is_ours(params: &Value) -> bool {
    let (call, input) = (&params["toolCall"], &params["toolCall"]["rawInput"]);
    is_mcp(call)
        && input["ServerName"] == SERVER_NAME
        && input["ToolName"].as_str().is_some_and(|t| TOOLS.contains(&t))
}

/// How a turn ended, from the answer to its prompt.
pub fn turn_result(msg: &Value) -> (TurnStatus, Option<String>) {
    if let Some(e) = msg.get("error") {
        return (TurnStatus::Failed, Some(why(e)));
    }
    match msg["result"]["stopReason"].as_str() {
        Some("end_turn") => (TurnStatus::Completed, None),
        Some("cancelled") => (TurnStatus::Interrupted, None),
        Some(other) => {
            (TurnStatus::Failed, Some(format!("Antigravity stopped: {}", other.replace('_', " "))))
        }
        None => (TurnStatus::Failed, Some("Antigravity gave no reason for stopping".into())),
    }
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

/// Only the lines that differ, because the agent sends whole files.
/// What `agy models` prints: one line for each model and effort, with its ID, a tab and its name.
pub fn models(said: &str) -> Vec<ModelInfo> {
    let mut all: Vec<ModelInfo> = vec![];
    for (id, name) in said.lines().filter_map(|l| l.split_once('\t')) {
        let (id, name) = (id.trim(), name.trim());
        let effort = EFFORTS.iter().find(|e| id.strip_suffix(**e).is_some_and(|i| i.ends_with('-')));
        let (id, name) = match effort {
            Some(e) => (&id[..id.len() - e.len() - 1], name.rsplit_once(" (").map_or(name, |(name, _)| name)),
            None => (id, name),
        };
        let at = all.iter().position(|m| m.id == id).unwrap_or_else(|| {
            all.push(ModelInfo {
                id: id.into(),
                name: name.into(),
                about: None,
                efforts: vec![],
                older: false,
                same_as: None,
            });
            all.len() - 1
        });
        all[at].efforts.extend(effort.map(|e| (*e).to_owned()));
    }
    for m in &mut all {
        m.efforts.sort_by_key(|e| EFFORTS.iter().position(|x| x == e));
    }
    all
}

fn diff(old: &str, new: &str) -> String {
    let (old, new): (Vec<_>, Vec<_>) = (old.lines().collect(), new.lines().collect());
    let start = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let (old, new) = (&old[start..], &new[start..]);
    let end = old.iter().rev().zip(new.iter().rev()).take_while(|(a, b)| a == b).count();
    let lines = |sign: char, l: &[&str]| l.iter().map(|l| format!("{sign}{l}\n")).collect::<String>();
    lines('-', &old[..old.len() - end]) + &lines('+', &new[..new.len() - end])
}

/// A `tool_call`, or an update of one, which repeats all of it.
pub fn tool_item(u: &Value) -> Option<AgentItem> {
    let mut item = text_item(u["toolCallId"].as_str()?.to_owned(), ItemKind::Other, None);
    item.title = u["title"].as_str().unwrap_or("use a tool").to_owned();
    let content = || u["content"].as_array().into_iter().flatten();
    match u["kind"].as_str() {
        Some("execute") if !is_mcp(u) => {
            item.kind = ItemKind::Command;
            if let Some(command) = u["rawInput"]["CommandLine"].as_str() {
                item.title = command.to_owned();
            }
        }
        Some("edit" | "delete" | "move") => {
            item.kind = ItemKind::FileChange;
            if let Some(path) = u["locations"][0]["path"].as_str() {
                item.title = path.to_owned();
            }
            let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
            let diffs = content().filter(|c| c["type"] == "diff");
            item.text = Some(diffs.map(|c| diff(&text(&c["oldText"]), &text(&c["newText"]))).collect());
        }
        // It is completed at once, while the subagent works on. Its end is not reported.
        _ if u["name"] == "invoke_subagent" => {
            item.kind = ItemKind::Agent;
            if let Some(role) = u["rawInput"]["Role"].as_str() {
                item.title = role.to_owned();
            }
        }
        _ => {}
    }
    let failed = match u["status"].as_str() {
        Some("completed") => false,
        Some("failed") => true,
        _ => return Some(item),
    };
    let said: Vec<_> = content().filter_map(|c| c["content"]["text"].as_str()).collect();
    let said = said.join("\n").replace("\r\n", "\n");
    item.status = if failed { ItemStatus::Failed } else { ItemStatus::Completed };
    if failed && said.contains(DENIED) {
        item.status = ItemStatus::Declined;
    } else if item.kind == ItemKind::Command {
        item.exit_code = u["rawOutput"]["exit_code"].as_i64();
        if item.exit_code.is_some_and(|c| c != 0) {
            item.status = ItemStatus::Failed;
        }
        let output = said.split_once("\n\nCommand output:\n").map(|(_, output)| output.to_owned());
        item.output = Some(match output {
            Some(output) => output,
            None if said.ends_with("No output from the command.") => String::new(),
            None => said,
        });
    } else if failed {
        let why: String = said.chars().take(MAX_ERROR).collect();
        item.text = Some(item.text.take().unwrap_or_default() + &why);
    }
    Some(item)
}

struct Text {
    key: String,
    id: String,
    kind: ItemKind,
    text: String,
}

/// Joins pieces of text, and gives each text an ID that is the same live and in the history.
#[derive(Default)]
pub struct Texts {
    open: Option<Text>,
    seen: HashMap<String, u32>,
}

impl Texts {
    fn key(u: &Value, kind: ItemKind) -> String {
        format!("{}:{}", u["messageId"].as_str().unwrap_or("text"), kind.as_str())
    }

    /// Whether this belongs to the text that is open. If not, `close` that one before adding this.
    pub fn continues(&self, u: &Value, kind: ItemKind) -> bool {
        self.open.as_ref().is_some_and(|open| open.key == Self::key(u, kind))
    }

    /// The ID of the text this belongs to, and whether it begins here.
    pub fn add(&mut self, u: &Value, kind: ItemKind, text: &str) -> (String, bool) {
        let begins = !self.continues(u, kind);
        if begins {
            let key = Self::key(u, kind);
            let n = self.seen.entry(key.clone()).or_default();
            *n += 1;
            let id = if *n == 1 { key.clone() } else { format!("{key}:{n}") };
            self.open = Some(Text { key, id, kind, text: String::new() });
        }
        let open = self.open.as_mut().expect("just set");
        open.text.push_str(text);
        (open.id.clone(), begins)
    }

    /// Ends the text that is open, if there is one.
    pub fn close(&mut self) -> Option<AgentItem> {
        self.open.take().map(|t| text_item(t.id, t.kind, Some(t.text)))
    }
}

/// A piece of what the agent says or thinks.
pub fn chunk(u: &Value) -> Option<(ItemKind, &str)> {
    let kind = match u["sessionUpdate"].as_str()? {
        "agent_message_chunk" => ItemKind::Message,
        "agent_thought_chunk" => ItemKind::Reasoning,
        _ => return None,
    };
    u["content"]["text"].as_str().filter(|t| !t.is_empty()).map(|t| (kind, t))
}

pub fn is_tool(u: &Value) -> bool {
    matches!(u["sessionUpdate"].as_str(), Some("tool_call" | "tool_call_update"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_is_listed_once_with_its_efforts() {
        let said = "Fetching available models...\nneon-high\tNeon (High)\nneon-xhigh\tNeon (XHigh)\nneon-low\tNeon (Low)\n\
                    solo\tSolo (Neon)\n";
        let all = models(said);
        let all: Vec<_> = all.iter().map(|m| (m.id.as_str(), m.name.as_str(), m.efforts.join(" "))).collect();
        assert_eq!(all, [("neon", "Neon", "low high xhigh".into()), ("solo", "Solo (Neon)", String::new())]);
    }

    #[test]
    fn shows_only_the_lines_that_changed() {
        assert_eq!(diff("a\nb\nc\n", "a\nx\ny\nc\n"), "-b\n+x\n+y\n");
        assert_eq!(diff("", "a\n"), "+a\n");
        assert_eq!(diff("a\na\n", "a\n"), "-a\n");
        assert_eq!(diff("a\n", "a\n"), "");
    }

    #[test]
    fn reads_what_antigravity_says_about_a_command() {
        let done = |text: &str, code: i64| {
            tool_item(&json!({
                "toolCallId": "t", "kind": "execute", "name": "run_command", "status": "completed", "title": "x",
                "rawInput": { "CommandLine": "ls" }, "rawOutput": { "exit_code": code },
                "content": [{ "type": "content", "content": { "type": "text", "text": text } }],
            }))
            .unwrap()
        };
        let item = done("Command exited with code 1.\n\nCommand output:\nno such file\r\n", 1);
        assert_eq!(
            (item.kind, item.status, item.exit_code),
            (ItemKind::Command, ItemStatus::Failed, Some(1))
        );
        assert_eq!((item.title.as_str(), item.output.as_deref()), ("ls", Some("no such file\n")));
        let item = done("Command exited with code 0.\n\nNo output from the command.", 0);
        assert_eq!((item.status, item.output.as_deref()), (ItemStatus::Completed, Some("")));
    }

    #[test]
    fn only_our_own_tools_are_ours() {
        let ask = |name: &str, server: &str, tool: &str| {
            is_ours(
                &json!({ "toolCall": { "name": name, "rawInput": { "ServerName": server, "ToolName": tool } } }),
            )
        };
        assert!(ask("call_mcp_tool", "agent-hub", "delegate_task"));
        assert!(!ask("call_mcp_tool", "agent-hub", "other") && !ask("call_mcp_tool", "x", "delegate_task"));
        assert!(!ask("run_command", "agent-hub", "delegate_task"));
    }

    #[test]
    fn a_subagent_has_its_own_kind() {
        // As Antigravity sent it, without the prompt.
        let mut u = json!({ "sessionUpdate": "tool_call", "toolCallId": "c", "name": "invoke_subagent",
            "status": "in_progress", "kind": "other", "title": "Run invoke_subagent",
            "rawInput": { "Role": "First Word Responder", "TypeName": "research" } });
        let item = tool_item(&u).unwrap();
        assert_eq!((item.kind, item.title.as_str()), (ItemKind::Agent, "First Word Responder"));
        u["name"] = json!("manage_subagents");
        assert_eq!(tool_item(&u).unwrap().kind, ItemKind::Other);
    }
}
