//! The MCP server that lets an agent delegate: JSON-RPC on stdin and stdout, passed on to the daemon.

use crate::client::Client;
use crate::delegation::{MAX_WAIT, TOOLS};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;

fn tools() -> Value {
    let [delegate, wait, read] = TOOLS;
    let ids = json!({ "type": "string", "description": "A thread_id from delegate_task" });
    json!([
        {
            "name": delegate,
            "description": "Give a task to another coding agent, which starts on it at once while you go on. \
                Use it when the user asks for another agent, for work that can run in parallel, or for a second \
                opinion. It knows nothing about this conversation, so describe the task completely. It \
                gets its own folder and branch by itself: do not name a folder or ask for a branch. Each task \
                uses the user's plan. Then call thread_wait to get the answer.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "agent": { "type": "string", "enum": ["codex", "claude", "antigravity"] },
                    "task": { "type": "string", "description": "The whole task, with all it needs to know" },
                    "model": { "type": "string", "description": "Only if the user names one" },
                    "access": {
                        "type": "string",
                        "enum": ["read_only", "workspace", "full"],
                        "description": "What it may do without asking the user. Never more than you may. \
                            Use read_only for reviews and questions, and prefer codex for those: \
                            the others must then ask the user before every command",
                    },
                    "share_folder": {
                        "type": "boolean",
                        "description": "Work in your folder, uncommitted changes included, instead of on a \
                            branch of its own. By default only read_only tasks do",
                    },
                },
                "required": ["agent", "task"],
            },
        },
        {
            "name": wait,
            "description": "Wait until delegated tasks are done, and get their answers. If the time runs out \
                first, or after a few minutes, you get how they stand; call it again to go on waiting.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "thread_ids": {
                        "type": "array",
                        "items": ids,
                        "description": "Which to wait for. By default all that this turn started",
                    },
                    "seconds": { "type": "integer", "minimum": 0, "maximum": MAX_WAIT, "default": MAX_WAIT },
                },
            },
        },
        {
            "name": read,
            "description": "See the steps a delegated task has taken so far, without waiting.",
            "inputSchema": { "type": "object", "properties": { "thread_id": ids }, "required": ["thread_id"] },
        },
    ])
}

async fn call(home: &Path, parent: &str, params: &Value) -> Result<Value> {
    let args = &params["arguments"];
    let name = params["name"].as_str().context("which tool?")?;
    let (method, params) = match TOOLS.iter().position(|t| *t == name) {
        Some(0) => ("delegate.start", json!({ "parent": parent, "task": args })),
        Some(1) => (
            "delegate.wait",
            json!({ "parent": parent, "threads": args["thread_ids"], "seconds": args["seconds"] }),
        ),
        Some(2) => ("delegate.read", json!({ "parent": parent, "thread": args["thread_id"] })),
        _ => bail!("no tool {name}"),
    };
    Client::connect(home).await?.call(method, params).await
}

/// Serves one thread until stdin closes.
pub async fn serve(parent: String, home: PathBuf) -> Result<()> {
    let out = Arc::new(Mutex::new(tokio::io::stdout()));
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        // Notifications have no ID and need no answer.
        let (Some(method), Some(id)) = (msg["method"].as_str(), msg.get("id").cloned()) else { continue };
        let result = match method {
            "initialize" => Ok(json!({
                "protocolVersion": msg["params"]["protocolVersion"],
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "agent-hub", "version": env!("CARGO_PKG_VERSION") },
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tools() })),
            "tools/call" => {
                // By itself, since a wait can take minutes.
                let (out, home, parent) = (out.clone(), home.clone(), parent.clone());
                tokio::spawn(async move {
                    let (text, failed) = match call(&home, &parent, &msg["params"]).await {
                        Ok(v) => (v.to_string(), false),
                        Err(e) => (format!("{e:#}"), true),
                    };
                    let result = json!({ "content": [{ "type": "text", "text": text }], "isError": failed });
                    let _ = say(&out, json!({ "jsonrpc": "2.0", "id": id, "result": result })).await;
                });
                continue;
            }
            _ => Err(json!({ "code": -32601, "message": format!("{method} is not supported") })),
        };
        let reply = match result {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(error) => json!({ "jsonrpc": "2.0", "id": id, "error": error }),
        };
        say(&out, reply).await?;
    }
    Ok(())
}

async fn say(out: &Mutex<tokio::io::Stdout>, msg: Value) -> Result<()> {
    let mut out = out.lock().await;
    out.write_all(format!("{msg}\n").as_bytes()).await?;
    Ok(out.flush().await?)
}
