//! SQLite. One thread owns the connection, so writes are ordered and never block the runtime.

use crate::model::*;
use crate::process::ProcessId;
use anyhow::{Context, Result, anyhow};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::path::Path;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot};

/// Each entry takes the database one version further. Never change one that has shipped.
const MIGRATIONS: [&str; 7] = [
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
            let mut tx = Tx { db: self.conn.transaction()?, events: Vec::new() };
            // First, because finishing an item deletes its chunks.
            for (item_id, text) in &self.unsaved {
                let sql = "INSERT INTO item_chunk (item_id, text) VALUES (?1, ?2)";
                tx.db.execute(sql, [item_id, text])?;
            }
            let out = f(&mut tx)?;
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

const THREAD: &str =
    "SELECT id, cwd, model, effort, access, native_id, provider, worktree, delegate, parent_turn FROM thread";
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
        provider: r.get(6)?,
        worktree: r.get::<_, Option<String>>(7)?.map(|w| serde_json::from_str(&w)).transpose().map_err(
            |e| rusqlite::Error::FromSqlConversionFailure(7, rusqlite::types::Type::Text, e.into()),
        )?,
        delegate: r.get(8)?,
        parent_turn: r.get(9)?,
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
    let worktree = t.worktree.as_ref().map(serde_json::to_string).transpose()?;
    db.execute(
        "INSERT INTO thread (id, cwd, model, effort, access, provider, worktree, delegate, parent_turn)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![t.id, t.cwd, t.model, t.effort, t.access, t.provider, worktree, t.delegate, t.parent_turn],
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
    let delegated = children(db, id, None)?
        .into_iter()
        .filter_map(|c| {
            let turn = c.turn.filter(|t| !t.status.is_over())?;
            Some(approvals(db, &turn.id).map(|a| (c.thread, a)))
        })
        .collect::<Result<_>>()?;
    let mut snap = Snapshot { seq, thread, turns, items: vec![], approvals: vec![], delegated };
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
    let mut parent = db.prepare("SELECT thread_id FROM turn WHERE id = ?1")?;
    threads
        .into_iter()
        .map(|thread| {
            let last_turn = last.query_row([&thread.id], turn_row).optional()?;
            let open_approvals = open.query_row([&thread.id], |r| r.get(0))?;
            let parent = parent.query_row([&thread.parent_turn], |r| r.get(0)).optional()?;
            Ok(ThreadSummary { thread, last_turn, open_approvals, parent })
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
}
