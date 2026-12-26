//! SQLite. One thread owns the connection, so writes are ordered and never block the runtime.

use crate::model::*;
use crate::process::ProcessId;
use anyhow::{Context, Result, anyhow};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::path::Path;
use tokio::sync::{broadcast, mpsc, oneshot};

/// Each entry takes the database one version further. Never change one that has shipped.
const MIGRATIONS: [&str; 3] = [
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
];

type Job = Box<dyn FnOnce(&mut Worker) + Send>;

struct Worker {
    conn: Connection,
    seq: u64,
    events: broadcast::Sender<Envelope>,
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
        let mut worker = Worker { conn, seq: 0, events: events.clone() };
        std::thread::Builder::new().name("store".into()).spawn(move || {
            while let Some(job) = queue.blocking_recv() {
                job(&mut worker);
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
        self.run(move |w| {
            let mut tx = Tx { db: w.conn.transaction()?, events: Vec::new() };
            let out = f(&mut tx)?;
            tx.db.commit()?;
            for (thread_id, event) in tx.events {
                w.seq += 1;
                let _ = w.events.send(Envelope { seq: w.seq, thread_id, event });
            }
            Ok(out)
        })
        .await
    }

    /// `f` also gets the number of the last event, which the data it reads already includes.
    pub async fn read<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection, u64) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.run(move |w| f(&w.conn, w.seq)).await
    }
}

impl Tx<'_> {
    pub fn emit(&mut self, thread_id: &str, event: Event) {
        self.events.push((thread_id.to_owned(), event));
    }

    pub fn save_turn(&mut self, t: &Turn) -> Result<()> {
        self.db.execute(
            "INSERT INTO turn (id, thread_id, prompt, status, native_id, error)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (id) DO UPDATE SET status = ?4, native_id = ?5, error = ?6",
            params![t.id, t.thread_id, t.prompt, t.status, t.native_id, t.error],
        )?;
        self.emit(&t.thread_id, Event::Turn { turn: t.clone() });
        Ok(())
    }

    /// Saves the item. Once it is over, its text is final and the chunks go.
    pub fn save_item(&mut self, thread_id: &str, i: &Item) -> Result<()> {
        self.db.execute(
            "INSERT INTO item (id, turn_id, native_id, kind, status, title, text, exit_code, output_file)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT (id) DO UPDATE SET status = ?5, title = ?6, text = ?7, exit_code = ?8, output_file = ?9",
            params![i.id, i.turn_id, i.native_id, i.kind, i.status, i.title, i.text, i.exit_code, i.output_file],
        )?;
        if i.status != ItemStatus::InProgress {
            self.db.execute("DELETE FROM item_chunk WHERE item_id = ?1", [&i.id])?;
        }
        self.emit(thread_id, Event::Item { item: i.clone() });
        Ok(())
    }

    pub fn append_text(&mut self, thread_id: &str, item_id: &str, text: String) -> Result<()> {
        self.db.execute("INSERT INTO item_chunk (item_id, text) VALUES (?1, ?2)", [item_id, &text])?;
        self.emit(thread_id, Event::Text { item_id: item_id.to_owned(), text });
        Ok(())
    }

    pub fn save_approval(&mut self, thread_id: &str, a: &Approval) -> Result<()> {
        self.db.execute(
            "INSERT INTO approval (id, turn_id, kind, detail, reason, status, decision)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (id) DO UPDATE SET status = ?6, decision = ?7",
            params![a.id, a.turn_id, a.kind, a.detail, a.reason, a.status, a.decision],
        )?;
        self.emit(thread_id, Event::Approval { approval: a.clone() });
        Ok(())
    }

    /// End a turn, along with anything in it still open.
    pub fn end_turn(&mut self, turn: &mut Turn, status: TurnStatus, error: Option<String>) -> Result<()> {
        for mut item in items(&self.db, &turn.id)? {
            if item.status == ItemStatus::InProgress {
                item.status = ItemStatus::Interrupted;
                self.save_item(&turn.thread_id, &item)?;
            }
        }
        for mut approval in approvals(&self.db, &turn.id)? {
            approval.status = ApprovalStatus::Expired;
            self.save_approval(&turn.thread_id, &approval)?;
        }
        (turn.status, turn.error) = (status, error);
        self.save_turn(turn)
    }
}

const THREAD: &str = "SELECT id, cwd, model, effort, access, native_id FROM thread";
const TURN: &str = "SELECT id, thread_id, prompt, status, native_id, error FROM turn";
const APPROVAL: &str = "SELECT id, turn_id, kind, detail, reason, status, decision FROM approval";

fn thread_row(r: &Row) -> rusqlite::Result<Thread> {
    Ok(Thread {
        id: r.get(0)?,
        cwd: r.get(1)?,
        model: r.get(2)?,
        effort: r.get(3)?,
        access: r.get(4)?,
        native_id: r.get(5)?,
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

pub fn add_thread(db: &Connection, t: &Thread) -> Result<()> {
    db.execute(
        "INSERT INTO thread (id, cwd, model, effort, access) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![t.id, t.cwd, t.model, t.effort, t.access],
    )?;
    Ok(())
}

pub fn thread(db: &Connection, id: &str) -> Result<Option<Thread>> {
    Ok(db.query_row(&format!("{THREAD} WHERE id = ?1"), [id], thread_row).optional()?)
}

pub fn turn(db: &Connection, id: &str) -> Result<Option<Turn>> {
    Ok(db.query_row(&format!("{TURN} WHERE id = ?1"), [id], turn_row).optional()?)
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
                exit_code, output_file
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

/// A thread and its latest `limit` turns.
pub fn snapshot(db: &Connection, seq: u64, id: &str, limit: u32) -> Result<Snapshot> {
    let thread = thread(db, id)?.ok_or_else(|| anyhow!("no thread {id}"))?;
    let sql = format!("{TURN} WHERE thread_id = ?1 ORDER BY seq DESC LIMIT ?2");
    let mut turns: Vec<Turn> =
        db.prepare(&sql)?.query_map(params![id, limit], turn_row)?.collect::<rusqlite::Result<_>>()?;
    turns.reverse();
    let mut snap = Snapshot { seq, thread, turns, items: vec![], approvals: vec![] };
    for t in &snap.turns {
        snap.items.extend(items(db, &t.id)?);
        snap.approvals.extend(approvals(db, &t.id)?);
    }
    Ok(snap)
}

pub fn list(db: &Connection) -> Result<Vec<ThreadSummary>> {
    let threads: Vec<Thread> = db
        .prepare(&format!("{THREAD} ORDER BY seq"))?
        .query_map([], thread_row)?
        .collect::<rusqlite::Result<_>>()?;
    let mut last = db.prepare(&format!("{TURN} WHERE thread_id = ?1 ORDER BY seq DESC LIMIT 1"))?;
    let mut open = db.prepare(
        "SELECT count(*) FROM turn JOIN approval ON approval.turn_id = turn.id
         WHERE turn.thread_id = ?1 AND turn.status = 'running' AND approval.status = 'open'",
    )?;
    threads
        .into_iter()
        .map(|thread| {
            let last_turn = last.query_row([&thread.id], turn_row).optional()?;
            let open_approvals = open.query_row([&thread.id], |r| r.get(0))?;
            Ok(ThreadSummary { thread, last_turn, open_approvals })
        })
        .collect()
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
