//! Kills the daemon, or its agent, at the points listed in `docs/recovery.md`.

use agent_hub::client::Client;
use agent_hub::model::*;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde_json::json;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Crash {
    dir: tempfile::TempDir,
    daemon: Child,
    thread: String,
    provider: Provider,
}

impl Drop for Crash {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

fn start(dir: &std::path::Path, crash_at: &str) -> Child {
    let log = std::fs::File::options().create(true).append(true).open(dir.join("log")).unwrap();
    Command::new(env!("CARGO_BIN_EXE_hub"))
        .arg("daemon")
        .env("AGENT_HUB_HOME", dir.join("home"))
        .env("AGENT_HUB_CODEX", env!("CARGO_BIN_EXE_fake-codex"))
        .env("AGENT_HUB_CLAUDE", env!("CARGO_BIN_EXE_fake-claude"))
        .env("AGENT_HUB_CRASH_AT", crash_at)
        .env("CLAUDE_CONFIG_DIR", dir)
        .env("FAKE_CLAUDE", dir)
        .env("FAKE_CODEX", dir)
        .env("AGENT_HUB_IDLE_SECONDS", std::fs::read_to_string(dir.join("idle")).unwrap_or("300".into()))
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .unwrap()
}

async fn eventually<T>(what: &str, mut f: impl AsyncFnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(30);
    while Instant::now() < end {
        if let Some(t) = f().await {
            return t;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

impl Crash {
    /// A daemon with one thread, set to die at `crash_at` if that is not empty.
    async fn new(provider: Provider, mode: &str, crash_at: &str) -> Self {
        Self::with_idle(provider, mode, crash_at, "300").await
    }

    async fn with_idle(provider: Provider, mode: &str, crash_at: &str, idle: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("idle"), idle).unwrap();
        let daemon = start(dir.path(), crash_at);
        let mut c = Self { dir, daemon, thread: String::new(), provider };
        c.mode(mode);
        c.thread = c.new_thread().await;
        c
    }

    async fn new_thread(&mut self) -> String {
        let thread = Thread {
            id: new_id(),
            provider: self.provider,
            cwd: self.dir.path().to_str().unwrap().into(),
            model: None,
            effort: None,
            access: Access::Workspace,
            native_id: None,
        };
        self.client().await.call::<Thread>("thread.new", json!(thread)).await.unwrap().id
    }

    fn mode(&self, mode: &str) {
        std::fs::write(self.dir.path().join("mode"), mode).unwrap();
    }

    async fn client(&mut self) -> Client {
        let home = self.dir.path().join("home");
        eventually("the daemon", async || Client::connect(&home).await.ok()).await
    }

    async fn send(&mut self, turn: &str) -> anyhow::Result<Turn> {
        let p = json!({ "thread_id": self.thread, "turn_id": turn, "prompt": "do it" });
        self.client().await.call("turn.send", p).await
    }

    async fn stop(&mut self) {
        let p = json!({ "thread_id": self.thread });
        self.client().await.call::<serde_json::Value>("thread.stop", p).await.unwrap();
    }

    async fn snapshot(&mut self) -> Snapshot {
        let p = json!({ "thread_id": self.thread });
        self.client().await.call("thread.watch", p).await.unwrap()
    }

    async fn until(&mut self, what: &str, f: impl Fn(&Snapshot) -> bool) -> Snapshot {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let snap = self.snapshot().await;
            if f(&snap) {
                return snap;
            }
            let log = std::fs::read_to_string(self.dir.path().join("log")).unwrap();
            assert!(Instant::now() < end, "timed out waiting for {what}: {:?}\n{log}", snap.turns);
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }

    /// Waits until the only turn is over.
    async fn over(&mut self, status: TurnStatus) -> Snapshot {
        let snap =
            self.until("the turn to end", |s| s.turns.first().is_some_and(|t| t.status.is_over())).await;
        assert_eq!((snap.turns.len(), snap.turns[0].status), (1, status), "{:?}", snap.turns);
        snap
    }

    async fn logged(&self, file: &str) {
        eventually(file, async || (!self.log(file).is_empty()).then_some(())).await;
    }

    fn log(&self, file: &str) -> Vec<String> {
        let text = std::fs::read_to_string(self.dir.path().join(file)).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }

    /// SIGKILL, then a new daemon.
    fn crash(&mut self) {
        self.daemon.kill().unwrap();
        self.restart();
    }

    fn restart(&mut self) {
        self.daemon.wait().unwrap();
        // Otherwise a client could read the dead daemon's address.
        let _ = std::fs::remove_file(self.address());
        self.daemon = start(self.dir.path(), "");
    }

    fn address(&self) -> PathBuf {
        self.dir.path().join("home/daemon.json")
    }

    /// Claude's only transcript, if there is one.
    fn transcript(&self) -> Option<PathBuf> {
        let mut files = std::fs::read_dir(self.dir.path().join("projects/some-folder")).ok()?;
        Some(files.next()?.unwrap().path())
    }

    fn counts(&self) -> (usize, usize) {
        (self.log("prompts").len(), self.log("commands").len())
    }
}

/// Runs each of these with Codex and with Claude.
macro_rules! with_both {
    ($($name:ident),+ $(,)?) => {
        mod codex {
            $(#[tokio::test] async fn $name() { super::$name(super::Provider::Codex).await })+
        }
        mod claude {
            $(#[tokio::test] async fn $name() { super::$name(super::Provider::Claude).await })+
        }
    };
}

with_both!(
    c1_before_the_prompt_is_saved,
    c2_while_queued,
    c3_before_the_prompt_is_written,
    c4_after_the_prompt_is_written,
    c5_while_text_streams,
    c6_while_an_approval_is_open,
    c7_after_the_agent_finished_unseen,
    an_agents_death_takes_its_command_along,
    a_prompt_that_kills_the_agent_is_not_sent_forever,
    an_unreadable_history_needs_review,
    a_stopped_prompt_is_not_sent_again,
);

async fn c1_before_the_prompt_is_saved(p: Provider) {
    let mut c = Crash::new(p, "finish", "before save").await;
    let id = new_id();
    assert!(c.send(&id).await.is_err());
    c.restart();
    assert!(c.snapshot().await.turns.is_empty());
    c.send(&id).await.unwrap();
    c.over(TurnStatus::Completed).await;
    assert_eq!(c.counts(), (1, 1));
}

async fn c2_while_queued(p: Provider) {
    let mut c = Crash::new(p, "finish", "queued").await;
    let id = new_id();
    assert!(c.send(&id).await.is_err());
    c.restart();
    // The client never got an answer, so it asks again.
    c.send(&id).await.unwrap();
    c.over(TurnStatus::Completed).await;
    assert_eq!(c.counts(), (1, 1));
}

async fn c3_before_the_prompt_is_written(p: Provider) {
    let mut c = Crash::new(p, "finish", "starting").await;
    let _ = c.send(&new_id()).await;
    c.restart();
    c.over(TurnStatus::Completed).await;
    assert_eq!(c.counts(), (1, 1));
}

async fn c4_after_the_prompt_is_written(p: Provider) {
    // The agent lost it, so it is sent again.
    let mut c = Crash::new(p, "lose the prompt", "").await;
    c.send(&new_id()).await.unwrap();
    c.logged("prompts").await;
    c.mode("finish");
    c.crash();
    c.over(TurnStatus::Completed).await;
    assert_eq!(c.counts(), (2, 1));

    // The agent has it, so it is not.
    let mut c = Crash::new(p, "save but do not confirm", "").await;
    c.send(&new_id()).await.unwrap();
    let saved = |c: &Crash| {
        let codex = std::fs::read_dir(c.dir.path()).unwrap().flatten();
        codex.map(|f| f.path()).any(|f| f.to_string_lossy().contains("/thread-")) || c.transcript().is_some()
    };
    eventually("the history", async || saved(&c).then_some(())).await;
    c.mode("finish");
    c.crash();
    c.over(TurnStatus::Interrupted).await;
    assert_eq!(c.counts(), (1, 0));
}

async fn c5_while_text_streams(p: Provider) {
    let mut c = Crash::new(p, "stop halfway", "").await;
    c.send(&new_id()).await.unwrap();
    c.until("text", |s| s.items.iter().any(|i| i.text == "first ")).await;
    c.crash();
    let snap = c.over(TurnStatus::Interrupted).await;
    // The agent's own history lacks these words.
    assert_eq!((snap.items.len(), snap.items[0].text.as_str()), (1, "first "));
    assert_eq!(c.counts(), (1, 1));
    // The thread still works.
    c.mode("finish");
    c.send(&new_id()).await.unwrap();
    c.until("the next turn", |s| s.turns.len() == 2 && s.turns[1].status == TurnStatus::Completed).await;
}

async fn c6_while_an_approval_is_open(p: Provider) {
    let mut c = Crash::new(p, "ask", "").await;
    c.send(&new_id()).await.unwrap();
    let id = c.until("the approval", |s| !s.approvals.is_empty()).await.approvals[0].id.clone();
    c.crash();
    assert!(c.over(TurnStatus::Interrupted).await.approvals.is_empty());
    let answer = json!({ "approval_id": id, "decision": "accept" });
    let answered: anyhow::Result<()> = c.client().await.call("approval.answer", answer).await;
    assert!(answered.unwrap_err().to_string().contains("no longer open"));
    assert_eq!(c.counts(), (1, 1));
}

async fn c7_after_the_agent_finished_unseen(p: Provider) {
    let mut c = Crash::new(p, "finish but do not say so", "").await;
    c.send(&new_id()).await.unwrap();
    c.until("text", |s| s.items.iter().any(|i| i.text == "first ")).await;
    c.crash();
    let snap = c.over(TurnStatus::Completed).await;
    assert_eq!((snap.items.len(), snap.items[0].text.as_str()), (1, "first second"));
    assert_eq!(c.counts(), (1, 1));
}

fn running(pid: i32) -> bool {
    kill(Pid::from_raw(pid), None).is_ok()
}

/// Codex's and its command's PIDs, once the daemon has had time to note them.
async fn command_pids(c: &mut Crash) -> (i32, i32) {
    c.until("the command", |s| !s.items.is_empty()).await;
    c.logged("pids").await;
    tokio::time::sleep(Duration::from_millis(1300)).await;
    let line = c.log("pids").pop().unwrap();
    let (a, b) = line.split_once(' ').unwrap();
    (a.parse().unwrap(), b.parse().unwrap())
}

async fn an_agents_death_takes_its_command_along(p: Provider) {
    let mut c = Crash::new(p, "run a command", "").await;
    c.send(&new_id()).await.unwrap();
    let (codex, sleep) = command_pids(&mut c).await;
    kill(Pid::from_raw(codex), Signal::SIGKILL).unwrap();
    c.over(TurnStatus::Interrupted).await;
    assert!(!running(sleep), "the command survived");

    // And when both die at once.
    let mut c = Crash::new(p, "run a command", "").await;
    c.send(&new_id()).await.unwrap();
    let (codex, sleep) = command_pids(&mut c).await;
    kill(Pid::from_raw(codex), Signal::SIGKILL).unwrap();
    c.crash();
    c.over(TurnStatus::Interrupted).await;
    assert!(!running(sleep), "the command survived");
}

async fn a_prompt_that_kills_the_agent_is_not_sent_forever(p: Provider) {
    let mut c = Crash::new(p, "lose the prompt and die", "").await;
    c.send(&new_id()).await.unwrap();
    let snap = c.over(TurnStatus::NeedsReview).await;
    assert!(snap.turns[0].error.as_ref().unwrap().contains("already sent twice"));
    assert_eq!(c.counts(), (2, 0));
}

async fn an_unreadable_history_needs_review(p: Provider) {
    let mut c = Crash::new(p, "stop halfway", "").await;
    c.send(&new_id()).await.unwrap();
    c.until("text", |s| !s.items.is_empty()).await;
    c.mode("unreadable");
    if let Some(path) = c.transcript() {
        std::fs::write(path, "{\"type\":\"us").unwrap();
    }
    c.crash();
    let snap = c.over(TurnStatus::NeedsReview).await;
    assert!(snap.turns[0].error.as_ref().unwrap().contains("damaged"), "{:?}", snap.turns);
    assert_eq!(c.counts(), (1, 1));
}

async fn a_stopped_prompt_is_not_sent_again(p: Provider) {
    let mut c = Crash::new(p, "lose the prompt", "").await;
    c.send(&new_id()).await.unwrap();
    c.logged("prompts").await;
    // Claude would drop a prompt that is still waiting. Here it says nothing.
    c.mode("ignore stop");
    let mut client = c.client().await;
    let stop = json!({ "thread_id": c.thread });
    // The agent never answers, so this waits until the daemon is killed.
    let stop = client.call::<()>("thread.stop", stop);
    assert!(tokio::time::timeout(Duration::from_millis(700), stop).await.is_err());
    c.mode("finish");
    c.crash();
    c.over(TurnStatus::Interrupted).await;
    assert_eq!(c.counts(), (1, 0));
}

#[tokio::test]
async fn threads_share_one_process_and_all_recover_from_its_death() {
    let mut c = Crash::new(Provider::Codex, "run a command", "").await;
    c.send(&new_id()).await.unwrap();
    let (codex, sleep) = command_pids(&mut c).await;
    let first = std::mem::take(&mut c.thread);
    // One thread is mid-answer, and one has a prompt Codex never saved.
    let mut others = vec![];
    for (mode, status) in
        [("stop halfway", TurnStatus::Interrupted), ("lose the prompt", TurnStatus::Completed)]
    {
        c.mode(mode);
        c.thread = c.new_thread().await;
        let sent = c.log("prompts").len();
        c.send(&new_id()).await.unwrap();
        eventually("the prompt", async || (c.log("prompts").len() > sent).then_some(())).await;
        others.push((c.thread.clone(), status));
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(c.log("starts").len(), 1);
    c.mode("finish");
    kill(Pid::from_raw(codex), Signal::SIGKILL).unwrap();
    others.push((first, TurnStatus::Interrupted));
    for (thread, status) in others {
        c.thread = thread;
        c.over(status).await;
    }
    assert!(!running(sleep), "the command survived");
    // Three prompts, and one of them sent again.
    assert_eq!(c.counts().0, 4);
}

#[tokio::test]
async fn an_idle_thread_lets_go_without_disturbing_others() {
    let mut c = Crash::with_idle(Provider::Codex, "finish", "", "1").await;
    c.send(&new_id()).await.unwrap();
    let idle = c.over(TurnStatus::Completed).await.thread;
    c.mode("stop halfway");
    c.thread = c.new_thread().await;
    c.send(&new_id()).await.unwrap();
    c.until("text", |s| !s.items.is_empty()).await;
    c.logged("unsubscribed").await;
    assert_eq!(c.log("unsubscribed"), [idle.native_id.unwrap()]);
    let busy = std::mem::replace(&mut c.thread, idle.id);
    // It comes back in the same process, and the busy one never noticed.
    c.mode("finish");
    c.send(&new_id()).await.unwrap();
    c.until("the next turn", |s| s.turns.len() == 2 && s.turns[1].status == TurnStatus::Completed).await;
    c.thread = busy;
    assert_eq!(c.snapshot().await.turns[0].status, TurnStatus::Running);
    assert_eq!(c.log("starts").len(), 1);
}

#[tokio::test]
async fn a_subagents_approval_reaches_the_thread_that_started_it() {
    let mut c = Crash::new(Provider::Codex, "subagent asks", "").await;
    // Another thread must not be asked.
    let asking = std::mem::take(&mut c.thread);
    c.mode("finish");
    c.thread = c.new_thread().await;
    c.send(&new_id()).await.unwrap();
    c.over(TurnStatus::Completed).await;
    let other = std::mem::replace(&mut c.thread, asking);
    c.mode("subagent asks");
    c.send(&new_id()).await.unwrap();
    let id = c.until("the approval", |s| !s.approvals.is_empty()).await.approvals[0].id.clone();
    let answer = json!({ "approval_id": id, "decision": "accept" });
    c.client().await.call::<serde_json::Value>("approval.answer", answer).await.unwrap();
    c.logged("answers").await;
    assert_eq!(c.log("answers"), ["\"accept\""]);
    c.thread = other;
    assert!(c.snapshot().await.approvals.is_empty());
}

#[tokio::test]
async fn an_empty_list_of_turns_does_not_mean_the_prompt_was_lost() {
    let mut c = Crash::new(Provider::Codex, "stop halfway", "").await;
    c.send(&new_id()).await.unwrap();
    c.until("text", |s| !s.items.is_empty()).await;
    // In this mode the list is empty, and the full history is a 70 MB line.
    c.mode("long history");
    c.crash();
    c.over(TurnStatus::Interrupted).await;
    assert_eq!((c.log("lists").len(), c.counts()), (1, (1, 1)));
}

#[tokio::test]
async fn claude_may_finish_by_itself_after_the_daemon_dies() {
    let mut c = Crash::new(Provider::Claude, "carry on", "").await;
    c.send(&new_id()).await.unwrap();
    c.until("text", |s| !s.items.is_empty()).await;
    c.crash();
    let snap = c.over(TurnStatus::Completed).await;
    assert_eq!((snap.items.len(), snap.items[0].text.as_str()), (1, "first and last"));
    assert_eq!(c.counts(), (1, 1));
}

#[tokio::test]
async fn claude_and_its_command_are_stopped_after_the_daemon_dies() {
    let mut c = Crash::new(Provider::Claude, "run a command", "").await;
    c.send(&new_id()).await.unwrap();
    let (claude, sleep) = command_pids(&mut c).await;
    c.daemon.kill().unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(running(claude) && running(sleep), "the pretend Claude did not carry on");
    c.restart();
    let snap = c.over(TurnStatus::Interrupted).await;
    assert!(!running(claude) && !running(sleep), "something survived");
    assert_eq!(snap.items[0].status, ItemStatus::Interrupted);
}

#[tokio::test]
async fn claude_takes_answers_and_keeps_rules_to_the_session() {
    let mut c = Crash::new(Provider::Claude, "ask", "").await;
    for (n, decision) in ["accept", "accept_for_session", "decline"].into_iter().enumerate() {
        c.send(&new_id()).await.unwrap();
        let approval = c.until("the approval", |s| !s.approvals.is_empty()).await.approvals.remove(0);
        assert_eq!((approval.kind, approval.detail.as_str()), (ItemKind::Command, "rm thing"));
        let answer = json!({ "approval_id": approval.id, "decision": decision });
        c.client().await.call::<serde_json::Value>("approval.answer", answer).await.unwrap();
        eventually("the answer", async || (c.log("answers").len() > n).then_some(())).await;
        c.stop().await;
    }
    let answers: Vec<serde_json::Value> =
        c.log("answers").iter().map(|a| serde_json::from_str(a).unwrap()).collect();
    let input = json!({ "command": "rm thing" });
    assert_eq!(answers[0], json!({ "behavior": "allow", "updatedInput": input }));
    // Nothing goes into the user's settings, and the mode stays as it was.
    let rules = json!([{ "type": "addRules", "destination": "session" }]);
    assert_eq!(
        answers[1],
        json!({ "behavior": "allow", "updatedInput": input, "updatedPermissions": rules })
    );
    assert_eq!(answers[2]["behavior"], "deny");
}

#[tokio::test]
async fn claude_stops_a_waiting_prompt_or_is_stopped_itself() {
    // Claude drops the prompt and sends no result.
    let mut c = Crash::new(Provider::Claude, "lose the prompt", "").await;
    c.send(&new_id()).await.unwrap();
    c.logged("prompts").await;
    c.stop().await;
    c.over(TurnStatus::Interrupted).await;
    assert_eq!(c.log("starts").len(), 1);

    let mut c = Crash::new(Provider::Claude, "run a command", "").await;
    c.send(&new_id()).await.unwrap();
    let (claude, sleep) = command_pids(&mut c).await;
    c.mode("ignore stop");
    c.stop().await;
    c.over(TurnStatus::Interrupted).await;
    assert!(!running(claude) && !running(sleep), "something survived");
}

#[tokio::test]
async fn claude_resumes_after_idling_but_never_without_its_history() {
    let mut c = Crash::with_idle(Provider::Claude, "finish", "", "1").await;
    c.send(&new_id()).await.unwrap();
    let native = c.over(TurnStatus::Completed).await.thread.native_id.unwrap();
    let pid: i32 = c.log("starts")[0].parse().unwrap();
    eventually("Claude to close", async || (!running(pid)).then_some(())).await;
    c.send(&new_id()).await.unwrap();
    c.until("the next turn", |s| s.turns.len() == 2 && s.turns[1].status == TurnStatus::Completed).await;
    let args = c.log("args");
    assert!(
        args[0].contains(&format!("--session-id {native}"))
            && args[1].contains(&format!("--resume {native}"))
    );

    let pid: i32 = c.log("starts")[1].parse().unwrap();
    eventually("Claude to close", async || (!running(pid)).then_some(())).await;
    std::fs::remove_file(c.transcript().unwrap()).unwrap();
    c.send(&new_id()).await.unwrap();
    let snap = c.until("the last turn", |s| s.turns.len() == 3 && s.turns[2].status.is_over()).await;
    assert_eq!(snap.turns[2].status, TurnStatus::Failed);
    assert!(snap.turns[2].error.as_ref().unwrap().contains("no longer has this thread's history"));
    assert_eq!(c.counts(), (2, 2));
}

#[tokio::test]
async fn servers_that_claude_started_do_not_outlive_it() {
    let mut c = Crash::new(Provider::Claude, "start a server and die", "").await;
    c.send(&new_id()).await.unwrap();
    c.over(TurnStatus::Failed).await;
    let servers = c.log("pids");
    assert_eq!(servers.len(), 2, "it is started twice");
    for line in servers {
        assert!(!running(line.split_once(' ').unwrap().1.parse().unwrap()), "a server survived");
    }
}
