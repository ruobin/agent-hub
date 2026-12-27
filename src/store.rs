//! SQLite. One thread owns the connection, so writes are ordered and never block the runtime.

use crate::model::*;
use crate::process::ProcessId;
use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot};

/// Each entry takes the database one version further. Never change one that has shipped.
const MIGRATIONS: [&str; 11] = [
    "
CREATE TABLE thread (
  seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, cwd TEXT NOT NULL,
  model TEXT, effort TEXT, access TEXT NOT NULL, native_id TEXT,
  created_at INTEGER NOT NULL DEFAULT (unixepoch()));
CREATE TABLE turn (
  seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE,
  thread_id TEXT NOT NULL REFERENCES thread(id), prompt TEXT NOT NULL,
  status TEXT NOT NULL, native_id TEXT, error TEXT,
  created_at INTEGER NOT NULL DEFAULT (unixepoch()));
CREATE INDEX turn_by_thread ON turn(thread_id, seq);
CREATE INDEX turn_open ON turn(status) WHERE status IN ('queued', 'starting', 'running');
CREATE TABLE item (
  seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE,
  turn_id TEXT NOT NULL REFERENCES turn(id), native_id TEXT NOT NULL,
  kind TEXT NOT NULL, status TEXT NOT NULL, title TEXT NOT NULL, text TEXT NOT NULL,
  exit_code INTEGER, output_file TEXT, UNIQUE (turn_id, native_id));
CREATE TABLE item_chunk (seq INTEGER PRIMARY KEY, item_id TEXT NOT NULL, text TEXT NOT NULL);
CREATE INDEX chunk_by_item ON item_chunk(item_id, seq);
CREATE TABLE approval (
  seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE,
  turn_id TEXT NOT NULL REFERENCES turn(id), kind TEXT NOT NULL, detail TEXT NOT NULL,
  reason TEXT, status TEXT NOT NULL, decision TEXT);
CREATE INDEX approval_by_turn ON approval(turn_id);
",
    // `attempts` counts how often the prompt was sent. `stopping` means the user asked to stop it.
    "
ALTER TABLE turn ADD COLUMN attempts INTEGER NOT NULL DEFAULT 0;
ALTER TABLE turn ADD COLUMN stopping INTEGER NOT NULL DEFAULT 0;
CREATE TABLE agent_process (
  thread_id TEXT NOT NULL REFERENCES thread(id), pid INTEGER NOT NULL, started TEXT NOT NULL,
  PRIMARY KEY (thread_id, pid, started)) WITHOUT ROWID;
",
    // One agent process now serves all threads.
    "
CREATE TABLE process (
  pid INTEGER NOT NULL, started TEXT NOT NULL, PRIMARY KEY (pid, started)) WITHOUT ROWID;
INSERT OR IGNORE INTO process SELECT pid, started FROM agent_process;
DROP TABLE agent_process;
ALTER TABLE process RENAME TO agent_process;
",
    // Only unfinished items have chunks, so the table stays small, and an index doubled the writes.
    "DROP INDEX chunk_by_item;",
    "ALTER TABLE thread ADD COLUMN provider TEXT NOT NULL DEFAULT 'codex';",
    // Where the thread's own worktree is, as JSON.
    "ALTER TABLE thread ADD COLUMN worktree TEXT;",
    "
ALTER TABLE thread ADD COLUMN delegate INTEGER NOT NULL DEFAULT 0;
ALTER TABLE thread ADD COLUMN parent_turn TEXT REFERENCES turn(id);
CREATE INDEX thread_by_parent ON thread(parent_turn) WHERE parent_turn IS NOT NULL;
",
    // A delegated prompt starts with our own words, and the task follows after an empty line.
    "
ALTER TABLE turn ADD COLUMN ended_at INTEGER;
ALTER TABLE thread ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;
ALTER TABLE thread ADD COLUMN title TEXT;
UPDATE thread SET title = (
  SELECT substr(prompt, instr(prompt, char(10, 10)) + 2, 200) FROM turn WHERE thread_id = thread.id ORDER BY seq LIMIT 1)
WHERE parent_turn IS NOT NULL;
",
    // Subagents had no kind of their own.
    "
UPDATE item SET kind = 'agent', title = CASE WHEN title LIKE 'Agent: %' THEN substr(title, 8) ELSE title END
WHERE kind = 'other' AND (title = 'Agent' OR title LIKE 'Agent: %')
  AND turn_id IN (SELECT turn.id FROM turn JOIN thread ON thread.id = thread_id WHERE provider = 'claude');
UPDATE item SET kind = 'agent' WHERE kind = 'other' AND title = 'Run invoke_subagent'
  AND turn_id IN (SELECT turn.id FROM turn JOIN thread ON thread.id = thread_id WHERE provider = 'antigravity');
CREATE INDEX item_agent ON item(turn_id) WHERE kind = 'agent';
",
    "
ALTER TABLE item ADD COLUMN parent TEXT;
ALTER TABLE item ADD COLUMN started_at INTEGER;
ALTER TABLE item ADD COLUMN ended_at INTEGER;
",
    // What it was copied from, as JSON.
    "ALTER TABLE thread ADD COLUMN forked_from TEXT;",
];

/// Streamed text is shown at once, but may wait this long to be saved.
const SAVE_TEXT_AFTER: Duration = Duration::from_secs(2);
const MAX_UNSAVED: usize = 64 * 1024;

type Job = Box<dyn FnOnce(&mut Worker) + Send>;

struct Worker {
    conn: Connection,
    seq: u64,
    events: broadcast::Sender<Envelope>,
    /// Streamed text, by item. Any other write saves it too, and any read saves it first.
    unsaved: Vec<(String, String)>,
}

#[derive(Clone)]
pub struct Store {
    jobs: mpsc::Sender<Job>,
    events: broadcast::Sender<Envelope>,
}

/// A transaction. Its events go out only after it commits.
pub struct Tx<'a> {
    pub db: rusqlite::Transaction<'a>,
    events: Vec<(String, Event)>,
    /// Threads whose summary may be different now.
    changed: BTreeSet<String>,
}

/// Streamed pieces: sent out at once, and saved a little later.
#[derive(Default)]
pub struct Stream {
    text: Vec<(String, String)>,
    events: Vec<(String, Event)>,
}

impl Stream {
    pub fn text(&mut self, thread_id: &str, item_id: String, text: String) {
        self.text.push((item_id.clone(), text.clone()));
        self.emit(thread_id, Event::Text { item_id, text });
    }

    /// For what is not kept in the database.
    pub fn emit(&mut self, thread_id: &str, event: Event) {
        self.events.push((thread_id.to_owned(), event));
    }
}

impl Worker {
    fn write<T>(&mut self, f: impl FnOnce(&mut Tx) -> Result<T>) -> Result<T> {
        let (out, events) = {
            let mut tx = Tx { db: self.conn.transaction()?, events: Vec::new(), changed: BTreeSet::new() };
            // First, because finishing an item deletes its chunks.
            for (item_id, text) in &self.unsaved {
                let sql = "INSERT INTO item_chunk (item_id, text) VALUES (?1, ?2)";
                tx.db.execute(sql, [item_id, text])?;
            }
            let out = f(&mut tx)?;
            for id in std::mem::take(&mut tx.changed) {
                let summary = summary(&tx.db, &id)?;
                tx.emit(&id, Event::Thread { summary });
            }
            tx.db.commit()?;
            (out, tx.events)
        };
        self.unsaved.clear();
        self.send(events);
        Ok(out)
    }

    fn save_text(&mut self) -> Result<()> {
        if self.unsaved.is_empty() { Ok(()) } else { self.write(|_| Ok(())) }
    }

    fn send(&mut self, events: Vec<(String, Event)>) {
        for (thread_id, event) in events {
            self.seq += 1;
            let _ = self.events.send(Envelope { seq: self.seq, thread_id, event });
        }
    }
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let version = conn.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))? as usize;
        let Some(todo) = MIGRATIONS.get(version..) else {
            return Err(anyhow!("database version {version} is newer than this build supports"));
        };
        for (i, sql) in todo.iter().enumerate() {
            conn.execute_batch(&format!("BEGIN; {sql} PRAGMA user_version = {}; COMMIT;", version + i + 1))?;
        }
        let (events, _) = broadcast::channel(4096);
        let (jobs, mut queue) = mpsc::channel::<Job>(256);
        let mut worker = Worker { conn, seq: 0, events: events.clone(), unsaved: Vec::new() };
        std::thread::Builder::new().name("store".into()).spawn(move || {
            while let Some(job) = queue.blocking_recv() {
                job(&mut worker);
            }
            if let Err(e) = worker.save_text() {
                tracing::error!("could not save the last text: {e:#}");
            }
        })?;
        Ok(Self { jobs, events })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Envelope> {
        self.events.subscribe()
    }

    async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Worker) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (tx, rx) = oneshot::channel();
        let job: Job = Box::new(move |w| {
            let _ = tx.send(f(w));
        });
        self.jobs.send(job).await.map_err(|_| anyhow!("the store has stopped"))?;
        rx.await.map_err(|_| anyhow!("the store has stopped"))?
    }

    pub async fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Tx) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.run(move |w| w.write(f)).await
    }

    pub async fn stream(&self, f: impl FnOnce(&mut Stream) -> Result<()> + Send + 'static) -> Result<()> {
        let first = self
            .run(move |w| {
                let mut stream = Stream::default();
                f(&mut stream)?;
                let first = w.unsaved.is_empty() && !stream.text.is_empty();
                for (item_id, text) in stream.text {
                    match w.unsaved.iter_mut().find(|(id, _)| *id == item_id) {
                        Some((_, all)) => all.push_str(&text),
                        None => w.unsaved.push((item_id, text)),
                    }
                }
                w.send(stream.events);
                if w.unsaved.iter().map(|(_, text)| text.len()).sum::<usize>() > MAX_UNSAVED {
                    w.save_text()?;
                }
                Ok(first)
            })
            .await?;
        if first {
            let store = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(SAVE_TEXT_AFTER).await;
                if let Err(e) = store.run(Worker::save_text).await {
                    tracing::error!("could not save streamed text: {e:#}");
                }
            });
        }
        Ok(())
    }

    /// `f` also gets the number of the last event, which the data it reads already includes.
    pub async fn read<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection, u64) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.run(move |w| {
            w.save_text()?;
            f(&w.conn, w.seq)
        })
        .await
    }
}

impl Tx<'_> {
    pub fn emit(&mut self, thread_id: &str, event: Event) {
        self.events.push((thread_id.to_owned(), event));
    }

    /// Without telling clients about each thing that `f` saves. They hear of the thread's new summary.
    pub fn quietly<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        let before = self.events.len();
        let out = f(self);
        self.events.truncate(before);
        out
    }

    pub fn add_thread(&mut self, t: &Thread) -> Result<()> {
        let worktree = t.worktree.as_ref().map(serde_json::to_string).transpose()?;
        let forked_from = t.forked_from.as_ref().map(serde_json::to_string).transpose()?;
        self.db.execute(
            "INSERT INTO thread (id, cwd, model, effort, access, provider, worktree, delegate, parent_turn, title,
                                 forked_from)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                t.id,
                t.cwd,
                t.model,
                t.effort,
                t.access,
                t.provider,
                worktree,
                t.delegate,
                t.parent_turn,
                t.title,
                forked_from
            ],
        )?;
        self.changed.insert(t.id.clone());
        Ok(())
    }

    /// Hides a thread and those it delegated to from the list, or shows them again.
    pub fn archive(&mut self, id: &str, archived: bool) -> Result<()> {
        thread(&self.db, id)?.ok_or_else(|| anyhow!("no thread {id}"))?;
        let mut ids = vec![id.to_owned()];
        ids.extend(children(&self.db, id, None)?.into_iter().map(|c| c.thread.id));
        for id in ids {
            let sql = "SELECT EXISTS (SELECT 1 FROM turn WHERE thread_id = ?1
                       AND status IN ('queued', 'starting', 'running'))";
            if archived && self.db.query_row(sql, [&id], |r| r.get(0))? {
                bail!("thread {} is working; stop it first", id.get(..8).unwrap_or(&id));
            }
            self.set_archived(&id, archived)?;
        }
        Ok(())
    }

    pub fn set_model(&mut self, id: &str, model: Option<&str>, effort: Option<&str>) -> Result<()> {
        let sql = "UPDATE thread SET model = ?2, effort = ?3 WHERE id = ?1";
        self.db.execute(sql, params![id, model, effort])?;
        self.changed.insert(id.to_owned());
        Ok(())
    }

    pub fn set_archived(&mut self, id: &str, archived: bool) -> Result<()> {
        let sql = "UPDATE thread SET archived = ?2 WHERE id = ?1 AND archived <> ?2";
        if self.db.execute(sql, params![id, archived])? > 0 {
            self.changed.insert(id.to_owned());
        }
        Ok(())
    }

    pub fn save_turn(&mut self, t: &Turn) -> Result<()> {
        self.db.execute(
            "INSERT INTO turn (id, thread_id, prompt, status, native_id, error, created_at, ended_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT (id) DO UPDATE SET status = ?4, native_id = ?5, error = ?6, ended_at = ?8",
            params![t.id, t.thread_id, t.prompt, t.status, t.native_id, t.error, t.created_at, t.ended_at],
        )?;
        self.changed.insert(t.thread_id.clone());
        self.emit(&t.thread_id, Event::Turn { turn: t.clone() });
        Ok(())
    }

    /// Saves the item. Once it is over, its text is final and the chunks go.
    pub fn save_item(&mut self, thread_id: &str, i: &Item) -> Result<()> {
        self.db.execute(
            "INSERT INTO item (id, turn_id, native_id, kind, status, title, text, exit_code, output_file, parent,
                               started_at, ended_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT (id) DO UPDATE SET status = ?5, title = ?6, text = ?7, exit_code = ?8, output_file = ?9,
               ended_at = ?12",
            params![
                i.id,
                i.turn_id,
                i.native_id,
                i.kind,
                i.status,
                i.title,
                i.text,
                i.exit_code,
                i.output_file,
                i.parent,
                i.started_at,
                i.ended_at
            ],
        )?;
        if i.status != ItemStatus::InProgress {
            self.db.execute("DELETE FROM item_chunk WHERE item_id = ?1", [&i.id])?;
        }
        if i.kind == ItemKind::Agent {
            self.changed.insert(thread_id.to_owned());
        }
        self.emit(thread_id, Event::Item { item: i.clone() });
        Ok(())
    }

    pub fn save_approval(&mut self, thread_id: &str, a: &Approval) -> Result<()> {
        self.db.execute(
            "INSERT INTO approval (id, turn_id, kind, detail, reason, status, decision)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (id) DO UPDATE SET status = ?6, decision = ?7",
            params![a.id, a.turn_id, a.kind, a.detail, a.reason, a.status, a.decision],
        )?;
        self.changed.insert(thread_id.to_owned());
        self.emit(thread_id, Event::Approval { approval: a.clone() });
        Ok(())
    }

    /// End a turn, along with anything in it still open.
    pub fn end_turn(&mut self, turn: &mut Turn, status: TurnStatus, error: Option<String>) -> Result<()> {
        for mut item in items(&self.db, &turn.id)? {
            if item.status == ItemStatus::InProgress {
                item.status = ItemStatus::Interrupted;
                item.ended_at = item.started_at.map(|_| now());
                self.save_item(&turn.thread_id, &item)?;
            }
        }
        for mut approval in approvals(&self.db, &turn.id)? {
            approval.status = ApprovalStatus::Expired;
            self.save_approval(&turn.thread_id, &approval)?;
        }
        (turn.status, turn.error, turn.ended_at) = (status, error, Some(now()));
        self.save_turn(turn)
    }
}

const THREAD: &str = "SELECT id, cwd, model, effort, access, native_id, provider, worktree, delegate, parent_turn, title, forked_from FROM thread";
const TURN: &str = "SELECT id, thread_id, prompt, status, native_id, error, created_at, ended_at FROM turn";
const APPROVAL: &str = "SELECT id, turn_id, kind, detail, reason, status, decision FROM approval";

fn from_json<T: serde::de::DeserializeOwned>(r: &Row, column: usize) -> rusqlite::Result<Option<T>> {
    let text: Option<String> = r.get(column)?;
    text.map(|t| serde_json::from_str(&t))
        .transpose()
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(column, rusqlite::types::Type::Text, e.into()))
}

fn thread_row(r: &Row) -> rusqlite::Result<Thread> {
    Ok(Thread {
        id: r.get(0)?,
        cwd: r.get(1)?,
        model: r.get(2)?,
        effort: r.get(3)?,
        access: r.get(4)?,
        native_id: r.get(5)?,
        provider: r.get(6)?,
        worktree: from_json(r, 7)?,
        delegate: r.get(8)?,
        parent_turn: r.get(9)?,
        title: r.get(10)?,
        forked_from: from_json(r, 11)?,
    })
}

fn turn_row(r: &Row) -> rusqlite::Result<Turn> {
    Ok(Turn {
        id: r.get(0)?,
        thread_id: r.get(1)?,
        prompt: r.get(2)?,
        status: r.get(3)?,
        native_id: r.get(4)?,
        error: r.get(5)?,
        created_at: r.get(6)?,
        ended_at: r.get(7)?,
    })
}

fn approval_row(r: &Row) -> rusqlite::Result<Approval> {
    Ok(Approval {
        id: r.get(0)?,
        turn_id: r.get(1)?,
        kind: r.get(2)?,
        detail: r.get(3)?,
        reason: r.get(4)?,
        status: r.get(5)?,
        decision: r.get(6)?,
    })
}

pub fn thread(db: &Connection, id: &str) -> Result<Option<Thread>> {
    Ok(db.query_row(&format!("{THREAD} WHERE id = ?1"), [id], thread_row).optional()?)
}

pub fn turn(db: &Connection, id: &str) -> Result<Option<Turn>> {
    Ok(db.query_row(&format!("{TURN} WHERE id = ?1"), [id], turn_row).optional()?)
}

/// The turn that a prompt was added to while it ran, and the prompt's text.
pub fn added_to(db: &Connection, id: &str) -> Result<Option<(Turn, String)>> {
    let sql = "SELECT turn_id, text FROM item WHERE id = ?1 AND kind = 'prompt'";
    let found = db.query_row(sql, [id], |r| Ok((r.get::<_, String>(0)?, r.get(1)?))).optional()?;
    let Some((turn_id, text)) = found else { return Ok(None) };
    Ok(turn(db, &turn_id)?.map(|t| (t, text)))
}

/// Whether an agent has taken up any prompt of this thread.
pub fn has_history(db: &Connection, thread_id: &str) -> Result<bool> {
    let sql = "SELECT EXISTS (SELECT 1 FROM turn WHERE thread_id = ?1 AND native_id IS NOT NULL)";
    Ok(db.query_row(sql, [thread_id], |r| r.get(0))?)
}

pub fn queued_turns(db: &Connection, thread_id: &str) -> Result<Vec<Turn>> {
    let sql = format!("{TURN} WHERE thread_id = ?1 AND status = 'queued' ORDER BY seq");
    Ok(db.prepare(&sql)?.query_map([thread_id], turn_row)?.collect::<rusqlite::Result<_>>()?)
}

/// Turns handed to an agent that no longer runs.
pub fn abandoned_turns(db: &Connection, thread_id: &str) -> Result<Vec<Turn>> {
    let sql = format!("{TURN} WHERE thread_id = ?1 AND status IN ('starting', 'running') ORDER BY seq");
    Ok(db.prepare(&sql)?.query_map([thread_id], turn_row)?.collect::<rusqlite::Result<_>>()?)
}

pub fn threads_with_open_turns(db: &Connection) -> Result<Vec<String>> {
    let sql = "SELECT DISTINCT thread_id FROM turn WHERE status IN ('queued', 'starting', 'running')";
    Ok(db.prepare(sql)?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
}

/// A delegated thread and its latest turn.
pub struct Child {
    pub thread: Thread,
    pub turn: Option<Turn>,
    pub items: Vec<Item>,
    pub open_approvals: usize,
}

/// The threads that a thread delegated to, in one of its turns or in all.
pub fn children(db: &Connection, parent: &str, turn: Option<&str>) -> Result<Vec<Child>> {
    let sql = format!(
        "{THREAD} WHERE parent_turn IN (SELECT id FROM turn WHERE thread_id = ?1)
         AND (?2 IS NULL OR parent_turn = ?2) ORDER BY seq"
    );
    let threads: Vec<Thread> =
        db.prepare(&sql)?.query_map(params![parent, turn], thread_row)?.collect::<rusqlite::Result<_>>()?;
    let mut last = db.prepare(&format!("{TURN} WHERE thread_id = ?1 ORDER BY seq DESC LIMIT 1"))?;
    let read = |thread: Thread| {
        let turn = last.query_row([&thread.id], turn_row).optional()?;
        let (items, open_approvals) = match &turn {
            Some(t) => (items(db, &t.id)?, approvals(db, &t.id)?.len()),
            None => (vec![], 0),
        };
        Ok(Child { thread, turn, items, open_approvals })
    };
    threads.into_iter().map(read).collect()
}

/// The turn that a thread's agent is working on.
pub fn current_turn(db: &Connection, thread_id: &str) -> Result<Option<String>> {
    let sql = "SELECT id FROM turn WHERE thread_id = ?1 AND status IN ('starting', 'running')";
    Ok(db.query_row(sql, [thread_id], |r| r.get(0)).optional()?)
}

/// How many threads a turn has delegated to.
pub fn count_delegated(db: &Connection, turn_id: &str) -> Result<u32> {
    Ok(db.query_row("SELECT count(*) FROM thread WHERE parent_turn = ?1", [turn_id], |r| r.get(0))?)
}

/// How many delegated threads are at work, whoever started them.
pub fn running_delegated(db: &Connection) -> Result<u32> {
    let sql = "SELECT count(DISTINCT thread.id) FROM thread JOIN turn ON turn.thread_id = thread.id
               WHERE parent_turn IS NOT NULL AND turn.status IN ('queued', 'starting', 'running')";
    Ok(db.query_row(sql, [], |r| r.get(0))?)
}

/// Another thread at work in this folder or below it.
pub fn busy_in(db: &Connection, path: &str, except: &str) -> Result<Option<String>> {
    let sql = "SELECT thread.id FROM thread JOIN turn ON turn.thread_id = thread.id
               WHERE turn.status IN ('queued', 'starting', 'running') AND thread.id <> ?2
                 AND (cwd = ?1 OR substr(cwd, 1, length(?1) + 1) = ?1 || '/') LIMIT 1";
    Ok(db.query_row(sql, [path, except], |r| r.get(0)).optional()?)
}

/// Agent processes, and what they started, that may still be running.
pub fn processes(db: &Connection) -> Result<Vec<ProcessId>> {
    let mut q = db.prepare("SELECT pid, started FROM agent_process")?;
    let rows = q.query_map([], |r| Ok(ProcessId { pid: r.get(0)?, started: r.get(1)? }))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Forgets the `old` ones that are not in `new`, and records the rest.
pub fn update_processes(db: &Connection, old: &[ProcessId], new: &[ProcessId]) -> Result<()> {
    for p in old.iter().filter(|p| !new.contains(p)) {
        db.execute("DELETE FROM agent_process WHERE pid = ?1 AND started = ?2", params![p.pid, p.started])?;
    }
    for p in new.iter().filter(|p| !old.contains(p)) {
        let sql = "INSERT OR IGNORE INTO agent_process (pid, started) VALUES (?1, ?2)";
        db.execute(sql, params![p.pid, p.started])?;
    }
    Ok(())
}

/// A turn's items. Text still streaming is put together from its chunks.
pub fn items(db: &Connection, turn_id: &str) -> Result<Vec<Item>> {
    let mut q = db.prepare_cached(
        "SELECT id, turn_id, native_id, kind, status, title,
                text || coalesce((SELECT group_concat(text, '' ORDER BY seq) FROM item_chunk WHERE item_id = item.id), ''),
                exit_code, output_file, parent, started_at, ended_at
         FROM item WHERE turn_id = ?1 ORDER BY seq",
    )?;
    let rows = q.query_map([turn_id], |r| {
        Ok(Item {
            id: r.get(0)?,
            turn_id: r.get(1)?,
            native_id: r.get(2)?,
            kind: r.get(3)?,
            status: r.get(4)?,
            title: r.get(5)?,
            text: r.get(6)?,
            exit_code: r.get(7)?,
            output_file: r.get(8)?,
            parent: r.get(9)?,
            started_at: r.get(10)?,
            ended_at: r.get(11)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// A turn's unanswered approvals.
fn approvals(db: &Connection, turn_id: &str) -> Result<Vec<Approval>> {
    let mut q =
        db.prepare_cached(&format!("{APPROVAL} WHERE turn_id = ?1 AND status = 'open' ORDER BY seq"))?;
    Ok(q.query_map([turn_id], approval_row)?.collect::<rusqlite::Result<_>>()?)
}

/// An approval and the thread it belongs to.
pub fn approval(db: &Connection, id: &str) -> Result<Option<(Approval, String)>> {
    let Some(a) = db.query_row(&format!("{APPROVAL} WHERE id = ?1"), [id], approval_row).optional()? else {
        return Ok(None);
    };
    let thread_id = db.query_row("SELECT thread_id FROM turn WHERE id = ?1", [&a.turn_id], |r| r.get(0))?;
    Ok(Some((a, thread_id)))
}

/// The latest turns, or those before the turn `before`. At most `limit` turns and about `bytes` of
/// text, but always one turn, and every turn that is not over.
pub fn page(
    db: &Connection,
    thread_id: &str,
    before: Option<&str>,
    limit: usize,
    bytes: usize,
) -> Result<Page> {
    let seq_of = |id: &str| {
        let sql = "SELECT seq FROM turn WHERE id = ?1 AND thread_id = ?2";
        let seq: Option<i64> = db.query_row(sql, [id, thread_id], |r| r.get(0)).optional()?;
        seq.ok_or_else(|| anyhow!("thread {thread_id} has no turn {id}"))
    };
    let before = before.map(seq_of).transpose()?.unwrap_or(i64::MAX);
    let mut q = db.prepare(&format!("{TURN} WHERE thread_id = ?1 AND seq < ?2 ORDER BY seq DESC"))?;
    let (mut found, mut size, mut more) = (Vec::new(), 0, false);
    for turn in q.query_map(params![thread_id, before], turn_row)? {
        let turn = turn?;
        let may_leave_out = !found.is_empty() && turn.status.is_over();
        if may_leave_out && found.len() >= limit {
            more = true;
            break;
        }
        let items = items(db, &turn.id)?;
        size += turn.prompt.len() + items.iter().map(|i| i.title.len() + i.text.len()).sum::<usize>();
        if may_leave_out && size > bytes {
            more = true;
            break;
        }
        found.push((turn, items));
    }
    found.reverse();
    let (turns, items): (Vec<_>, Vec<_>) = found.into_iter().unzip();
    Ok(Page { turns, items: items.into_iter().flatten().collect(), more })
}

/// A thread and its latest turns, limited as in `page`.
pub fn snapshot(db: &Connection, seq: u64, id: &str, limit: usize, bytes: usize) -> Result<Snapshot> {
    let thread = thread(db, id)?.ok_or_else(|| anyhow!("no thread {id}"))?;
    let Page { turns, items, more } = page(db, id, None, limit, bytes)?;
    let delegated = children(db, id, None)?
        .into_iter()
        .filter_map(|c| {
            let turn = c.turn.filter(|t| !t.status.is_over())?;
            Some(approvals(db, &turn.id).map(|a| (c.thread, a)))
        })
        .collect::<Result<_>>()?;
    let mut open = Vec::new();
    for t in &turns {
        open.extend(approvals(db, &t.id)?);
    }
    Ok(Snapshot { seq, thread, turns, items, approvals: open, delegated, more })
}

pub fn summary(db: &Connection, id: &str) -> Result<ThreadSummary> {
    let thread = thread(db, id)?.ok_or_else(|| anyhow!("no thread {id}"))?;
    let sql = "SELECT archived, created_at, (SELECT thread_id FROM turn WHERE id = parent_turn),
                 coalesce(title, (SELECT substr(prompt, 1, 1000) FROM turn WHERE thread_id = thread.id
                                  ORDER BY seq LIMIT 1), '')
               FROM thread WHERE id = ?1";
    let (archived, created_at, parent, named): (_, _, _, String) =
        db.prepare_cached(sql)?.query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
    // Prompts may be waiting behind the turn at work.
    let sql = "SELECT id, status, error, coalesce(ended_at, created_at) FROM turn WHERE thread_id = ?1
               ORDER BY status IN ('starting', 'running') DESC, seq DESC LIMIT 1";
    let turn: Option<(String, _, _, _)> = db
        .prepare_cached(sql)?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .optional()?;
    let approvals = turn.as_ref().map(|t| approvals(db, &t.0)).transpose()?.unwrap_or_default();
    let (status, error, updated_at) = turn.map_or((None, None, created_at), |(_, s, e, at)| (Some(s), e, at));
    // One that the user did not allow never started.
    let sql = "SELECT count(*), coalesce(sum(item.status = 'in_progress'), 0) FROM turn
               JOIN item ON item.turn_id = turn.id
               WHERE thread_id = ?1 AND item.kind = 'agent' AND item.status <> 'declined'";
    let subagents = db
        .prepare_cached(sql)?
        .query_row([id], |r| Ok(Subagents { total: r.get(0)?, working: r.get(1)? }))?;
    Ok(ThreadSummary {
        thread,
        title: title(&named),
        status,
        error,
        approvals,
        archived,
        created_at,
        updated_at,
        parent,
        subagents,
    })
}

/// Who started whom, from the thread that nobody delegated down to all that came of it.
pub fn graph(db: &Connection, thread_id: &str) -> Result<Graph> {
    let mut root = thread_id.to_owned();
    let above = "SELECT turn.thread_id FROM thread JOIN turn ON turn.id = parent_turn WHERE thread.id = ?1";
    while let Some(parent) = db.query_row(above, [&root], |r| r.get(0)).optional()? {
        root = parent;
    }
    let mut graph = Graph { nodes: Vec::new() };
    // A thread, and the node that started it.
    let mut open = vec![(root, None)];
    while let Some((id, parent)) = open.pop() {
        open.extend(add_thread(db, &mut graph.nodes, &id, parent)?);
    }
    Ok(graph)
}

/// Adds a thread and its provider's subagents. Returns the threads that it delegated to.
fn add_thread(
    db: &Connection,
    nodes: &mut Vec<Node>,
    id: &str,
    parent: Option<String>,
) -> Result<Vec<(String, Option<String>)>> {
    let s = summary(db, id)?;
    let turns = turns(db, id)?;
    let status = match s.status {
        _ if !s.approvals.is_empty() => NodeStatus::NeedsYou,
        Some(status) => turn_status(status),
        None => NodeStatus::Waiting,
    };
    let provider = s.thread.provider;
    nodes.push(Node {
        id: id.to_owned(),
        parent,
        kind: NodeKind::Thread,
        thread: id.to_owned(),
        provider,
        title: s.title,
        status,
        started_at: turns.first().map(|t| t.created_at).filter(|at| *at > 0),
        ended_at: turns.last().and_then(|t| t.ended_at).filter(|_| s.status.is_some_and(|s| s.is_over())),
    });
    // One that the user did not allow never started.
    let mut agents = db.prepare_cached(
        "SELECT id, native_id, parent, title, status, started_at, ended_at FROM item
         WHERE turn_id = ?1 AND kind = 'agent' AND status <> 'declined' ORDER BY seq",
    )?;
    let mut delegated = db.prepare_cached("SELECT id FROM thread WHERE parent_turn = ?1 ORDER BY seq")?;
    let mut busy = Vec::new();
    for turn in turns {
        let agents: Vec<(Node, String, Option<String>)> = agents
            .query_map([&turn.id], |r| {
                let node = Node {
                    id: r.get(0)?,
                    parent: None,
                    kind: NodeKind::Agent,
                    thread: id.to_owned(),
                    provider,
                    title: title(&r.get::<_, String>(3)?),
                    status: agent_status(provider, r.get(4)?),
                    started_at: r.get(5)?,
                    ended_at: r.get(6)?,
                };
                Ok((node, r.get(1)?, r.get(2)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let threads: Vec<String> =
            delegated.query_map([&turn.id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        if !agents.is_empty() || !threads.is_empty() {
            busy.push((turn, agents, threads));
        }
    }
    let several = busy.len() > 1;
    let mut children = Vec::new();
    for (turn, agents, threads) in busy {
        let from = if several { turn.id.clone() } else { id.to_owned() };
        if several {
            nodes.push(Node {
                id: turn.id,
                parent: Some(id.to_owned()),
                kind: NodeKind::Turn,
                thread: id.to_owned(),
                provider,
                title: title(&turn.prompt),
                status: turn_status(turn.status),
                started_at: Some(turn.created_at).filter(|at| *at > 0),
                ended_at: turn.ended_at,
            });
        }
        let mut ids = HashMap::new();
        for (mut node, native_id, parent) in agents {
            // Its parent came first, or else is not known.
            let parent = parent.and_then(|p| ids.get(&p).cloned());
            node.parent = Some(parent.unwrap_or_else(|| from.clone()));
            if node.status == NodeStatus::Started {
                node.ended_at = None;
            }
            ids.insert(native_id, node.id.clone());
            nodes.push(node);
        }
        children.extend(threads.into_iter().map(|t| (t, Some(from.clone()))));
    }
    // The last one is taken first.
    children.reverse();
    Ok(children)
}

fn turn_status(status: TurnStatus) -> NodeStatus {
    match status {
        TurnStatus::Queued => NodeStatus::Waiting,
        TurnStatus::Starting | TurnStatus::Running => NodeStatus::Working,
        TurnStatus::Completed => NodeStatus::Done,
        TurnStatus::Failed => NodeStatus::Failed,
        TurnStatus::Interrupted => NodeStatus::Stopped,
        TurnStatus::NeedsReview => NodeStatus::Unclear,
    }
}

fn agent_status(provider: Provider, status: ItemStatus) -> NodeStatus {
    match status {
        ItemStatus::Failed => NodeStatus::Failed,
        // The others do not tell when it ends.
        _ if provider != Provider::Claude => NodeStatus::Started,
        ItemStatus::InProgress => NodeStatus::Working,
        ItemStatus::Completed => NodeStatus::Done,
        ItemStatus::Interrupted | ItemStatus::Declined => NodeStatus::Stopped,
    }
}

/// The threads that are archived, or those that are not.
pub fn list(db: &Connection, archived: bool) -> Result<Vec<ThreadSummary>> {
    let ids: Vec<String> = db
        .prepare("SELECT id FROM thread WHERE archived = ?1 ORDER BY seq")?
        .query_map([archived], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    ids.iter().map(|id| summary(db, id)).collect()
}

/// The threads that have a session of this provider, by its ID.
pub fn by_session(db: &Connection, provider: Provider) -> Result<HashMap<String, String>> {
    let sql = "SELECT native_id, id FROM thread WHERE provider = ?1 AND native_id IS NOT NULL ORDER BY seq";
    let rows = db
        .prepare(sql)?
        .query_map([provider], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

pub fn turns(db: &Connection, thread_id: &str) -> Result<Vec<Turn>> {
    let sql = format!("{TURN} WHERE thread_id = ?1 ORDER BY seq");
    Ok(db.prepare(&sql)?.query_map([thread_id], turn_row)?.collect::<rusqlite::Result<_>>()?)
}

pub fn worktrees(db: &Connection) -> Result<Vec<Worktree>> {
    let sql = format!("{THREAD} WHERE worktree IS NOT NULL");
    let threads: Vec<Thread> =
        db.prepare(&sql)?.query_map([], thread_row)?.collect::<rusqlite::Result<_>>()?;
    Ok(threads.into_iter().filter_map(|t| t.worktree).collect())
}

pub fn item_file(db: &Connection, id: &str) -> Result<Option<String>> {
    let found = db.query_row("SELECT output_file FROM item WHERE id = ?1", [id], |r| r.get(0)).optional()?;
    found.ok_or_else(|| anyhow!("no item {id}"))
}

/// Finds the one ID that starts with `prefix`, so people need not type all of it.
pub fn find_id(db: &Connection, table: &str, prefix: &str) -> Result<String> {
    // `table` is always a literal from our own code.
    let sql = format!("SELECT id FROM {table} WHERE substr(id, 1, length(?1)) = ?1 LIMIT 2");
    let found: Vec<String> =
        db.prepare(&sql)?.query_map([prefix], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    match <[String; 1]>::try_from(found) {
        Ok([id]) if !prefix.is_empty() => Ok(id),
        Err(v) if v.is_empty() => Err(anyhow!("no {table} starts with \"{prefix}\"")),
        _ => Err(anyhow!("more than one {table} starts with \"{prefix}\"")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn text_is_shown_at_once_and_saved_soon() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let store = Store::open(&path).unwrap();
        let mut events = store.subscribe();
        let on_disk = || {
            let sql = "SELECT count(*), coalesce(group_concat(text, '|' ORDER BY seq), '') FROM item_chunk";
            let db = Connection::open(&path).unwrap();
            db.query_row(sql, [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))).unwrap()
        };
        for piece in ["a", "b"] {
            store
                .stream(move |s| {
                    s.text("t", "i".into(), piece.into());
                    Ok(())
                })
                .await
                .unwrap();
            assert!(matches!(events.recv().await.unwrap().event, Event::Text { text, .. } if text == piece));
        }
        assert_eq!(on_disk().0, 0);
        tokio::time::sleep(SAVE_TEXT_AFTER + Duration::from_millis(300)).await;
        assert_eq!(on_disk(), (1, "ab".into()));

        // A failed write keeps it, and a read includes it without waiting.
        let more = |s: &mut Stream| {
            s.text("t", "i".into(), "c".into());
            Ok(())
        };
        store.stream(more).await.unwrap();
        assert!(store.write(|_| Err::<(), _>(anyhow!("no"))).await.is_err());
        assert_eq!(on_disk().0, 1);
        store.read(|_, _| Ok(())).await.unwrap();
        assert_eq!(on_disk(), (2, "ab|c".into()));
    }

    #[test]
    fn an_older_database_gets_titles_and_keeps_its_threads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(&MIGRATIONS[..7].concat()).unwrap();
        db.execute_batch(
            "PRAGMA user_version = 7;
             INSERT INTO thread (id, cwd, access) VALUES ('a', '/', 'full');
             INSERT INTO turn (id, thread_id, prompt, status) VALUES ('t', 'a', char(10) || ' Fix it ' || char(10) || 'now', 'completed');
             INSERT INTO thread (id, cwd, access, parent_turn) VALUES ('b', '/', 'full', 't');
             INSERT INTO turn (id, thread_id, prompt, status) VALUES ('u', 'b', 'Another agent.' || char(10, 10) || 'Review it' || char(10) || 'well', 'completed');
             INSERT INTO thread (id, cwd, access) VALUES ('c', '/', 'full');",
        )
        .unwrap();
        drop(db);
        drop(Store::open(&path).unwrap());
        let list = list(&Connection::open(&path).unwrap(), false).unwrap();
        let titles: Vec<_> = list.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, ["Fix it", "Review it", ""]);
        assert!(list.iter().all(|t| t.updated_at >= t.created_at && t.created_at > 0));
        assert_eq!((list[1].parent.as_deref(), list[2].status), (Some("a"), None));
    }

    #[test]
    fn the_graph_is_the_whole_tree_from_any_of_its_threads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        drop(Store::open(&path).unwrap());
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "INSERT INTO thread (id, cwd, access, provider) VALUES ('a', '/', 'full', 'claude');
             INSERT INTO turn (id, thread_id, prompt, status) VALUES
               ('a1', 'a', 'first', 'completed'), ('a2', 'a', 'alone', 'completed'), ('a3', 'a', 'third', 'running');
             INSERT INTO item (id, turn_id, native_id, kind, status, title, text) VALUES
               ('i', 'a1', 'i', 'agent', 'completed', 'helper', ''),
               ('no', 'a1', 'no', 'agent', 'declined', 'refused', '');
             INSERT INTO thread (id, cwd, access, provider, parent_turn) VALUES
               ('b', '/', 'full', 'codex', 'a1'), ('c', '/', 'full', 'codex', 'a3');
             INSERT INTO turn (id, thread_id, prompt, status) VALUES ('b1', 'b', 'review', 'failed');
             INSERT INTO item (id, turn_id, native_id, kind, status, title, text) VALUES
               ('j', 'b1', 'j', 'agent', 'completed', 'its own', '');",
        )
        .unwrap();
        for from in ["a", "b", "c"] {
            let nodes = graph(&db, from).unwrap().nodes;
            let all: Vec<_> = nodes.iter().map(|n| (n.id.as_str(), n.parent.as_deref(), n.status)).collect();
            use NodeStatus::*;
            let want = [
                ("a", None, Working),
                // Only the prompts that started something.
                ("a1", Some("a"), Done),
                ("i", Some("a1"), Done),
                ("a3", Some("a"), Working),
                ("b", Some("a1"), Failed),
                // Codex does not tell how it went on.
                ("j", Some("b"), Started),
                ("c", Some("a3"), Waiting),
            ];
            assert_eq!(all, want);
        }
    }
}
