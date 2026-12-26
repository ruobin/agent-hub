//! Finding and stopping an agent and everything it started.

use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::Pid;
use std::collections::HashMap;
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::time::{Instant, sleep, timeout};

const TERM_WAIT: Duration = Duration::from_secs(3);
const KILL_WAIT: Duration = Duration::from_secs(1);

/// A process that cannot be confused with a later one that got the same PID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessId {
    pub pid: i32,
    /// When it started, as `ps` prints it.
    pub started: String,
}

struct Row {
    parent: i32,
    group: i32,
    started: String,
}

type Table = HashMap<i32, Row>;

/// Every process. `None` if `ps` fails, which must not look like "none".
async fn table() -> Option<Table> {
    let mut ps = Command::new("/bin/ps");
    ps.args(["-axo", "pid=,ppid=,pgid=,stat=,lstart="]).env("LC_ALL", "C");
    let out = ps.output().await.ok().filter(|o| o.status.success())?;
    let mut all = HashMap::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut f = line.split_whitespace();
        let mut number = || f.next()?.parse().ok();
        let (Some(pid), Some(parent), Some(group)) = (number(), number(), number()) else { continue };
        // A zombie has already ended.
        if f.next().is_some_and(|stat| !stat.starts_with('Z')) {
            all.insert(pid, Row { parent, group, started: f.collect::<Vec<_>>().join(" ") });
        }
    }
    Some(all).filter(|a| !a.is_empty())
}

/// `roots` and everything below them.
fn with_descendants(table: &Table, roots: Vec<i32>) -> Vec<ProcessId> {
    let mut children: HashMap<i32, Vec<i32>> = HashMap::new();
    for (pid, row) in table {
        children.entry(row.parent).or_default().push(*pid);
    }
    let mut found = roots;
    let mut i = 0;
    while i < found.len() {
        for child in children.remove(&found[i]).unwrap_or_default() {
            if !found.contains(&child) {
                found.push(child);
            }
        }
        i += 1;
    }
    let id = |pid: &i32| Some(ProcessId { pid: *pid, started: table.get(pid)?.started.clone() });
    found.iter().filter_map(id).collect()
}

/// Those of `known` that still run, and everything below the agent or in its group now. `None` if `ps`
/// fails. Works just after the agent's end too, since a group keeps its number while anyone is in it.
pub async fn refresh(agent: i32, known: &[ProcessId]) -> Option<Vec<ProcessId>> {
    let table = table().await?;
    let mut roots = vec![agent];
    roots.extend(table.iter().filter(|(pid, row)| row.group == agent && **pid != agent).map(|(pid, _)| *pid));
    let mut ids = with_descendants(&table, roots);
    for p in known {
        if table.get(&p.pid).is_some_and(|row| row.started == p.started) && !ids.contains(p) {
            ids.push(p.clone());
        }
    }
    Some(ids)
}

/// A running process and everything it started. Empty if it is gone or `ps` fails.
pub async fn tree(root: i32) -> Vec<ProcessId> {
    table().await.map(|t| with_descendants(&t, vec![root])).unwrap_or_default()
}

fn alive(table: &Table, ids: &[ProcessId]) -> Vec<i32> {
    ids.iter()
        .filter(|p| table.get(&p.pid).is_some_and(|row| row.started == p.started))
        .map(|p| p.pid)
        .collect()
}

/// Waits `grace` for the processes to end, then ends them and what they started.
/// Returns whether all of them are certainly gone.
pub async fn stop_leftovers(ids: Vec<ProcessId>, grace: Duration) -> bool {
    if ids.is_empty() {
        return true;
    }
    let mut ids = ids;
    for (signal, wait) in
        [(None, grace), (Some(Signal::SIGTERM), TERM_WAIT), (Some(Signal::SIGKILL), KILL_WAIT)]
    {
        let Some(now) = table().await else { return false };
        let left = alive(&now, &ids);
        if left.is_empty() {
            return true;
        }
        if let Some(signal) = signal {
            // Look again for children, which lose their parent once it is gone.
            for p in with_descendants(&now, left) {
                let _ = kill(Pid::from_raw(p.pid), signal);
                if !ids.contains(&p) {
                    ids.push(p);
                }
            }
        }
        let end = Instant::now() + wait;
        while Instant::now() < end {
            sleep(Duration::from_millis(100)).await;
            match table().await {
                Some(now) if alive(&now, &ids).is_empty() => return true,
                Some(_) => {}
                None => return false,
            }
        }
    }
    false
}

/// SIGTERM the agent's group. If that fails, SIGKILL the agent and every descendant:
/// commands have groups of their own, so killing the agent's group would miss them.
pub async fn terminate(child: &mut Child) {
    // `id` is `None` once the child is reaped, so a reused PID is never signalled.
    let Some(pid) = child.id() else { return };
    let _ = killpg(Pid::from_raw(pid as i32), Signal::SIGTERM);
    if timeout(TERM_WAIT, child.wait()).await.is_ok() {
        return;
    }
    for p in tree(pid as i32).await {
        let _ = kill(Pid::from_raw(p.pid), Signal::SIGKILL);
    }
    let _ = child.start_kill();
    let _ = child.wait().await;
}

/// Lets the tests kill a debug build at an exact moment. Does nothing in a release build.
pub fn crash_point(name: &str) {
    if cfg!(debug_assertions) && std::env::var("AGENT_HUB_CRASH_AT").is_ok_and(|at| at == name) {
        let _ = kill(Pid::this(), Signal::SIGKILL);
        // The signal can take a moment, and nothing more may happen meanwhile.
        loop {
            std::thread::park();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn never_stops_a_process_with_a_different_start_time() {
        let mut child = Command::new("/bin/sleep").arg("30").process_group(0).spawn().unwrap();
        let real = tree(child.id().unwrap() as i32).await;
        let other = ProcessId { started: "Thu Jan  1 00:00:00 1970".into(), ..real[0].clone() };
        assert!(stop_leftovers(vec![other], Duration::ZERO).await);
        assert!(child.try_wait().unwrap().is_none(), "it was stopped");
        // Reap it when it ends, as init would.
        let wait = tokio::spawn(async move { child.wait().await });
        assert!(stop_leftovers(real, Duration::ZERO).await);
        assert!(!wait.await.unwrap().unwrap().success());
    }
}
