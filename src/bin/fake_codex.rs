//! A pretend Codex for the crash tests. It keeps a history on disk, as Codex does, and logs every
//! prompt it receives and every command it runs.
//!
//! `FAKE_CODEX` names its folder. The `mode` file there says how the next prompt goes.

// Its command is left running on purpose, to see whether the daemon cleans up.
#![allow(clippy::zombie_processes)]

use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;

struct Fake {
    dir: PathBuf,
}

fn say(v: Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{v}").and_then(|()| out.flush());
}

fn notify(method: &str, params: Value) {
    say(json!({ "method": method, "params": params }));
}

impl Fake {
    fn log(&self, file: &str, line: &str) {
        let mut f = std::fs::File::options().create(true).append(true).open(self.dir.join(file)).unwrap();
        writeln!(f, "{line}").unwrap();
    }

    fn mode(&self) -> String {
        std::fs::read_to_string(self.dir.join("mode")).unwrap().trim().to_owned()
    }

    fn history(&self, thread: &str) -> Option<Value> {
        let text = std::fs::read_to_string(self.dir.join(format!("{thread}.json"))).ok()?;
        Some(serde_json::from_str(&text).unwrap())
    }

    fn save(&self, thread: &str, turn: &str, status: &str, items: Vec<Value>) {
        let mut turns = self.history(thread).map_or_else(Vec::new, |h| h.as_array().unwrap().clone());
        turns.retain(|t| t["id"] != turn);
        turns.push(json!({ "id": turn, "status": status, "error": null, "items": items }));
        std::fs::write(self.dir.join(format!("{thread}.json")), json!(turns).to_string()).unwrap();
    }

    fn turn(&self, id: &Value, p: &Value) {
        let (thread, prompt) = (p["threadId"].as_str().unwrap(), p["clientUserMessageId"].as_str().unwrap());
        // Read the mode first: tests change it as soon as they see the prompt logged.
        let mode = self.mode();
        self.log("prompts", prompt);
        if mode == "lose the prompt" {
            return;
        }
        if mode == "lose the prompt and die" {
            std::process::exit(1);
        }
        let turn = format!("turn-{}", uuid::Uuid::new_v4());
        let user = json!({ "type": "userMessage", "id": "u", "clientId": prompt, "content": [] });
        let message = |text: &str| json!({ "type": "agentMessage", "id": "m", "text": text });
        let at = |extra: Value| {
            let mut v = json!({ "threadId": thread, "turnId": turn, "itemId": "m" });
            v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            v
        };
        self.save(thread, &turn, "interrupted", vec![user.clone()]);
        if mode == "save but do not confirm" {
            return;
        }
        say(json!({ "id": id, "result": { "turn": { "id": turn } } }));
        self.log("commands", prompt);
        if mode == "subagent asks" {
            let child = json!({ "id": "child", "parentThreadId": thread });
            notify("thread/started", json!({ "thread": child }));
            let p = json!({ "threadId": "child", "turnId": "t", "itemId": "c", "command": "rm thing" });
            return say(json!({ "id": 7, "method": "item/commandExecution/requestApproval", "params": p }));
        }
        if mode == "ask" {
            let p = at(json!({ "command": "rm thing", "itemId": "c" }));
            return say(json!({ "id": 7, "method": "item/commandExecution/requestApproval", "params": p }));
        }
        if mode == "run a command" {
            let mut sleep = std::process::Command::new("/bin/sleep");
            let child = sleep.arg("300").stdin(std::process::Stdio::null()).process_group(0).spawn().unwrap();
            self.log("pids", &format!("{} {}", std::process::id(), child.id()));
            let c = json!({ "type": "commandExecution", "id": "c", "command": "sleep 300", "status": "inProgress" });
            return notify("item/started", at(json!({ "item": c })));
        }
        notify("item/started", at(json!({ "item": message("") })));
        notify("item/agentMessage/delta", at(json!({ "delta": "first " })));
        if mode == "stop halfway" {
            return self.save(thread, &turn, "interrupted", vec![user, message("")]);
        }
        let items = vec![user, message("first second")];
        self.save(thread, &turn, "completed", items);
        if mode == "finish but do not say so" {
            return;
        }
        notify("item/completed", at(json!({ "item": message("first second") })));
        notify("turn/completed", at(json!({ "turn": { "id": turn, "status": "completed" } })));
    }
}

fn main() {
    let fake = Fake { dir: std::env::var("FAKE_CODEX").unwrap().into() };
    fake.log("starts", &std::process::id().to_string());
    for line in std::io::stdin().lock().lines() {
        let msg: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let (id, p) = (&msg["id"], &msg["params"]);
        let thread = p["threadId"].as_str().unwrap_or_default();
        let missing = json!({ "id": id, "error": { "message": format!("thread not loaded: {thread}") } });
        match msg["method"].as_str().unwrap_or_default() {
            "initialized" => {}
            "thread/start" => {
                let thread = format!("thread-{}", uuid::Uuid::new_v4());
                say(json!({ "id": id, "result": { "thread": { "id": thread } } }));
            }
            "thread/fork" => {
                fake.log("forks", thread);
                let thread = format!("thread-{}", uuid::Uuid::new_v4());
                say(json!({ "id": id, "result": { "thread": { "id": thread } } }));
            }
            "thread/resume" if fake.history(thread).is_none() => say(missing),
            "thread/resume" => say(json!({ "id": id, "result": { "thread": { "id": thread } } })),
            // Two pages of each, in the mode for looking at old sessions.
            "model/list" => {
                let model =
                    |id: &str, hidden: bool| json!({ "model": id, "displayName": id, "hidden": hidden });
                say(json!({ "id": id, "result": { "data": [model("big", false), model("secret", true)] } }));
            }
            "account/rateLimits/read" => {
                say(json!({ "id": id, "error": { "message": "not signed in" } }));
            }
            "thread/list" => {
                let first = p["cursor"].is_null();
                let id_ = if first { "old" } else { "older" };
                let row =
                    json!({ "id": id_, "name": null, "preview": "Fix it\nnow", "cwd": "/w", "updatedAt": 7 });
                let next = first.then_some("more");
                say(json!({ "id": id, "result": { "data": [row], "nextCursor": next } }));
            }
            "thread/read" if fake.mode() == "import" => {
                let about = json!({ "id": thread, "name": "Fixes", "cwd": "/w", "turns": [] });
                say(json!({ "id": id, "result": { "thread": about } }));
            }
            "thread/turns/list" if fake.mode() == "import" => {
                let turns = fake.history(thread).unwrap();
                let at = p["cursor"].as_u64().unwrap_or(0);
                let next = (turns.as_array().unwrap().len() as u64 > at + 1).then_some(at + 1);
                say(json!({ "id": id, "result": { "data": [turns[at as usize]], "nextCursor": next } }));
            }
            "thread/turns/list" => {
                fake.log("lists", thread);
                let last = fake.history(thread).and_then(|t| t.as_array().unwrap().last().cloned());
                let last = last.filter(|_| fake.mode() == "finish");
                say(json!({ "id": id, "result": { "data": last.map_or(vec![], |t| vec![t]) } }));
            }
            "thread/read" if fake.mode() == "long history" => {
                let turns = fake.history(thread).unwrap();
                let thread = json!({ "turns": turns, "preview": "x".repeat(70 << 20) });
                say(json!({ "id": id, "result": { "thread": thread } }));
            }
            "thread/read" if fake.mode() == "unreadable" => {
                say(json!({ "id": id, "error": { "message": "the history is damaged" } }));
            }
            "thread/read" => match fake.history(thread) {
                Some(turns) => say(json!({ "id": id, "result": { "thread": { "turns": turns } } })),
                None => say(missing),
            },
            "turn/start" if p["model"] == "nonsense" => {
                say(json!({ "id": id, "error": { "message": "The 'nonsense' model is not supported" } }));
            }
            "turn/start" => {
                for choice in [&p["model"], &p["effort"]].into_iter().filter_map(Value::as_str) {
                    fake.log("choices", choice);
                }
                fake.turn(id, p);
            }
            "turn/steer" => {
                let prompt = p["clientUserMessageId"].as_str().unwrap();
                let mode = fake.mode();
                fake.log("prompts", prompt);
                let done = || {
                    let turn = json!({ "id": p["expectedTurnId"], "status": "completed" });
                    notify("turn/completed", json!({ "threadId": thread, "turn": turn }));
                };
                if mode == "join" {
                    fake.log("commands", prompt);
                    say(json!({ "id": id, "result": { "turnId": p["expectedTurnId"] } }));
                    let user = json!({ "type": "userMessage", "id": "v", "clientId": prompt, "content": [] });
                    let item = |item: Value| json!({ "threadId": thread, "turnId": p["expectedTurnId"], "item": item });
                    notify("item/completed", item(user));
                    let text = json!({ "type": "agentMessage", "id": "m", "text": "first second" });
                    notify("item/completed", item(text));
                    done();
                } else if mode == "next" {
                    done();
                    say(json!({ "id": id, "error": { "message": "no active turn to steer" } }));
                }
            }
            "turn/interrupt" => {
                say(json!({ "id": id, "result": {} }));
                if fake.mode() != "ignore stop" {
                    let turn = json!({ "id": p["turnId"], "status": "interrupted" });
                    notify("turn/completed", json!({ "threadId": thread, "turn": turn }));
                }
            }
            "thread/unsubscribe" => {
                fake.log("unsubscribed", thread);
                say(json!({ "id": id, "result": { "status": "unsubscribed" } }));
            }
            // An answer to our own question.
            "" => fake.log("answers", &msg["result"]["decision"].to_string()),
            _ => say(json!({ "id": id, "result": {} })),
        }
    }
}
