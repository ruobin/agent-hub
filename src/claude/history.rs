//! Claude's transcripts: one JSON object per line, in the order things happened.

use super::ClaudeConfig;
use super::protocol::{finish_tool, text_id, text_item, tool_item};
use crate::agent::{AgentItem, Found};
use crate::model::{ItemKind, ItemStatus, Thread, TurnStatus};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, ErrorKind};
use std::path::{Path, PathBuf};

/// Claude names the folder after the working folder, so look for the file in all of them.
fn find(config_dir: &Path, session: &str) -> Result<Option<PathBuf>> {
    let projects = match std::fs::read_dir(config_dir.join("projects")) {
        Ok(dirs) => dirs,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).context("cannot read Claude's history"),
    };
    for dir in projects {
        let file = dir?.path().join(format!("{session}.jsonl"));
        if file.try_exists()? {
            return Ok(Some(file));
        }
    }
    Ok(None)
}

fn is_message(line: &Value) -> bool {
    line["type"] == "user" || line["type"] == "assistant"
}

/// Whether Claude can resume this session.
pub fn exists(config_dir: &Path, session: &str) -> Result<bool> {
    let Some(path) = find(config_dir, session)? else { return Ok(false) };
    for line in BufReader::new(File::open(path)?).split(b'\n') {
        if serde_json::from_slice(&line?).is_ok_and(|l| is_message(&l)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Reads what became of a prompt. Call this only once Claude is gone.
pub async fn find_prompt(config: &ClaudeConfig, thread: &Thread, message_id: &str) -> Result<Found> {
    let session = thread.native_id.clone().context("Claude never opened the thread")?;
    let (dir, id) = (config.config_dir.clone(), message_id.to_owned());
    tokio::task::spawn_blocking(move || match find(&dir, &session)? {
        Some(path) => read(BufReader::new(File::open(path)?), &id),
        None => Ok(Found::NoThread),
    })
    .await?
}

fn read(file: impl BufRead, id: &str) -> Result<Found> {
    let (mut any, mut damaged) = (false, false);
    let mut turn: Option<Turn> = None;
    for line in file.split(b'\n') {
        let line = line?;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(line) = serde_json::from_slice::<Value>(&line) else {
            damaged = true;
            continue;
        };
        if !is_message(&line) || line["isSidechain"] == true {
            continue;
        }
        any = true;
        match &mut turn {
            Some(turn) => {
                if !turn.add(&line) {
                    break;
                }
            }
            None if line["uuid"] == id => turn = Some(Turn::default()),
            None => {}
        }
    }
    match turn {
        Some(turn) => Ok(turn.end()),
        // The damaged part may have been the prompt.
        None if damaged => bail!("Claude's transcript is damaged"),
        None if any => Ok(Found::NoPrompt),
        None => Ok(Found::NoThread),
    }
}

#[derive(Default)]
struct Turn {
    items: Vec<AgentItem>,
    /// Blocks seen so far of each of Claude's messages.
    blocks: HashMap<String, u64>,
    /// Claude's last words, if nothing followed them.
    answered: bool,
    error: Option<String>,
    /// Tools whose results came after Claude last spoke.
    last_results: Vec<String>,
}

impl Turn {
    /// Returns whether the turn goes on after this line.
    fn add(&mut self, line: &Value) -> bool {
        let content = &line["message"]["content"];
        let blocks = content.as_array().map_or(&[][..], Vec::as_slice);
        if line["type"] == "user" {
            let results: Vec<_> = blocks.iter().filter(|b| b["type"] == "tool_result").collect();
            for block in &results {
                let id = block["tool_use_id"].as_str().unwrap_or_default();
                if let Some(item) = self.items.iter_mut().find(|i| i.native_id == id) {
                    finish_tool(item, block);
                    self.last_results.push(id.to_owned());
                }
            }
            if !results.is_empty() {
                self.answered = false;
            }
            // Anything else a person wrote is the next prompt, or a note that they stopped this one.
            let from_claude_code = line["isMeta"] == true || line["isCompactSummary"] == true;
            if !results.is_empty() || from_claude_code {
                return true;
            }
            let text = content.as_str().or_else(|| blocks.first()?["text"].as_str());
            if text.is_some_and(|t| t.starts_with("[Request interrupted")) {
                self.answered = false;
            }
            return false;
        }
        self.last_results.clear();
        let message = line["message"]["id"].as_str().unwrap_or_default();
        let count = self.blocks.entry(message.to_owned()).or_default();
        for block in blocks {
            let index = line["apiBlockIndex"].as_u64().unwrap_or(*count);
            *count += 1;
            let text = |key: &str| block[key].as_str().unwrap_or_default().to_owned();
            let item = match block["type"].as_str() {
                Some("text") => Some((ItemKind::Message, text("text"))),
                Some("thinking") => Some((ItemKind::Reasoning, text("thinking"))),
                _ => None,
            };
            self.answered = false;
            if let Some((kind, text)) = item {
                self.answered = kind == ItemKind::Message
                    && !matches!(line["message"]["stop_reason"].as_str(), None | Some("tool_use"));
                if line["isApiErrorMessage"] == true {
                    self.error = Some(text.clone());
                } else {
                    self.error = None;
                }
                if !text.is_empty() {
                    self.items.push(text_item(text_id(message, index), kind, Some(text)));
                }
            } else if block["type"] == "tool_use" {
                self.items.extend(tool_item(block));
            }
        }
        true
    }

    fn end(mut self) -> Found {
        let status = match (&self.error, self.answered) {
            (Some(_), _) => TurnStatus::Failed,
            (None, true) => TurnStatus::Completed,
            (None, false) => TurnStatus::Interrupted,
        };
        for item in &mut self.items {
            // Claude notes a tool that it had to stop as one that failed.
            let cut_off = item.status == ItemStatus::Failed && self.last_results.contains(&item.native_id);
            if item.status == ItemStatus::InProgress || (cut_off && status == TurnStatus::Interrupted) {
                item.status = ItemStatus::Interrupted;
            }
        }
        Found::Turn { status, error: self.error, items: self.items }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn said(message: &str, stop: &str, block: Value) -> Value {
        json!({ "type": "assistant", "message": { "id": message, "stop_reason": stop, "content": [block] } })
    }

    fn result(id: &str, text: &str, failed: bool) -> Value {
        let block = json!({ "type": "tool_result", "tool_use_id": id, "content": text, "is_error": failed });
        json!({ "type": "user", "uuid": id, "message": { "content": [block] } })
    }

    fn bash(id: &str) -> Value {
        said(
            "m",
            "tool_use",
            json!({ "type": "tool_use", "id": id, "name": "Bash", "input": { "command": id } }),
        )
    }

    fn prompt(id: &str) -> Value {
        json!({ "type": "user", "uuid": id, "message": { "content": [{ "type": "text", "text": "do it" }] } })
    }

    fn found(lines: &[Value], id: &str) -> (TurnStatus, Vec<AgentItem>) {
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        match read(text.as_bytes(), id).unwrap() {
            Found::Turn { status, items, .. } => (status, items),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn reads_only_the_turn_asked_for() {
        let text = |text: &str| json!({ "type": "text", "text": text });
        let mut lines = vec![
            json!({ "type": "queue-operation" }),
            prompt("one"),
            said("m", "tool_use", text("starting")),
            bash("t1"),
            bash("t2"),
            result("t1", "Exit code 2\nno such file", true),
            result("t2", "hi", false),
            said("n", "end_turn", text("done")),
            prompt("two"),
            bash("t3"),
        ];
        let (status, items) = found(&lines, "one");
        assert_eq!(status, TurnStatus::Completed);
        let ids: Vec<_> = items.iter().map(|i| i.native_id.as_str()).collect();
        assert_eq!(ids, ["m:0", "t1", "t2", "n:0"]);
        assert_eq!((items[1].exit_code, items[1].output.as_deref()), (Some(2), Some("no such file")));
        assert_eq!((items[2].exit_code, items[2].status), (Some(0), ItemStatus::Completed));

        // Cut off while a command ran, and then with Claude's note about it.
        assert_eq!(found(&lines, "two").0, TurnStatus::Interrupted);
        lines.push(result("t3", "it was stopped", true));
        let (status, items) = found(&lines, "two");
        assert_eq!((status, items[0].status), (TurnStatus::Interrupted, ItemStatus::Interrupted));
    }

    #[test]
    fn a_damaged_transcript_never_proves_that_a_prompt_is_absent() {
        let good = format!("{}\n", prompt("one"));
        assert!(matches!(read(good.as_bytes(), "two").unwrap(), Found::NoPrompt));
        assert!(matches!(read(&b"{\"type\":\"mode\"}\n"[..], "two").unwrap(), Found::NoThread));
        assert!(read(format!("{good}{{\"type\":\"us").as_bytes(), "two").is_err());
        assert!(read(format!("{{\"ty\n{good}").as_bytes(), "one").is_ok());
    }
}
