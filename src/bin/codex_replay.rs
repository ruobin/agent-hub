//! Stands in for `codex` in tests by playing back a recorded session.
//!
//! `CODEX_REPLAY` names the recording. A recording can hold several runs of Codex; the file named by
//! `CODEX_REPLAY_RUNS` counts how many have been played. With `CODEX_REPLAY_IGNORE_STOP` set, it
//! never answers `turn/interrupt`.

use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};

/// Requests in the recordings that agent-hub does not send. T3 stopped commands one by one, before the
/// turn ended; agent-hub stops them all afterwards, with `CLEAN`.
const NOT_SENT: [&str; 3] = ["config/read", "thread/name/set", "thread/backgroundTerminals/terminate"];
const CLEAN: &str = "thread/backgroundTerminals/clean";

fn say(v: &Value) {
    let mut out = std::io::stdout().lock();
    // Codex's reader may be gone during shutdown, which is not our concern.
    let _ = writeln!(out, "{v}").and_then(|()| out.flush());
}

fn hear() -> Option<Value> {
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(1..) => Some(serde_json::from_str(&line).expect("agent-hub sent bad JSON")),
        _ => None,
    }
}

fn main() {
    let text = std::fs::read_to_string(std::env::var("CODEX_REPLAY").unwrap()).unwrap();
    let runs = std::env::var("CODEX_REPLAY_RUNS").unwrap();
    let run: usize = std::fs::read_to_string(&runs).ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    std::fs::write(&runs, (run + 1).to_string()).unwrap();

    let steps: Vec<Value> = text.lines().skip(1).map(|l| serde_json::from_str(l).unwrap()).collect();
    let mut parts = steps.split(|s| s["type"] == "runtime_exit").filter(|p| !p.is_empty());
    let steps = parts.nth(run).unwrap_or_else(|| panic!("the recording has no run {run}"));

    let mut skipped = HashSet::new();
    let mut ids: HashMap<String, Value> = HashMap::new();
    for step in steps {
        let mut frame = step["frame"].clone();
        let id = frame["id"].to_string();
        let method = frame["method"].as_str().unwrap_or_default().to_owned();
        if step["type"] == "emit_inbound" {
            if method.is_empty() {
                if skipped.contains(&id) {
                    continue;
                }
                frame["id"] = ids[&id].clone();
            }
            say(&frame);
            continue;
        }
        if NOT_SENT.contains(&method.as_str()) {
            skipped.insert(id);
            continue;
        }
        let Some(got) = hear() else { return };
        let sent = got["method"].as_str().unwrap_or_default();
        assert_eq!(sent, method, "agent-hub sent the wrong message");
        if method == "turn/interrupt" && std::env::var_os("CODEX_REPLAY_IGNORE_STOP").is_some() {
            break;
        }
        if method.is_empty() {
            assert_eq!(
                (&got["id"], &got["result"]["decision"]),
                (&frame["id"], &frame["result"]["decision"])
            );
        } else {
            ids.insert(id, got["id"].clone());
        }
    }
    // Like Codex, stay until stdin closes.
    while let Some(got) = hear() {
        assert_eq!(got["method"], CLEAN, "agent-hub sent more than was recorded");
        say(&json!({ "id": got["id"], "result": {} }));
    }
}
