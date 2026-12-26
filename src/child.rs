//! An agent's process: JSON lines in and out, and a record of everything it started.

use crate::process::{self, ProcessId};
use crate::store::{self, Store};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;
use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until, timeout};

/// The full history of a long Codex thread is one line. We saw 124 MB.
const MAX_LINE: u64 = 512 * 1024 * 1024;
/// How long to keep reading after an agent has exited.
pub const LAST_LINES: Duration = Duration::from_millis(300);
/// How long an agent gets to save its history and exit after its daemon dies. Codex needs about 0.3 s.
const EXIT_GRACE: Duration = Duration::from_secs(2);
/// A process needs a moment to start before it can be recorded.
const RECORD_AFTER: Duration = Duration::from_millis(300);
/// Agents announce a command some time before they start it, and it may start others. So look often
/// for a while, and then now and again.
const RECORD_OFTEN: Duration = Duration::from_secs(1);
const RECORD_OFTEN_FOR: Duration = Duration::from_secs(10);
const RECORD_EVERY: Duration = Duration::from_secs(10);

/// What an earlier daemon's agents left running, which is being stopped.
pub struct Leftovers(watch::Receiver<Option<bool>>);

impl Leftovers {
    /// Call this before starting any agent, so only earlier ones are stopped.
    pub async fn stop(store: &Store) -> Result<Self> {
        let old = store.read(|db, _| store::processes(db)).await?;
        let (done, rx) = watch::channel(None);
        let store = store.clone();
        tokio::spawn(async move {
            let gone = stop_and_forget(&store, old, EXIT_GRACE).await;
            let _ = done.send(Some(gone));
        });
        Ok(Self(rx))
    }

    /// Waits until that is done. Returns whether nothing is certainly left.
    pub async fn gone(&self) -> bool {
        self.0.clone().wait_for(Option::is_some).await.is_ok_and(|gone| *gone == Some(true))
    }
}

/// Ends the processes and what they started. Returns whether all are certainly gone.
async fn stop_and_forget(store: &Store, ids: Vec<ProcessId>, grace: Duration) -> bool {
    let gone = process::stop_leftovers(ids.clone(), grace).await;
    if !gone {
        tracing::warn!("some of an agent's processes could not be stopped");
    } else if let Err(e) = store.write(move |tx| store::update_processes(&tx.db, &ids, &[])).await {
        tracing::warn!("could not forget an agent's processes: {e:#}");
    }
    gone
}

/// What an agent has running, as far as we know. Saved, so it can be stopped after a crash.
pub struct Tracked {
    pid: i32,
    store: Store,
    seen: tokio::sync::Mutex<Vec<ProcessId>>,
}

impl Tracked {
    pub async fn record(self: Arc<Self>) {
        let mut seen = self.seen.lock().await;
        let Some(now) = process::refresh(self.pid, &seen).await else { return };
        let (old, new) = (seen.clone(), now.clone());
        *seen = now;
        if let Err(e) = self.store.write(move |tx| store::update_processes(&tx.db, &old, &new)).await {
            tracing::warn!("could not record an agent's processes: {e:#}");
        }
    }

    /// Stops whatever outlived the agent. Returns whether all of it is certainly gone.
    pub async fn stop_rest(self: Arc<Self>) -> bool {
        // Whatever has started since the last look.
        self.clone().record().await;
        let seen = self.seen.lock().await.clone();
        stop_and_forget(&self.store, seen, Duration::ZERO).await
    }
}

/// When to look for new processes.
pub struct Schedule {
    next: Option<Instant>,
    often_until: Instant,
}

impl Schedule {
    /// An agent that has just started is about to start others.
    pub fn new() -> Self {
        let now = Instant::now();
        Self { next: Some(now + RECORD_AFTER), often_until: now + RECORD_OFTEN_FOR }
    }

    /// The agent is about to start something.
    pub fn expect(&mut self) {
        *self = Self::new();
    }

    /// Waits for the next look, forever if none is due. `busy` says whether to go on after this one.
    pub async fn due(&mut self, busy: bool) {
        match self.next {
            Some(at) => sleep_until(at).await,
            None => std::future::pending().await,
        }
        let now = Instant::now();
        let often = now < self.often_until;
        let wait = if often { RECORD_OFTEN } else { RECORD_EVERY };
        self.next = (often || busy).then(|| now + wait);
    }
}

impl Default for Schedule {
    fn default() -> Self {
        Self::new()
    }
}

/// The last few lines of stderr, to explain an unexpected exit.
pub struct LastWords {
    lines: Arc<Mutex<VecDeque<String>>>,
    done: JoinHandle<()>,
}

impl LastWords {
    pub async fn add_to(self, mut error: String) -> String {
        // A command can outlive the agent and hold stderr open, so do not wait long.
        let _ = timeout(Duration::from_millis(200), self.done).await;
        for line in self.lines.lock().unwrap().iter() {
            error = format!("{error}\n{line}");
        }
        error
    }
}

pub struct AgentProcess {
    pub child: Child,
    /// Whole lines for its stdin.
    pub out: mpsc::Sender<String>,
    pub lines: mpsc::Receiver<Result<Value>>,
    pub tracked: Arc<Tracked>,
    pub last_words: LastWords,
}

impl AgentProcess {
    /// Its stdin closes once `close` is done or `out` is dropped.
    pub async fn start(
        name: &'static str,
        mut command: Command,
        store: &Store,
        close: impl Future<Output = ()> + Send + 'static,
    ) -> Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .with_context(|| format!("cannot start {}", command.as_std().get_program().display()))?;
        let pid = child.id().with_context(|| format!("{name} exited while starting"))? as i32;
        // Known before any prompt is sent, so recovery can tell when it is gone.
        let seen = process::tree(pid).await;
        if seen.is_empty() && child.try_wait()?.is_none() {
            process::terminate(&mut child).await;
            bail!("cannot list processes, so {name} could not be cleaned up after a crash");
        }
        let ids = seen.clone();
        store.write(move |tx| store::update_processes(&tx.db, &[], &ids)).await?;

        let (out, mut out_rx) = mpsc::channel::<String>(64);
        let mut stdin = child.stdin.take().expect("piped");
        tokio::spawn(async move {
            tokio::pin!(close);
            loop {
                tokio::select! {
                    biased;
                    line = out_rx.recv() => match line {
                        Some(line) if stdin.write_all(line.as_bytes()).await.is_ok() => {}
                        _ => break,
                    },
                    _ = &mut close => break,
                }
            }
        });

        let (lines_tx, lines) = mpsc::channel(256);
        let stdout = child.stdout.take().expect("piped");
        tokio::spawn(async move {
            let mut stdout = BufReader::new(stdout);
            loop {
                let mut buf = Vec::new();
                let line = match (&mut stdout).take(MAX_LINE).read_until(b'\n', &mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) if n as u64 == MAX_LINE => Err(anyhow!("{name} sent a line over 512 MB")),
                    Ok(_) if buf.iter().all(u8::is_ascii_whitespace) => continue,
                    Ok(_) => serde_json::from_slice(&buf)
                        .with_context(|| format!("{name} sent a line that is not JSON")),
                };
                let failed = line.is_err();
                if lines_tx.send(line).await.is_err() || failed {
                    break;
                }
            }
        });

        let words = Arc::new(Mutex::new(VecDeque::new()));
        let stderr = child.stderr.take().expect("piped");
        let keep = words.clone();
        let done = tokio::spawn(async move {
            let mut stderr = BufReader::new(stderr);
            let mut buf = Vec::new();
            while let Ok(1..) = (&mut stderr).take(8192).read_until(b'\n', &mut buf).await {
                let line = String::from_utf8_lossy(&buf).trim().to_owned();
                buf.clear();
                tracing::debug!("{name}: {line}");
                let mut words = keep.lock().unwrap();
                words.push_back(line);
                if words.len() > 5 {
                    words.pop_front();
                }
            }
        });
        let tracked = Arc::new(Tracked { pid, store: store.clone(), seen: tokio::sync::Mutex::new(seen) });
        Ok(Self { child, out, lines, tracked, last_words: LastWords { lines: words, done } })
    }
}
