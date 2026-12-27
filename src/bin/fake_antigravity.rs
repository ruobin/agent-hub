//! A pretend `agy acp` for the crash tests. Like the real one, it keeps a history that only it can read,
//! exits with its command when its stdin closes, and never says in its history how a turn ended.
//!
//! `FAKE_ANTIGRAVITY` names its folder. The `mode` file there says how the next prompt goes.

// Its command is left running on purpose, to see whether the daemon cleans up.
#![allow(clippy::zombie_processes)]

use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Child;
use std::time::Duration;

struct Fake {
    dir: PathBuf,
    /// The prompt being worked on.
    prompt: Option<Value>,
    command: Option<Child>,
}

fn say(mut v: Value) {
    v["jsonrpc"] = json!("2.0");
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{v}").and_then(|()| out.flush());
}

fn update(session: &Value, update: &Value) {
    say(json!({ "method": "session/update", "params": { "sessionId": session, "update": update } }));
}

fn text(text: &str) -> Value {
    json!({ "sessionUpdate": "agent_message_chunk", "messageId": "step-1", "content": { "type": "text", "text": text } })
}

fn command(command: &str, status: &str) -> Value {
    json!({
        "sessionUpdate": "tool_call", "toolCallId": "t", "name": "run_command", "kind": "execute",
        "title": command, "status": status, "rawInput": { "CommandLine": command, "toolSummary": "a summary" },
    })
}

impl Fake {
    fn log(&self, file: &str, line: &str) {
        let mut f = std::fs::File::options().create(true).append(true).open(self.dir.join(file)).unwrap();
        writeln!(f, "{line}").unwrap();
    }

    fn mode(&self) -> String {
        std::fs::read_to_string(self.dir.join("mode")).unwrap().trim().to_owned()
    }

    fn file(&self, kind: &str, session: &Value) -> PathBuf {
        self.dir.join(format!("{kind}-{}", session.as_str().unwrap()))
    }

    fn save(&self, session: &Value, line: &Value) {
        let path = self.file("thread", session);
        let mut f = std::fs::File::options().create(true).append(true).open(path).unwrap();
        f.write_all(format!("{line}\n").as_bytes()).unwrap();
    }

    fn end(&mut self, reason: &str) {
        if let Some(id) = self.prompt.take() {
            say(json!({ "id": id, "result": { "stopReason": reason } }));
        }
    }

    fn turn(&mut self, id: &Value, params: &Value) {
        // Read the mode first: tests change it as soon as they see the prompt logged.
        let mode = self.mode();
        let session = &params["sessionId"];
        // It drops the first request and goes on under the second.
        self.end("end_turn");
        self.prompt = Some(id.clone());
        let link = params["prompt"][1]["uri"].as_str().unwrap();
        self.log("prompts", link);
        match mode.as_str() {
            "lose the prompt" => return,
            "lose the prompt and die" => std::process::exit(1),
            _ => {}
        }
        for part in
            [params["prompt"][0]["text"].as_str().unwrap(), &format!("\nResource link: note ({link})\n")]
        {
            self.save(
                session,
                &json!({ "sessionUpdate": "user_message_chunk", "content": { "text": part } }),
            );
        }
        if mode == "save but do not confirm" {
            return;
        }
        self.log("commands", link);
        if mode == "ask" {
            update(session, &command("rm thing", "pending"));
            let option = |id: &str, kind: &str| json!({ "optionId": id, "kind": kind });
            let options = [option("yes", "allow_once"), option("no", "reject_once")];
            let params = json!({ "sessionId": session, "toolCall": command("rm thing", "pending"), "options": options });
            return say(json!({ "id": 0, "method": "session/request_permission", "params": params }));
        }
        if mode == "run a command" {
            self.save(session, &command("sleep 300", "failed"));
            update(session, &command("sleep 300", "in_progress"));
            std::thread::sleep(Duration::from_millis(700));
            let mut sleep = std::process::Command::new("/bin/sleep");
            let child = sleep.arg("300").stdin(std::process::Stdio::null()).process_group(0).spawn().unwrap();
            self.log("pids", &format!("{} {}", std::process::id(), child.id()));
            self.command = Some(child);
            return;
        }
        update(session, &text("first "));
        if mode == "stop halfway" {
            return;
        }
        self.save(session, &text("first second"));
        if mode == "finish but do not say so" {
            return;
        }
        update(session, &text("second"));
        self.end("end_turn");
    }

    fn stop_command(&mut self) {
        if let Some(mut child) = self.command.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn request(&mut self, method: &str, id: &Value, params: &Value) {
        let fail = |code: i64, message: &str| {
            say(json!({ "id": id, "error": { "code": code, "message": message } }))
        };
        let session = &params["sessionId"];
        let known = session.is_string() && self.file("session", session).exists();
        let result = match method {
            "initialize" => json!({ "protocolVersion": 1 }),
            "session/new" | "session/fork" => {
                if method == "session/fork" {
                    self.log("forks", params["sessionId"].as_str().unwrap());
                }
                let session = json!(agent_hub::model::new_id());
                std::fs::write(self.file("session", &session), "").unwrap();
                self.log("opened", &format!("new {}", params["mcpServers"]));
                json!({ "sessionId": session })
            }
            "session/resume" if !known => return fail(-32603, "Failed to read session"),
            "session/resume" => {
                self.log("opened", &format!("resume {}", params["mcpServers"]));
                json!({})
            }
            "session/list" => {
                let row = json!({ "sessionId": "old", "cwd": params["cwd"], "title": "Fix it",
                    "updatedAt": "2026-01-02T03:04:05Z" });
                json!({ "sessions": [row] })
            }
            "session/load" if !known => return fail(-32002, "Session not found"),
            "session/load" if self.mode() == "unreadable" => return fail(-32603, "the history is damaged"),
            "session/load" => {
                let saved = std::fs::read_to_string(self.file("thread", session)).unwrap_or_default();
                saved.lines().for_each(|l| update(session, &serde_json::from_str(l).unwrap()));
                json!({})
            }
            "session/set_model" | "session/set_config_option" if params.to_string().contains("nonsense") => {
                return fail(-32602, "Unknown model ID: nonsense");
            }
            "session/prompt" => return self.turn(id, params),
            _ => {
                self.log("settings", &params.to_string());
                if let Some(choice) = params["modelId"].as_str().or(params["value"].as_str()) {
                    self.log("choices", choice);
                }
                json!({})
            }
        };
        say(json!({ "id": id, "result": result }));
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut fake =
        Fake { dir: std::env::var("FAKE_ANTIGRAVITY").unwrap().into(), prompt: None, command: None };
    fake.log("starts", &std::process::id().to_string());
    fake.log("args", &args.join(" "));
    if args.last().is_some_and(|a| a == "models") {
        return print!("Fetching...\nbig-high\tBig (High)\nbig-low\tBig (Low)\none\tOne\n");
    }
    for line in std::io::stdin().lock().lines() {
        let msg: Value = serde_json::from_str(&line.unwrap()).unwrap();
        match (msg["method"].as_str(), msg.get("id")) {
            (Some("session/cancel"), _) if fake.mode() == "ignore stop" => {}
            (Some("session/cancel"), _) => {
                fake.stop_command();
                fake.end("cancelled");
            }
            (Some(method), Some(id)) => fake.request(method, id, &msg["params"]),
            _ => fake.log("answers", &msg["result"]["outcome"].to_string()),
        }
    }
    fake.stop_command();
}
