//! Stopping an agent and everything it started.

use nix::sys::signal::{Signal, kill, killpg};
use nix::unistd::Pid;
use std::collections::HashMap;
use std::time::Duration;
use tokio::process::{Child, Command};

const TERM_WAIT: Duration = Duration::from_secs(3);

/// SIGTERM the agent's group. If that fails, SIGKILL the agent and every descendant:
/// commands have groups of their own, so killing the agent's group would miss them.
pub async fn terminate(child: &mut Child) {
    // `id` is `None` once the child is reaped, so a reused PID is never signalled.
    let Some(pid) = child.id() else { return };
    let _ = killpg(Pid::from_raw(pid as i32), Signal::SIGTERM);
    if tokio::time::timeout(TERM_WAIT, child.wait()).await.is_ok() {
        return;
    }
    let below = descendants(pid as i32).await;
    let _ = child.start_kill();
    for pid in below {
        let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
    }
    let _ = child.wait().await;
}

async fn descendants(root: i32) -> Vec<i32> {
    let Ok(out) = Command::new("/bin/ps").args(["-axo", "pid=,ppid="]).output().await else {
        return Vec::new();
    };
    let mut children: HashMap<i32, Vec<i32>> = HashMap::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut f = line.split_whitespace().filter_map(|x| x.parse().ok());
        if let (Some(pid), Some(parent)) = (f.next(), f.next()) {
            children.entry(parent).or_default().push(pid);
        }
    }
    let mut found = children.remove(&root).unwrap_or_default();
    let mut i = 0;
    while i < found.len() {
        found.extend(children.remove(&found[i]).unwrap_or_default());
        i += 1;
    }
    found
}
