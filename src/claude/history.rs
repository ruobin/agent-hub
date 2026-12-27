//! Claude's transcripts: one JSON object per line, in the order things happened.

use super::ClaudeConfig;
use super::protocol::{finish_tool, text_id, text_item, tool_item};
use crate::agent::{AgentItem, Found, PastSession, PastTurn};
use crate::model::{ItemKind, ItemStatus, Session, Thread, TurnStatus, seconds, title};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, ErrorKind, Seek, SeekFrom};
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
        Some(path) => {
            let mut found = read(BufReader::new(File::open(&path)?), &id)?;
            if let Found::Turn { items, .. } = &mut found {
                add_nested(items, &nested(&path));
            }
            Ok(found)
        }
        None => Ok(Found::NoThread),
    })
    .await?
}

/// A subagent that another subagent started. The transcript of the session does not mention it.
struct Nested {
    id: String,
    parent: String,
    title: String,
}

/// Claude describes each subagent in a file of its own. They are only an extra, so what cannot be
/// read is left out. Each comes after its parent.
fn nested(transcript: &Path) -> Vec<Nested> {
    let Ok(files) = std::fs::read_dir(transcript.with_extension("").join("subagents")) else { return vec![] };
    let mut all = Vec::new();
    for file in files.flatten() {
        let name = file.file_name().to_string_lossy().into_owned();
        let Some(agent) = name.strip_prefix("agent-").and_then(|n| n.strip_suffix(".meta.json")) else {
            continue;
        };
        let about = std::fs::read(file.path()).ok().and_then(|f| serde_json::from_slice::<Value>(&f).ok());
        let changed = file.metadata().and_then(|m| m.modified()).ok();
        all.extend(about.map(|about| (about["spawnDepth"].as_u64(), changed, agent.to_owned(), about)));
    }
    all.sort_by_key(|a| (a.0, a.1));
    let ids: HashMap<_, _> =
        all.iter().filter_map(|(_, _, agent, v)| Some((agent.as_str(), v["toolUseId"].as_str()?))).collect();
    let nested = |v: &Value| {
        Some(Nested {
            id: v["toolUseId"].as_str()?.to_owned(),
            parent: (*ids.get(v["parentAgentId"].as_str()?)?).to_owned(),
            title: v["description"].as_str().unwrap_or("Agent").to_owned(),
        })
    };
    all.iter().filter_map(|a| nested(&a.3)).collect()
}

fn add_nested(items: &mut Vec<AgentItem>, nested: &[Nested]) {
    for n in nested {
        let Some(at) = items.iter().position(|i| i.native_id == n.parent) else { continue };
        let mut item = text_item(n.id.clone(), ItemKind::Agent, None);
        item.title = n.title.clone();
        item.parent = Some(n.parent.clone());
        // How it ended is not in the file. It cannot have gone on without its parent.
        item.status = items[at].status;
        // After those that the same one started before.
        let after = items[at + 1..].iter().take_while(|i| i.parent.is_some()).count();
        items.insert(at + 1 + after, item);
    }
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

/// How far into a file to look for its first prompt, and how much of its end to read for a title.
const HEAD: u64 = 8 * 1024 * 1024;
const TAIL: u64 = 256 * 1024;

/// Every session in Claude's folder that has a prompt.
pub async fn sessions(config: &ClaudeConfig) -> Result<Vec<Session>> {
    let projects = config.config_dir.join("projects");
    tokio::task::spawn_blocking(move || {
        let mut all = Vec::new();
        let projects = match std::fs::read_dir(projects) {
            Ok(dirs) => dirs,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(all),
            Err(e) => return Err(e).context("cannot read Claude's history"),
        };
        for dir in projects {
            let Ok(files) = std::fs::read_dir(dir?.path()) else { continue };
            for file in files {
                let path = file?.path();
                if path.extension().is_some_and(|e| e == "jsonl") {
                    // One that cannot be read must not hide the others.
                    match about(&path) {
                        Ok(session) => all.extend(session),
                        Err(e) => tracing::warn!("cannot read {}: {e:#}", path.display()),
                    }
                }
            }
        }
        Ok(all)
    })
    .await?
}

fn about(path: &Path) -> Result<Option<Session>> {
    use std::io::Read;
    let Some(id) = path.file_stem().and_then(|s| s.to_str()) else { return Ok(None) };
    let mut file = File::open(path)?;
    let meta = file.metadata()?;
    let (mut cwd, mut scripted, mut first) = (None, false, None);
    for line in BufReader::new((&mut file).take(HEAD)).split(b'\n') {
        let Ok(line) = serde_json::from_slice::<Value>(&line?) else { continue };
        if cwd.is_none() {
            cwd = line["cwd"].as_str().map(str::to_owned);
        }
        scripted |= line["entrypoint"].as_str().is_some_and(|e| e.starts_with("sdk"));
        if let Some(prompt) = prompt(&line) {
            first = Some(prompt);
            break;
        }
    }
    let (Some(first), Some(cwd)) = (first, cwd) else { return Ok(None) };
    file.seek(SeekFrom::Start(meta.len().saturating_sub(TAIL)))?;
    let mut end = Vec::new();
    file.take(TAIL).read_to_end(&mut end)?;
    let mut named = Named::default();
    end.split(|b| *b == b'\n').filter_map(|l| serde_json::from_slice(l).ok()).for_each(|l| named.see(&l));
    let changed = meta.modified()?.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let title = title(&named.best().unwrap_or(first));
    Ok(Some(Session { id: id.to_owned(), title, cwd, updated_at: changed, scripted, thread: None }))
}

/// The names a session got. Claude repeats them near the end of the file.
#[derive(Default)]
struct Named {
    by_user: Option<String>,
    by_claude: Option<String>,
}

impl Named {
    fn see(&mut self, line: &Value) {
        let text = |key: &str| line[key].as_str().filter(|t| !t.trim().is_empty()).map(str::to_owned);
        match line["type"].as_str() {
            Some("custom-title") => self.by_user = text("customTitle").or(self.by_user.take()),
            Some("ai-title") => self.by_claude = text("aiTitle").or(self.by_claude.take()),
            _ => {}
        }
    }

    fn best(self) -> Option<String> {
        self.by_user.or(self.by_claude)
    }
}

/// What is between `<name>` and `</name>`.
fn tag<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let (_, rest) = text.split_once(&format!("<{name}>"))?;
    Some(rest.split_once(&format!("</{name}>")).map_or(rest, |(inside, _)| inside).trim())
}

/// What a person, or a program in their place, asked for. `None` for all else, much of which also
/// has the type "user".
fn prompt(line: &Value) -> Option<String> {
    let ours = |key: &str| line[key] == true;
    if line["type"] != "user" || ours("isSidechain") || ours("isMeta") || ours("isCompactSummary") {
        return None;
    }
    let content = &line["message"]["content"];
    let text = match content.as_str() {
        Some(text) => text.to_owned(),
        None => {
            let part = |b: &Value| match b["type"].as_str() {
                Some("text") => b["text"].as_str().map(str::to_owned),
                Some("image") => Some("[image]".into()),
                Some("document") => Some("[document]".into()),
                _ => None,
            };
            content.as_array()?.iter().filter_map(part).collect::<Vec<_>>().join("\n\n")
        }
    };
    let mut text = text.trim();
    // Notes from the program around Claude, before the user's words.
    while let Some((_, rest)) =
        text.strip_prefix("<system-reminder>").and_then(|t| t.split_once("</system-reminder>"))
    {
        text = rest.trim();
    }
    if text.starts_with("<command-name>") || text.starts_with("<command-message>") {
        let (name, args) = (tag(text, "command-name")?, tag(text, "command-args").unwrap_or_default());
        return Some(format!("{name} {args}").trim().to_owned());
    }
    if text.starts_with("<bash-input>") {
        return tag(text, "bash-input").map(|command| format!("! {command}"));
    }
    let not_asked =
        ["<task-notification>", "<local-command-", "<bash-stdout>", "<bash-stderr>", "[Request interrupted"];
    if text.is_empty() || not_asked.iter().any(|start| text.starts_with(start)) {
        return None;
    }
    Some(text.to_owned())
}

/// All of a session, to show it here.
pub async fn session(config: &ClaudeConfig, id: &str) -> Result<PastSession> {
    let (dir, id) = (config.config_dir.clone(), id.to_owned());
    tokio::task::spawn_blocking(move || {
        let path = find(&dir, &id)?.context("Claude no longer has this session")?;
        let mut session = read_all(BufReader::new(File::open(&path)?))?;
        let nested = nested(&path);
        session.turns.iter_mut().for_each(|t| add_nested(&mut t.items, &nested));
        Ok(session)
    })
    .await?
}

struct Open {
    turn: Turn,
    native_id: String,
    prompt: String,
    created_at: i64,
    ended_at: i64,
}

impl Open {
    fn end(self) -> PastTurn {
        let Found::Turn { status, error, items } = self.turn.end() else { unreachable!("a turn") };
        let (native_id, prompt, created_at, ended_at) =
            (self.native_id, self.prompt, self.created_at, self.ended_at);
        PastTurn { native_id, prompt, created_at, ended_at, status, error, items }
    }
}

fn read_all(file: impl BufRead) -> Result<PastSession> {
    let (mut cwd, mut named) = (None, Named::default());
    let (mut turns, mut open): (Vec<PastTurn>, Option<Open>) = (Vec::new(), None);
    for line in file.split(b'\n') {
        // A program that is still writing may have written only half of the last line.
        let Ok(line) = serde_json::from_slice::<Value>(&line?) else { continue };
        named.see(&line);
        // Claude looks for a session by the folder it began in.
        if cwd.is_none() {
            cwd = line["cwd"].as_str().map(str::to_owned);
        }
        if !is_message(&line) || line["isSidechain"] == true {
            continue;
        }
        let at = line["timestamp"].as_str().and_then(seconds);
        if let Some(prompt) = prompt(&line) {
            turns.extend(open.take().map(Open::end));
            let at = at.unwrap_or_default();
            let native_id = line["uuid"].as_str().unwrap_or_default().to_owned();
            open = Some(Open { turn: Turn::default(), native_id, prompt, created_at: at, ended_at: at });
        } else if let Some(open) = &mut open {
            open.ended_at = at.unwrap_or(open.ended_at);
            // The rest of what is not a prompt changes nothing, and the turn goes on.
            open.turn.add(&line);
        }
    }
    turns.extend(open.map(Open::end));
    let cwd = cwd.context("the session has no folder")?;
    Ok(PastSession { cwd, title: named.best().map(|t| title(&t)), turns })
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

    #[test]
    fn finds_subagents_of_subagents() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("s/subagents");
        std::fs::create_dir_all(&folder).unwrap();
        let save = |agent: &str, about: Value| {
            std::fs::write(folder.join(format!("agent-{agent}.meta.json")), about.to_string()).unwrap();
        };
        save("c", json!({ "description": "third", "toolUseId": "3", "parentAgentId": "b", "spawnDepth": 3 }));
        save(
            "b",
            json!({ "description": "second", "toolUseId": "2", "parentAgentId": "a", "spawnDepth": 2 }),
        );
        save("a", json!({ "description": "first", "toolUseId": "1", "spawnDepth": 1 }));
        std::fs::write(folder.join("agent-d.meta.json"), "{").unwrap();
        let mut items = vec![
            text_item("1".into(), ItemKind::Agent, Some(String::new())),
            text_item("m".into(), ItemKind::Message, Some("hi".into())),
        ];
        add_nested(&mut items, &nested(&dir.path().join("s.jsonl")));
        let found: Vec<_> = items.iter().map(|i| (i.native_id.as_str(), i.parent.as_deref())).collect();
        assert_eq!(found, [("1", None), ("2", Some("1")), ("3", Some("2")), ("m", None)]);
        assert_eq!(items[2].status, ItemStatus::Completed);
    }

    #[test]
    fn reads_a_whole_session() {
        let user = |id: &str, text: &str, second: u32| {
            json!({ "type": "user", "uuid": id, "cwd": "/w",
            "timestamp": format!("2026-12-27T00:00:{second:02}.5Z"), "message": { "content": text } })
        };
        let answer = |id: &str, second: u32| {
            let mut line = said(id, "end_turn", json!({ "type": "text", "text": id }));
            line["timestamp"] = json!(format!("2026-12-27T00:00:{second:02}Z"));
            line
        };
        let mut meta = user("x", "Caveat", 0);
        meta["isMeta"] = json!(true);
        let lines = [
            json!({ "type": "mode", "cwd": "/start" }),
            meta,
            user("a", "<command-name>/review</command-name>\n<command-args>the app</command-args>", 1),
            bash("t1"),
            result("t1", "hi", false),
            answer("one", 5),
            // Claude goes on by itself after this.
            user("b", "<task-notification>done</task-notification>", 6),
            answer("two", 7),
            json!({ "type": "ai-title", "aiTitle": "By Claude" }),
            user("c", "<system-reminder>note</system-reminder>\nand now?", 8),
            bash("t2"),
            user("d", "[Request interrupted by user]", 9),
            json!({ "type": "custom-title", "customTitle": "By me" }),
        ];
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        let all = read_all(format!("{text}{{\"type\":\"us").as_bytes()).unwrap();
        assert_eq!((all.cwd.as_str(), all.title.as_deref()), ("/start", Some("By me")));
        let prompts: Vec<_> =
            all.turns.iter().map(|t| (t.native_id.as_str(), t.prompt.as_str(), t.status)).collect();
        assert_eq!(
            prompts,
            [("a", "/review the app", TurnStatus::Completed), ("c", "and now?", TurnStatus::Interrupted)]
        );
        assert_eq!(all.turns[0].items.len(), 3);
        assert_eq!(all.turns[0].ended_at - all.turns[0].created_at, 6);
    }
}
