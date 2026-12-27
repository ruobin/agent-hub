//! A pretend Claude for the crash tests. Like Claude, it keeps a transcript on disk and carries on
//! when its stdin closes. It logs every prompt it receives and every command it runs.
//!
//! `FAKE_CLAUDE` names its folder. The `mode` file there says how the next prompt goes.

// Its command is left running on purpose, to see whether the daemon cleans up.
#![allow(clippy::zombie_processes)]

use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::time::Duration;

struct Fake {
    dir: PathBuf,
    session: String,
}

fn say(v: Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{v}").and_then(|()| out.flush());
}

fn stream(event: Value) {
    say(json!({ "type": "stream_event", "event": event, "parent_tool_use_id": null }));
}

fn text(message: &str, text: &str) -> Value {
    json!({
        "type": "assistant",
        "parent_tool_use_id": null,
        "message": { "id": message, "stop_reason": "end_turn", "content": [{ "type": "text", "text": text }] },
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

    fn transcript(&self) -> PathBuf {
        self.dir.join("projects/some-folder").join(format!("{}.jsonl", self.session))
    }

    fn save(&self, line: &Value) {
        std::fs::create_dir_all(self.transcript().parent().unwrap()).unwrap();
        let mut f = std::fs::File::options().create(true).append(true).open(self.transcript()).unwrap();
        f.write_all(format!("{line}\n").as_bytes()).unwrap();
    }

    fn turn(&self, msg: &Value) {
        // Read the mode first: tests change it as soon as they see the prompt logged.
        let mode = self.mode();
        let id = msg["uuid"].as_str().unwrap();
        self.log("prompts", id);
        match mode.as_str() {
            "lose the prompt" => return,
            "lose the prompt and die" => std::process::exit(1),
            _ => self.save(msg),
        }
        if mode == "save but do not confirm" {
            return;
        }
        if mode == "next" {
            // Too late for the turn that runs, so this one follows it.
            say(
                json!({ "type": "result", "subtype": "success", "is_error": false, "terminal_reason": "completed" }),
            );
        }
        let mut echo = msg.clone();
        echo["isReplay"] = json!(true);
        say(echo);
        self.log("commands", id);
        let bash = |command: &str| {
            let block =
                json!({ "type": "tool_use", "id": "t", "name": "Bash", "input": { "command": command } });
            let message = json!({ "id": "m", "stop_reason": "tool_use", "content": [block] });
            json!({ "type": "assistant", "parent_tool_use_id": null, "message": message })
        };
        if mode == "subagents" {
            // Both are announced, and then the first one ends.
            let start = |id: &str| json!({ "type": "tool_use", "id": id, "name": "Agent", "input": { "description": id } });
            for id in ["one", "two"] {
                let message = json!({ "id": id, "stop_reason": "tool_use", "content": [start(id)] });
                say(json!({ "type": "assistant", "parent_tool_use_id": null, "message": message }));
            }
            // The second one starts another, and says something that is not for us.
            let message = json!({ "id": "n", "content": [start("three"), { "type": "text", "text": "hm" }] });
            say(json!({ "type": "assistant", "parent_tool_use_id": "two", "message": message }));
            let end = json!({ "type": "tool_result", "tool_use_id": "one", "content": "found it" });
            return say(
                json!({ "type": "user", "parent_tool_use_id": null, "message": { "content": [end] } }),
            );
        }
        if mode == "ask" {
            say(bash("rm thing"));
            let always = |kind: &str| json!({ "type": kind, "destination": "localSettings" });
            let request = json!({
                "subtype": "can_use_tool", "tool_name": "Bash", "input": { "command": "rm thing" },
                "permission_suggestions": [always("addRules"), always("setMode")],
            });
            return say(json!({ "type": "control_request", "request_id": "q", "request": request }));
        }
        if mode == "run a command" {
            self.save(&bash("sleep 300"));
            say(bash("sleep 300"));
            // Claude announces a command well before it starts it.
            std::thread::sleep(Duration::from_millis(700));
            let mut sleep = std::process::Command::new("/bin/sleep");
            let child = sleep.arg("300").stdin(std::process::Stdio::null()).process_group(0).spawn().unwrap();
            return self.log("pids", &format!("{} {}", std::process::id(), child.id()));
        }
        // Someone else's words and results, which must not be taken for ours.
        say(
            json!({ "type": "assistant", "parent_tool_use_id": "sub", "message": text("s", "sub")["message"] }),
        );
        stream(json!({ "type": "message_start", "message": { "id": "m" } }));
        stream(json!({ "type": "content_block_start", "index": 0 }));
        let delta = json!({ "type": "text_delta", "text": "first " });
        stream(json!({ "type": "content_block_delta", "index": 0, "delta": delta }));
        if mode == "stop halfway" || mode == "carry on" {
            return;
        }
        self.save(&text("m", "first second"));
        if mode == "finish but do not say so" {
            return;
        }
        say(text("m", "first second"));
        say(
            json!({ "type": "result", "subtype": "success", "is_error": false, "terminal_reason": "completed" }),
        );
    }

    fn control(&self, msg: &Value) {
        let mut reply = json!({});
        match msg["request"]["subtype"].as_str().unwrap() {
            // What Claude does when the prompt is still waiting.
            "interrupt" if self.mode() == "lose the prompt" => {
                let last = std::fs::read_to_string(self.dir.join("prompts")).unwrap();
                reply = json!({ "still_queued": [], "cancelled": [last.lines().last().unwrap()] });
            }
            "interrupt" if self.mode() == "ignore stop" => return,
            "initialize" => {
                let model =
                    |id: &str, older: bool| json!({ "value": id, "displayName": id, "overflow": older });
                reply =
                    json!({ "models": [model("default", false), model("big", false), model("old", true)] });
            }
            "set_model" if msg["request"]["model"] == "nonsense" => {
                return say(json!({
                    "type": "control_response",
                    "response": {
                        "subtype": "error", "request_id": msg["request_id"], "error": "Model 'nonsense' not found",
                    },
                }));
            }
            "set_model" => self.log("choices", msg["request"]["model"].as_str().unwrap()),
            "apply_flag_settings" => {
                self.log("choices", msg["request"]["settings"]["effortLevel"].as_str().unwrap_or("none"));
            }
            "get_usage" => {
                self.log("usage", &std::process::id().to_string());
                let limit = json!({ "utilization": 40, "resets_at": null });
                let limits = json!({ "five_hour": limit, "seven_day": limit });
                reply = json!({ "subscription_type": "pro", "rate_limits_available": true, "rate_limits": limits });
            }
            "interrupt" => say(json!({
                "type": "result", "subtype": "error_during_execution", "is_error": true,
                "terminal_reason": "aborted_tools",
            })),
            _ => {}
        }
        say(json!({
            "type": "control_response",
            "response": { "subtype": "success", "request_id": msg["request_id"], "response": reply },
        }));
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let after = |name: &str| args.iter().position(|a| a == name).map(|i| args[i + 1].clone());
    let session = after("--session-id").or_else(|| after("--resume")).unwrap();
    let fake = Fake { dir: std::env::var("FAKE_CLAUDE").unwrap().into(), session };
    fake.log("starts", &std::process::id().to_string());
    fake.log("args", &args[1..].join(" "));
    let has = |name: &str| args.iter().any(|a| a == name);
    if has("--fork-session") {
        fake.log("forks", &after("--resume").unwrap());
    }
    if fake.mode() == "start a server and die" {
        // Like an MCP server, it is in Claude's own process group.
        let mut server = std::process::Command::new("/bin/sleep");
        let child = server.arg("300").stdin(std::process::Stdio::null()).spawn().unwrap();
        fake.log("pids", &format!("{} {}", std::process::id(), child.id()));
        std::process::exit(1);
    }
    if fake.transcript().exists() != (has("--resume") && !has("--fork-session")) {
        eprintln!("this session ID is in use, or unknown");
        std::process::exit(1);
    }
    for line in std::io::stdin().lock().lines() {
        let msg: Value = serde_json::from_str(&line.unwrap()).unwrap();
        match msg["type"].as_str().unwrap() {
            "user" => fake.turn(&msg),
            "control_request" => fake.control(&msg),
            _ => fake.log("answers", &msg["response"]["response"].to_string()),
        }
    }
    match fake.mode().as_str() {
        "carry on" => {
            std::thread::sleep(Duration::from_millis(500));
            fake.save(&text("m", "first and last"));
        }
        // Claude waits for its command, however long that takes.
        "run a command" => std::thread::sleep(Duration::from_secs(300)),
        _ => {}
    }
}
