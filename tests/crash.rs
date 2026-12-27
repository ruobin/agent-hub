//! Kills the daemon, or its agent, at the points listed in `docs/recovery.md`.

use agent_hub::client::Client;
use agent_hub::model::*;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde_json::{Value, json};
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
        .env("AGENT_HUB_ANTIGRAVITY", env!("CARGO_BIN_EXE_fake-antigravity"))
        .env("FAKE_ANTIGRAVITY", dir)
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
            worktree: None,
            delegate: false,
            parent_turn: None,
            forked_from: None,
            title: None,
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

    async fn send_now(&mut self, id: &str) -> anyhow::Result<Turn> {
        let p = json!({ "thread_id": self.thread, "turn_id": id, "prompt": "this too", "now": true });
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

/// Runs each of these with every agent.
macro_rules! with_all {
    ($($name:ident),+ $(,)?) => {
        mod codex {
            $(#[tokio::test] async fn $name() { super::$name(super::Provider::Codex).await })+
        }
        mod claude {
            $(#[tokio::test] async fn $name() { super::$name(super::Provider::Claude).await })+
        }
        mod antigravity {
            $(#[tokio::test] async fn $name() { super::$name(super::Provider::Antigravity).await })+
        }
    };
}

with_all!(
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
    an_added_prompt_joins_the_turn,
    an_added_prompt_that_comes_too_late_is_the_next_turn,
    a_stop_also_drops_what_was_added,
    a_crash_does_not_send_what_was_added_twice,
    a_copy_runs_alongside,
    a_model_is_chosen_in_the_middle,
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
    // Antigravity's history has the words, but does not say that they were the last.
    let known = p != Provider::Antigravity;
    let snap = c.over(if known { TurnStatus::Completed } else { TurnStatus::Interrupted }).await;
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

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let who = ["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "core.hooksPath=/dev/null"];
    let out = Command::new("git").current_dir(dir).args(who).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// A repository with one commit and a hook, which must not run.
fn repo(c: &Crash) -> PathBuf {
    let dir = c.dir.path().join("my repo");
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    git(&dir, &["init", "-q"]);
    std::fs::write(dir.join("sub/a"), "one\n").unwrap();
    std::fs::write(dir.join(".gitignore"), ".env\n").unwrap();
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "one"]);
    let hook = dir.join(".git/hooks/post-checkout");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", c.dir.path().join("hook-ran").display()))
        .unwrap();
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    dir
}

impl Crash {
    async fn worktree(&mut self, cwd: &std::path::Path, branch: Option<&str>) -> anyhow::Result<Thread> {
        let thread = json!({ "id": new_id(), "provider": self.provider, "cwd": cwd, "access": "workspace" });
        let p = json!({ "thread": thread, "branch": branch });
        self.client().await.call("thread.new_in_worktree", p).await
    }

    async fn remove(&mut self, thread: &str, ignored: bool) -> Result<Worktree, String> {
        let p = json!({ "thread_id": thread, "ignored": ignored });
        self.client().await.call("thread.remove_worktree", p).await.map_err(|e| e.to_string())
    }
}

#[tokio::test]
async fn threads_in_worktrees_do_not_see_each_others_changes() {
    let mut c = Crash::new(Provider::Claude, "finish", "").await;
    let repo = repo(&c);
    std::fs::write(repo.join("sub/a"), "not committed\n").unwrap();
    let mut made = vec![];
    for _ in 0..4 {
        made.push(c.worktree(&repo.join("sub"), None).await.unwrap());
    }
    for (i, t) in made.iter().enumerate() {
        let w = t.worktree.as_ref().unwrap();
        assert_eq!(w.branch, format!("hub/{}", &t.id[..8]));
        assert_eq!(t.cwd, format!("{}/sub", w.path));
        let file = PathBuf::from(&t.cwd).join("a");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one\n");
        std::fs::write(file, i.to_string()).unwrap();
    }
    assert_eq!(std::fs::read_to_string(repo.join("sub/a")).unwrap(), "not committed\n");
    assert!(!c.dir.path().join("hook-ran").exists());
    // The thread keeps its worktree after a restart, and its agent starts there.
    c.crash();
    c.thread = made[0].id.clone();
    c.send(&new_id()).await.unwrap();
    assert_eq!(c.over(TurnStatus::Completed).await.thread.worktree, made[0].worktree);
}

#[tokio::test]
async fn a_worktree_that_cannot_be_made_leaves_nothing_behind() {
    let mut c = Crash::new(Provider::Codex, "finish", "").await;
    let repo = repo(&c);
    std::fs::create_dir(repo.join("new")).unwrap();
    git(&repo, &["branch", "taken"]);
    let plain = c.dir.path().join("plain");
    let empty = c.dir.path().join("empty");
    std::fs::create_dir(&plain).unwrap();
    std::fs::create_dir(&empty).unwrap();
    git(&empty, &["init", "-q"]);
    for (cwd, branch, why) in [
        (&repo, Some("taken"), "already exists"),
        (&repo, Some("not a name"), "not a valid branch name"),
        (&repo.join("new"), None, "not in the last commit"),
        (&plain, None, "not a git repository"),
        (&empty, None, "no commits yet"),
    ] {
        let e = c.worktree(cwd, branch).await.unwrap_err().to_string();
        assert!(e.contains(why), "{e}");
    }
    let left = std::fs::read_dir(c.dir.path().join("home/worktrees")).unwrap().count();
    let threads: Vec<ThreadSummary> = c.client().await.call("thread.list", json!({})).await.unwrap();
    assert_eq!((left, threads.len()), (0, 1));
    assert_eq!(git(&repo, &["worktree", "list"]).lines().count(), 1);
}

#[tokio::test]
async fn removing_a_worktree_never_loses_work() {
    let mut c = Crash::new(Provider::Claude, "finish", "").await;
    let repo = repo(&c);
    let first = c.thread.clone();
    assert!(c.remove(&first, false).await.unwrap_err().contains("no worktree of its own"));
    let t = c.worktree(&repo, None).await.unwrap();
    let w = t.worktree.clone().unwrap();
    let dir = PathBuf::from(&w.path);

    std::fs::write(dir.join("new"), "x").unwrap();
    assert!(c.remove(&t.id, true).await.unwrap_err().contains("uncommitted changes"));
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "two"]);
    std::fs::write(dir.join(".env"), "x").unwrap();
    let e = c.remove(&t.id, false).await.unwrap_err();
    assert!(e.contains("--ignored") && e.contains(".env"), "{e}");
    git(&dir, &["checkout", "-q", "--detach"]);
    git(&dir, &["commit", "-q", "--allow-empty", "-m", "three"]);
    assert!(c.remove(&t.id, true).await.unwrap_err().contains("on no branch"));
    git(&dir, &["checkout", "-q", &w.branch]);

    // Nor while anyone works there.
    c.mode("stop halfway");
    c.thread = t.id.clone();
    c.send(&new_id()).await.unwrap();
    c.until("text", |s| !s.items.is_empty()).await;
    assert!(c.remove(&t.id, true).await.unwrap_err().contains("stop it first"));
    c.stop().await;
    let guest = json!({ "id": new_id(), "provider": "claude", "cwd": w.path, "access": "workspace" });
    c.thread = c.client().await.call::<Thread>("thread.new", guest).await.unwrap().id;
    c.send(&new_id()).await.unwrap();
    c.until("text", |s| !s.items.is_empty()).await;
    assert!(c.remove(&t.id, true).await.unwrap_err().contains("is working in this folder"));
    c.stop().await;

    assert!(dir.join(".env").exists());
    assert_eq!(c.remove(&t.id, true).await.unwrap(), w);
    assert!(!dir.parent().unwrap().exists());
    assert_eq!(git(&repo, &["log", "-1", "--format=%s", &w.branch]), "two");
    c.thread = t.id;
    let e = c.send(&new_id()).await.unwrap_err().to_string();
    assert!(e.contains("folder is gone") && e.contains(&w.branch), "{e}");
}

#[tokio::test]
async fn a_worktree_left_by_a_crash_is_reported() {
    let mut c = Crash::new(Provider::Codex, "finish", "").await;
    let repo = repo(&c);
    c.daemon.kill().unwrap();
    c.daemon.wait().unwrap();
    std::fs::remove_file(c.address()).unwrap();
    c.daemon = start(c.dir.path(), "worktree made");
    assert!(c.worktree(&repo, None).await.is_err());
    c.restart();
    let threads: Vec<ThreadSummary> = c.client().await.call("thread.list", json!({})).await.unwrap();
    assert_eq!(threads.len(), 1);
    assert!(c.log("log").iter().any(|l| l.contains("no thread uses")));
}

/// Plays the agent's part: talks to `hub mcp` as Codex and Claude do.
struct Mcp {
    child: tokio::process::Child,
    lines: tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
    next: u64,
}

impl Mcp {
    async fn new(c: &Crash, thread: &str) -> Self {
        use tokio::io::AsyncBufReadExt;
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_hub"))
            .args(["mcp", thread, c.dir.path().join("home").to_str().unwrap()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
        let mut mcp = Self { child, lines, next: 0 };
        let hello = mcp.request("initialize", json!({ "protocolVersion": "2025-11-25" })).await;
        assert_eq!(hello["protocolVersion"], "2025-11-25");
        mcp
    }

    async fn send(&mut self, method: &str, params: serde_json::Value) -> u64 {
        use tokio::io::AsyncWriteExt;
        self.next += 1;
        let msg = json!({ "jsonrpc": "2.0", "id": self.next, "method": method, "params": params });
        self.child.stdin.as_mut().unwrap().write_all(format!("{msg}\n").as_bytes()).await.unwrap();
        self.next
    }

    async fn receive(&mut self) -> serde_json::Value {
        let line = tokio::time::timeout(Duration::from_secs(20), self.lines.next_line()).await;
        serde_json::from_str(&line.expect("no answer").unwrap().unwrap()).unwrap()
    }

    async fn request(&mut self, method: &str, params: serde_json::Value) -> serde_json::Value {
        let id = self.send(method, params).await;
        let reply = self.receive().await;
        assert_eq!(reply["id"], id);
        reply["result"].clone()
    }

    fn unpack(result: &serde_json::Value) -> Result<serde_json::Value, String> {
        let text = result["content"][0]["text"].as_str().unwrap();
        if result["isError"] == true { Err(text.into()) } else { Ok(serde_json::from_str(text).unwrap()) }
    }

    async fn tool(&mut self, name: &str, args: serde_json::Value) -> Result<serde_json::Value, String> {
        Self::unpack(&self.request("tools/call", json!({ "name": name, "arguments": args })).await)
    }
}

impl Crash {
    /// A thread that may delegate, with a turn that goes on until it is stopped.
    async fn delegating(&mut self, cwd: &std::path::Path, access: &str) -> String {
        let p = json!({ "id": new_id(), "provider": self.provider, "cwd": cwd, "access": access, "delegate": true });
        let thread: Thread = self.client().await.call("thread.new", p).await.unwrap();
        self.thread = thread.id.clone();
        self.mode("stop halfway");
        self.send(&new_id()).await.unwrap();
        // All of it, so that no more events of its own come later.
        self.until("text", |s| s.items.iter().any(|i| i.text == "first ")).await;
        thread.id
    }

    async fn thread(&mut self, id: &str) -> Snapshot {
        self.client().await.call("thread.watch", json!({ "thread_id": id })).await.unwrap()
    }
}

#[tokio::test]
async fn an_agent_delegates_and_reads_the_answers() {
    let mut c = Crash::new(Provider::Claude, "finish", "").await;
    let repo = repo(&c);
    let parent = c.delegating(&repo, "workspace").await;
    assert!(c.log("args").last().unwrap().contains(&format!("\"mcp\",\"{parent}\"")));
    c.mode("finish");
    let mut mcp = Mcp::new(&c, &parent).await;
    let tools = mcp.request("tools/list", json!({})).await;
    assert_eq!(tools["tools"].as_array().unwrap().len(), 3);

    let task = |agent: &str, access: &str| json!({ "agent": agent, "task": "do a part", "access": access });
    let first = mcp.tool("delegate_task", task("claude", "full")).await.unwrap();
    let second = mcp.tool("delegate_task", task("codex", "read_only")).await.unwrap();
    // No more access than the parent has.
    assert_eq!((&first["access"], &second["access"]), (&json!("workspace"), &json!("read_only")));
    let done = mcp.tool("thread_wait", json!({})).await.unwrap();
    assert_eq!(done["all_done"], true);
    for (i, child) in [&first, &second].into_iter().enumerate() {
        let got = &done["threads"][i];
        assert_eq!((&got["thread_id"], &got["status"]), (&child["thread_id"], &json!("completed")));
        assert_eq!(got["answer"], "first second");
    }
    // One works on its own branch. The other only reads, and sees the parent's folder.
    let (a, b) = (first["thread_id"].as_str().unwrap(), second["thread_id"].as_str().unwrap());
    let (a, b) = (c.thread(a).await, c.thread(b).await);
    assert_eq!(first["branch"], json!(a.thread.worktree.unwrap().branch));
    assert_eq!(b.thread.cwd, repo.to_str().unwrap());
    assert!(a.turns[0].prompt.contains("do a part") && a.turns[0].prompt.contains("commit"));
    assert!(!b.turns[0].prompt.contains("commit"));
    assert!(!a.thread.delegate && !b.thread.delegate);

    // The branch is the one it is really on.
    let dir = PathBuf::from(&a.thread.cwd);
    git(&dir, &["switch", "-qc", "elsewhere"]);
    std::fs::write(dir.join("new"), "x").unwrap();
    let read = mcp.tool("thread_read", json!({ "thread_id": first["thread_id"] })).await.unwrap();
    assert_eq!((&read["branch"], &read["uncommitted_files"]), (&json!("elsewhere"), &json!(1)));
    assert_eq!(read["steps"], "first second");
    let threads: Vec<ThreadSummary> = c.client().await.call("thread.list", json!({})).await.unwrap();
    let children: Vec<_> = threads.iter().filter(|t| t.parent.as_deref() == Some(parent.as_str())).collect();
    // Named after the task, not after what we tell every delegated agent.
    assert_eq!(children.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(), ["do a part", "do a part"]);

    // They are hidden along with their parent, once it is done.
    let p = json!({ "thread_id": parent, "archived": true });
    let e = c.client().await.call::<Value>("thread.archive", p.clone()).await.unwrap_err();
    assert!(e.to_string().contains("is working"), "{e}");
    c.stop().await;
    c.client().await.call::<Value>("thread.archive", p).await.unwrap();
    let hidden: Vec<ThreadSummary> =
        c.client().await.call("thread.list", json!({ "archived": true })).await.unwrap();
    assert_eq!(hidden.len(), 3);
}

#[tokio::test]
async fn delegation_has_limits_and_a_stop_ends_all_of_it() {
    let mut c = Crash::new(Provider::Claude, "finish", "").await;
    let folder = c.dir.path().to_owned();
    let parent = c.delegating(&folder, "workspace").await;
    let mut mcp = Mcp::new(&c, &parent).await;
    let task = json!({ "agent": "claude", "task": "x", "share_folder": true });
    let e = mcp.tool("delegate_task", json!({ "agent": "claude", "task": "x" })).await.unwrap_err();
    assert!(e.contains("not a git repository") && e.contains("share_folder"), "{e}");
    // Sent together, so the limit must count those that are still starting.
    for _ in 0..6 {
        mcp.send("tools/call", json!({ "name": "delegate_task", "arguments": task })).await;
    }
    let mut results = vec![];
    for _ in 0..6 {
        results.push(Mcp::unpack(&mcp.receive().await["result"]));
    }
    let children: Vec<String> = results
        .iter()
        .filter_map(|r| r.as_ref().ok())
        .map(|r| r["thread_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(children.len(), 4, "{results:?}");
    assert!(results.iter().filter_map(|r| r.as_ref().err()).all(|e| e.contains("which is the limit")));

    let some = mcp.tool("thread_wait", json!({ "seconds": 0 })).await.unwrap();
    assert_eq!((&some["all_done"], some["threads"].as_array().unwrap().len()), (&json!(false), 4));
    let waiting = mcp.send("tools/call", json!({ "name": "thread_wait", "arguments": {} })).await;
    c.stop().await;
    assert_eq!(mcp.receive().await["id"], waiting);
    for id in &children {
        assert_eq!(c.thread(id).await.turns[0].status, TurnStatus::Interrupted);
    }
    // With its turn over, it can start nothing more.
    let e = mcp.tool("delegate_task", task.clone()).await.unwrap_err();
    assert!(e.contains("no turn running"), "{e}");

    // Ten in one turn, even if each is done before the next.
    c.send(&new_id()).await.unwrap();
    c.until("the next turn", |s| s.turns.len() == 2 && s.turns[1].status == TurnStatus::Running).await;
    c.mode("finish");
    for _ in 0..10 {
        mcp.tool("delegate_task", task.clone()).await.unwrap();
        assert_eq!(mcp.tool("thread_wait", json!({})).await.unwrap()["all_done"], true);
    }
    assert!(mcp.tool("delegate_task", task).await.unwrap_err().contains("already started 10"));
}

#[tokio::test]
async fn only_threads_that_may_delegate_can_and_only_see_their_own() {
    let mut c = Crash::new(Provider::Claude, "stop halfway", "").await;
    let folder = c.dir.path().to_owned();
    let plain = c.thread.clone();
    c.send(&new_id()).await.unwrap();
    c.until("text", |s| !s.items.is_empty()).await;
    let task = json!({ "agent": "claude", "task": "x", "share_folder": true });
    let mut mcp = Mcp::new(&c, &plain).await;
    assert!(mcp.tool("delegate_task", task.clone()).await.unwrap_err().contains("may not delegate"));

    let parent = c.delegating(&folder, "workspace").await;
    let mut mcp = Mcp::new(&c, &parent).await;
    let child = mcp.tool("delegate_task", task.clone()).await.unwrap();
    let child = child["thread_id"].as_str().unwrap().to_owned();
    let mut mcp = Mcp::new(&c, &child).await;
    assert!(mcp.tool("delegate_task", task).await.unwrap_err().contains("may not delegate"));

    let other = c.delegating(&folder, "workspace").await;
    let mut mcp = Mcp::new(&c, &other).await;
    for id in [&child, &plain] {
        let e = mcp.tool("thread_read", json!({ "thread_id": id })).await.unwrap_err();
        assert!(e.contains("have not delegated"), "{e}");
    }
}

#[tokio::test]
async fn whoever_watches_a_thread_sees_what_its_delegates_need() {
    let mut c = Crash::new(Provider::Claude, "finish", "").await;
    let folder = c.dir.path().to_owned();
    let parent = c.delegating(&folder, "workspace").await;
    let mut watcher = c.client().await;
    watcher.call::<Snapshot>("thread.watch", json!({ "thread_id": parent })).await.unwrap();
    c.mode("ask");
    let mut mcp = Mcp::new(&c, &parent).await;
    let task = json!({ "agent": "claude", "task": "x", "share_folder": true });
    let child = mcp.tool("delegate_task", task).await.unwrap()["thread_id"].as_str().unwrap().to_owned();
    let e = watcher.event().await.unwrap();
    assert!(matches!(e.event, Event::Delegated { thread, task } if thread.id == child && task == "x"));
    let e = watcher.event().await.unwrap();
    let Event::Approval { approval } = e.event else { panic!("{e:?}") };
    assert_eq!((e.thread_id, approval.detail.as_str()), (child.clone(), "rm thing"));
    let now = mcp.tool("thread_wait", json!({ "seconds": 0 })).await.unwrap();
    assert_eq!(now["threads"][0]["status"], "waiting for the user's approval");
    // Someone who starts watching later sees it too.
    let late = c.thread(&parent).await.delegated;
    assert_eq!((late.len(), late[0].0.id.as_str(), late[0].1.len()), (1, child.as_str(), 1));

    // After a crash, each is settled by itself.
    c.crash();
    c.thread = child;
    c.over(TurnStatus::Interrupted).await;
    c.thread = parent;
    c.over(TurnStatus::Interrupted).await;
}

#[tokio::test]
async fn antigravity_takes_answers_stops_and_resumes() {
    let mut c = Crash::with_idle(Provider::Antigravity, "ask", "", "1").await;
    for (n, decision) in ["accept", "accept_for_session", "decline"].into_iter().enumerate() {
        c.send(&new_id()).await.unwrap();
        let approval = c.until("the approval", |s| !s.approvals.is_empty()).await.approvals.remove(0);
        assert_eq!((approval.kind, approval.detail.as_str()), (ItemKind::Command, "rm thing"));
        assert_eq!(approval.reason.as_deref(), Some("a summary"));
        let answer = json!({ "approval_id": approval.id, "decision": decision });
        c.client().await.call::<serde_json::Value>("approval.answer", answer).await.unwrap();
        eventually("the answer", async || (c.log("answers").len() > n).then_some(())).await;
        c.stop().await;
    }
    let chosen = |id: &str| json!({ "outcome": "selected", "optionId": id }).to_string();
    assert_eq!(c.log("answers"), [chosen("yes"), chosen("yes"), chosen("no")]);

    let pid: i32 = c.log("starts")[0].parse().unwrap();
    eventually("it to close", async || (!running(pid)).then_some(())).await;
    c.mode("finish");
    c.send(&new_id()).await.unwrap();
    let snap = c.until("the next turn", |s| s.turns.len() == 4 && s.turns[3].status.is_over()).await;
    assert_eq!(
        (snap.turns[3].status, snap.items.last().unwrap().text.as_str()),
        (TurnStatus::Completed, "first second")
    );
    assert_eq!(c.log("opened"), ["new []", "resume []"]);

    // It never goes on without its history.
    let pid: i32 = c.log("starts")[1].parse().unwrap();
    eventually("it to close", async || (!running(pid)).then_some(())).await;
    std::fs::remove_file(c.dir.path().join(format!("session-{}", snap.thread.native_id.unwrap()))).unwrap();
    c.send(&new_id()).await.unwrap();
    let snap = c.until("the last turn", |s| s.turns.len() == 5 && s.turns[4].status.is_over()).await;
    assert_eq!(snap.turns[4].status, TurnStatus::Failed);
    assert!(snap.turns[4].error.as_ref().unwrap().contains("no longer has this thread's history"));
}

#[tokio::test]
async fn antigravity_is_stopped_if_it_does_not_stop() {
    let mut c = Crash::new(Provider::Antigravity, "run a command", "").await;
    c.send(&new_id()).await.unwrap();
    let (agent, sleep) = command_pids(&mut c).await;
    c.mode("ignore stop");
    c.stop().await;
    c.over(TurnStatus::Interrupted).await;
    assert!(!running(agent) && !running(sleep), "something survived");
}

#[tokio::test]
async fn antigravity_gets_the_threads_settings() {
    let mut c = Crash::new(Provider::Antigravity, "finish", "").await;
    let cwd = c.dir.path().to_owned();
    let new = async |c: &mut Crash, more: serde_json::Value| {
        let mut p = json!({ "id": new_id(), "provider": "antigravity", "cwd": cwd });
        p.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        c.thread = c.client().await.call::<Thread>("thread.new", p).await.unwrap().id;
        c.send(&new_id()).await.unwrap();
        c.until("the end", |s| s.turns.first().is_some_and(|t| t.status.is_over())).await.turns.remove(0)
    };
    // The user's own "allow" rules must not count in a read-only thread.
    new(&mut c, json!({ "access": "read_only", "delegate": true })).await;
    let own = c.dir.path().canonicalize().unwrap().join("home/antigravity");
    assert_eq!(c.log("args"), [format!("acp --gemini-dir {}", own.display())]);
    assert!(c.log("settings")[0].contains("\"default\"") && c.log("opened")[0].contains("agent-hub"));
    new(&mut c, json!({ "access": "workspace", "model": "m", "effort": "low" })).await;
    assert_eq!(c.log("args")[1], "acp");
    let settings = c.log("settings")[1..].join(" ");
    assert!(
        ["accept-edits", "\"modelId\":\"m\"", "\"value\":\"low\""].iter().all(|s| settings.contains(s)),
        "{settings}"
    );
    new(&mut c, json!({ "access": "full" })).await;
    assert_eq!(c.log("args")[2], "acp --dangerously-skip-permissions");

    let turn = new(&mut c, json!({ "access": "workspace", "model": "nonsense" })).await;
    assert_eq!(turn.status, TurnStatus::Failed);
    assert!(turn.error.unwrap().contains("Unknown model ID: nonsense. Run agy models"));
}

#[tokio::test]
async fn a_client_can_end_the_daemon() {
    let mut c = Crash::new(Provider::Codex, "", "").await;
    let mut client = c.client().await;
    let quit = Command::new(env!("CARGO_BIN_EXE_hub"))
        .arg("quit")
        .env("AGENT_HUB_HOME", c.dir.path().join("home"))
        .status();
    assert!(quit.unwrap().success());
    assert!(client.event().await.is_err(), "it closed the connection");
    assert!(c.daemon.wait().unwrap().success());
    assert!(!c.dir.path().join("home/daemon.json").exists());
}

#[tokio::test]
async fn subagents_are_counted_while_they_work_and_after() {
    let mut c = Crash::new(Provider::Claude, "subagents", "").await;
    let mut client = c.client().await;
    let first: HubSnapshot = client.call("hub.watch", json!({})).await.unwrap();
    assert_eq!(first.threads[0].subagents, Subagents::default());
    c.send(&new_id()).await.unwrap();
    let mut seen = Vec::new();
    let mut until = async |want: Subagents| {
        while seen.last() != Some(&want) {
            let next = tokio::time::timeout(Duration::from_secs(20), client.event()).await;
            if let Event::Thread { summary } = next.expect("news about the subagents").unwrap().event {
                seen.push(summary.subagents);
            }
        }
    };
    until(Subagents { total: 3, working: 3 }).await;
    until(Subagents { total: 3, working: 2 }).await;
    let graph: Graph = c.client().await.call("thread.graph", json!({ "thread_id": c.thread })).await.unwrap();
    let nodes: Vec<_> = graph.nodes.iter().map(|n| (n.title.as_str(), n.status)).collect();
    use NodeStatus::*;
    assert_eq!(nodes[1..], [("one", Done), ("two", Working), ("three", Working)]);
    let parents: Vec<_> = graph.nodes.iter().map(|n| n.parent.as_ref()).collect();
    let id = |n: usize| Some(&graph.nodes[n].id);
    assert_eq!(parents, [None, id(0), id(0), id(2)]);
    assert!(graph.nodes[1].ended_at.is_some() && graph.nodes[2].ended_at.is_none());
    c.stop().await;
    until(Subagents { total: 3, working: 0 }).await;
}

fn import(provider: Provider, cwd: &std::path::Path, access: Access) -> serde_json::Value {
    json!({ "provider": provider, "session": "old", "cwd": cwd, "access": access })
}

/// Imports the session "old", and gives the new thread's ID and how many turns were added.
async fn imported(c: &mut Crash, access: Access) -> anyhow::Result<Imported> {
    let params = import(c.provider, c.dir.path(), access);
    c.client().await.call("session.import", params).await
}

async fn sessions(c: &mut Crash, query: serde_json::Value) -> Vec<Session> {
    c.client().await.call::<Sessions>("session.list", query).await.unwrap().sessions
}

#[tokio::test]
async fn claude_sessions_become_threads_and_go_on() {
    let mut c = Crash::new(Provider::Claude, "finish", "").await;
    let folder = c.dir.path().join("projects/some-folder");
    std::fs::create_dir_all(&folder).unwrap();
    let cwd = c.dir.path().to_str().unwrap().to_owned();
    let user = |id: &str, entry: &str| {
        json!({ "type": "user", "uuid": id, "cwd": cwd, "entrypoint": entry, "timestamp": "2026-01-02T03:04:05.000Z",
            "message": { "content": format!("Fix {id}") } })
    };
    let said = json!({ "type": "assistant", "timestamp": "2026-01-02T03:04:15.000Z",
        "message": { "id": "m", "stop_reason": "end_turn", "content": [{ "type": "text", "text": "fixed" }] } });
    std::fs::write(folder.join("old.jsonl"), format!("{}\n{said}\n", user("one", "cli"))).unwrap();
    std::fs::write(folder.join("robot.jsonl"), format!("{}\n{said}\n", user("x", "sdk-cli"))).unwrap();

    let found = sessions(&mut c, json!({ "provider": "claude" })).await;
    assert_eq!(
        found.iter().map(|s| (s.id.as_str(), s.title.as_str())).collect::<Vec<_>>(),
        [("old", "Fix one")]
    );
    assert_eq!(sessions(&mut c, json!({ "provider": "claude", "scripted": true })).await.len(), 2);
    assert!(sessions(&mut c, json!({ "provider": "claude", "text": "other" })).await.is_empty());
    assert!(
        sessions(&mut c, json!({ "provider": "claude", "folder": format!("{cwd}/sub") })).await.is_empty()
    );

    let first = imported(&mut c, Access::ReadOnly).await.unwrap();
    assert_eq!((first.turns, first.thread.access), (1, Access::ReadOnly));
    c.thread = first.thread.id.clone();
    let snap = c.snapshot().await;
    assert_eq!((snap.turns[0].prompt.as_str(), snap.items[0].text.as_str()), ("Fix one", "fixed"));
    assert_eq!(snap.turns[0].ended_at, Some(snap.turns[0].created_at + 10));
    let here = sessions(&mut c, json!({ "provider": "claude" })).await;
    assert_eq!(here[0].thread.as_ref(), Some(&c.thread));

    // It goes on here, and then somewhere else.
    c.send(&new_id()).await.unwrap();
    c.until("the next turn", |s| s.turns.len() == 2 && s.turns[1].status == TurnStatus::Completed).await;
    assert!(c.log("args").last().unwrap().contains("--resume old"));
    let mut file = std::fs::File::options().append(true).open(folder.join("old.jsonl")).unwrap();
    use std::io::Write;
    writeln!(file, "{}\n{said}", user("two", "cli")).unwrap();
    for added in [1, 0] {
        let again = imported(&mut c, Access::Full).await.unwrap();
        assert_eq!(
            (again.turns, &again.thread.id, again.thread.access),
            (added, &c.thread, Access::ReadOnly)
        );
    }
    let prompts: Vec<_> = c.snapshot().await.turns.into_iter().map(|t| t.prompt).collect();
    assert_eq!(prompts, ["Fix one", "do it", "Fix two"]);

    // Not while it works.
    c.mode("stop halfway");
    c.send(&new_id()).await.unwrap();
    c.until("the text", |s| s.turns.len() == 4 && s.turns[3].status == TurnStatus::Running).await;
    assert!(imported(&mut c, Access::Full).await.unwrap_err().to_string().contains("working"));
    assert_eq!(c.snapshot().await.turns[3].status, TurnStatus::Running);
}

#[tokio::test]
async fn codex_sessions_become_threads_and_go_on() {
    let mut c = Crash::new(Provider::Codex, "import", "").await;
    let turn = |id: &str| {
        let prompt = json!({ "type": "userMessage", "id": "u", "content": [{ "type": "text", "text": id }] });
        let command = json!({ "type": "commandExecution", "id": "c", "command": "ls", "status": "completed",
            "exitCode": 0, "aggregatedOutput": "a file" });
        json!({ "id": id, "status": "completed", "startedAt": 5, "completedAt": 9, "items": [prompt, command, command] })
    };
    std::fs::write(c.dir.path().join("old.json"), json!([turn("one"), turn("two")]).to_string()).unwrap();
    let found = sessions(&mut c, json!({ "provider": "codex" })).await;
    assert_eq!(found.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["old", "older"]);
    let done = imported(&mut c, Access::Workspace).await.unwrap();
    assert_eq!(
        (done.turns, done.thread.title.as_deref(), done.thread.cwd.as_str()),
        (2, Some("Fixes"), "/w")
    );
    c.thread = done.thread.id;
    let snap = c.snapshot().await;
    assert_eq!((snap.turns[1].prompt.as_str(), snap.items.len()), ("two", 4), "{:?}", snap.items);
    let output = json!({ "item_id": snap.items[0].id, "bytes": 100 });
    let output = c.client().await.call::<serde_json::Value>("item.output", output).await.unwrap();
    assert!(output.to_string().contains("a file"), "{output}");
    assert_eq!(imported(&mut c, Access::Workspace).await.unwrap().turns, 0);
}

#[tokio::test]
async fn antigravity_sessions_become_threads_once() {
    let mut c = Crash::new(Provider::Antigravity, "finish", "").await;
    let chunk = |kind: &str, text: &str| {
        json!({ "sessionUpdate": kind, "messageId": text, "content": { "type": "text", "text": text } })
            .to_string()
    };
    let (user, said) = ("user_message_chunk", "agent_message_chunk");
    let lines = [chunk(user, "one"), chunk(said, "fixed"), chunk(user, "two"), chunk(said, "again")];
    std::fs::write(c.dir.path().join("session-old"), "").unwrap();
    std::fs::write(c.dir.path().join("thread-old"), lines.join("\n")).unwrap();
    let e = c.client().await.call::<Sessions>("session.list", json!({ "provider": "antigravity" })).await;
    assert!(e.unwrap_err().to_string().contains("choose a folder"));
    let query = json!({ "provider": "antigravity", "folder": c.dir.path() });
    assert_eq!(sessions(&mut c, query).await[0].title, "Fix it");

    assert!(imported(&mut c, Access::ReadOnly).await.unwrap_err().to_string().contains("read-only"));
    let done = imported(&mut c, Access::Workspace).await.unwrap();
    assert_eq!((done.turns, done.thread.title.as_deref()), (2, Some("Fix it")));
    assert!(imported(&mut c, Access::Workspace).await.unwrap_err().to_string().contains("already here"));
    c.thread = done.thread.id;
    c.send(&new_id()).await.unwrap();
    let snap = c.until("the next turn", |s| s.turns.len() == 3 && s.turns[2].status.is_over()).await;
    assert_eq!((snap.turns[2].status, snap.items[1].text.as_str()), (TurnStatus::Completed, "again"));
    assert_eq!(c.log("opened").last().unwrap(), "resume []");
}

#[tokio::test]
async fn usage_comes_from_each_agent_and_is_kept_for_a_while() {
    let mut c = Crash::new(Provider::Claude, "finish", "").await;
    let mut client = c.client().await;
    for fresh in [false, true] {
        let all: Vec<Usage> = client.call("usage.get", json!({ "fresh": fresh })).await.unwrap();
        let found: Vec<_> = all.iter().map(|u| (u.provider, u.limits.len(), u.error.is_some())).collect();
        // The pretend Antigravity knows no such command.
        assert_eq!(found[..2], [(Provider::Claude, 2, false), (Provider::Codex, 0, true)], "{all:?}");
        assert!(all[1].error.as_ref().unwrap().contains("not signed in"));
    }
    assert_eq!(c.log("usage").len(), 1, "asked once for both");
    let pid: i32 = c.log("usage")[0].parse().unwrap();
    eventually("Claude to close", async || (!running(pid)).then_some(())).await;
}

/// Starts a turn that waits halfway, and adds a prompt to it.
async fn add(p: Provider, mode: &str) -> (Crash, String, String) {
    let mut c = Crash::new(p, "stop halfway", "").await;
    let (first, second) = (new_id(), new_id());
    c.send(&first).await.unwrap();
    c.until("text", |s| s.items.iter().any(|i| i.text == "first ")).await;
    c.mode(mode);
    assert_eq!(c.send_now(&second).await.unwrap().id, first);
    (c, first, second)
}

fn added(s: &Snapshot) -> &Item {
    s.items.iter().find(|i| i.kind == ItemKind::Prompt).unwrap()
}

async fn an_added_prompt_joins_the_turn(p: Provider) {
    let (mut c, first, second) = add(p, "join").await;
    let snap = c.over(TurnStatus::Completed).await;
    let item = added(&snap);
    assert_eq!((&item.id, &item.turn_id), (&second, &first));
    assert_eq!((item.status, item.text.as_str()), (ItemStatus::Completed, "this too"));
    // Asked again after a lost answer, it does nothing.
    assert_eq!(c.send_now(&second).await.unwrap().id, first);
    assert!(c.send(&second).await.is_err(), "another prompt under the same ID");
    assert_eq!((c.snapshot().await.turns.len(), c.log("prompts").len()), (1, 2));
}

async fn an_added_prompt_that_comes_too_late_is_the_next_turn(p: Provider) {
    if p == Provider::Antigravity {
        return; // It answers the same either way.
    }
    let (mut c, _, second) = add(p, "next").await;
    if p == Provider::Codex {
        c.until("the next turn", |s| s.turns.len() == 2).await;
        c.mode("finish");
    }
    let snap = c.until("both", |s| s.turns.len() == 2 && s.turns.iter().all(|t| t.status.is_over())).await;
    assert_eq!((&snap.turns[1].id, snap.turns[1].prompt.as_str()), (&second, "this too"));
    assert!(snap.turns.iter().all(|t| t.status == TurnStatus::Completed), "{:?}", snap.turns);
    assert_eq!(added(&snap).status, ItemStatus::Interrupted);
}

async fn a_stop_also_drops_what_was_added(p: Provider) {
    let (mut c, _, _) = add(p, "lose the prompt").await;
    eventually("the second prompt", async || (c.log("prompts").len() == 2).then_some(())).await;
    c.mode("finish");
    c.stop().await;
    let snap = c.over(TurnStatus::Interrupted).await;
    if p != Provider::Antigravity {
        assert_eq!(added(&snap).status, ItemStatus::Interrupted);
    }
}

async fn a_crash_does_not_send_what_was_added_twice(p: Provider) {
    let (mut c, _, _) = add(p, "lose the prompt").await;
    eventually("the second prompt", async || (c.log("prompts").len() == 2).then_some(())).await;
    c.mode("finish");
    c.crash();
    c.over(TurnStatus::Interrupted).await;
    assert_eq!(c.log("prompts").len(), 2);
}

/// The agent gets the first one, and the other once that has joined.
#[tokio::test]
async fn several_prompts_are_added_one_by_one() {
    let (mut c, _, second) = add(Provider::Codex, "lose the prompt").await;
    let third = new_id();
    c.send_now(&third).await.unwrap();
    eventually("a prompt", async || (c.log("prompts").len() == 2).then_some(())).await;
    c.mode("finish");
    c.stop().await;
    let snap = c.over(TurnStatus::Interrupted).await;
    let ids: Vec<_> = snap.items.iter().filter(|i| i.kind == ItemKind::Prompt).map(|i| &i.id).collect();
    assert_eq!(ids, [&second, &third]);
    assert!(!c.log("prompts").contains(&third));
    // Without a turn to join, it is a prompt like any other.
    let fourth = new_id();
    assert_eq!(c.send_now(&fourth).await.unwrap().id, fourth);
    c.until("the turn", |s| s.turns.len() == 2 && s.turns[1].status == TurnStatus::Completed).await;
}

async fn a_copy_runs_alongside(p: Provider) {
    let mut c = Crash::new(p, "stop halfway", "").await;
    let source = c.thread.clone();
    let (id, turn) = (new_id(), new_id());
    let request = |worktree: bool| json!({ "from": source, "id": id, "turn_id": turn, "prompt": "aside", "worktree": worktree });
    let early = c.client().await.call::<Thread>("thread.fork", request(false)).await.unwrap_err();
    assert!(early.to_string().contains("nothing to copy"), "{early}");
    c.send(&new_id()).await.unwrap();
    let native = c.until("text", |s| !s.items.is_empty()).await.thread.native_id.unwrap();
    c.mode("finish");
    // The folder is no repository, and a failed try leaves nothing.
    assert!(c.client().await.call::<Thread>("thread.fork", request(true)).await.is_err());
    let made: Thread = c.client().await.call("thread.fork", request(false)).await.unwrap();
    assert_eq!((&made.id, made.native_id, made.provider), (&id, None, p));
    c.thread = id.clone();
    let copy = c.over(TurnStatus::Completed).await;
    assert_eq!((copy.turns[0].id.as_str(), copy.turns[0].prompt.as_str()), (turn.as_str(), "aside"));
    assert_eq!(copy.thread.forked_from.unwrap().thread_id, source);
    assert_ne!(copy.thread.native_id.as_ref(), Some(&native));
    assert_eq!(c.log("forks"), [native]);
    // The same request again finds the first one.
    c.client().await.call::<Thread>("thread.fork", request(false)).await.unwrap();
    assert_eq!((c.snapshot().await.turns.len(), c.log("forks").len()), (1, 1));
    // Later it continues its own conversation.
    c.crash();
    c.send(&new_id()).await.unwrap();
    c.until("another turn", |s| s.turns.len() == 2 && s.turns[1].status == TurnStatus::Completed).await;
    assert_eq!(c.log("forks").len(), 1);
}

/// Another model answers from the next prompt on, in the same conversation.
async fn a_model_is_chosen_in_the_middle(p: Provider) {
    let mut c = Crash::new(p, "stop halfway", "").await;
    c.send(&new_id()).await.unwrap();
    let native = c.until("text", |s| !s.items.is_empty()).await.thread.native_id;
    let id = c.thread.clone();
    let choose = |model: &str| json!({ "thread_id": id, "model": model, "effort": "low" });
    let set: Thread = c.client().await.call("thread.set_model", choose("big")).await.unwrap();
    assert_eq!((set.model.as_deref(), set.effort.as_deref()), (Some("big"), Some("low")));
    assert!(c.log("choices").is_empty(), "the turn that runs keeps its model");
    let next = new_id();
    c.send(&next).await.unwrap();
    c.mode("finish");
    c.stop().await;
    // A stop also drops what waits.
    let next = if c.log("prompts").contains(&next) { next } else { new_id() };
    c.send(&next).await.unwrap();
    let done = |s: &Snapshot| s.turns.iter().any(|t| t.id == next && t.status == TurnStatus::Completed);
    let snap = c.until("the next turn", done).await;
    assert_eq!((snap.thread.native_id, c.log("starts").len()), (native, 1), "the agent stays");
    assert_eq!(c.log("choices"), ["big", "low"]);
    // One that the agent does not have fails the prompt, and does not let another model answer it.
    c.client().await.call::<Thread>("thread.set_model", choose("nonsense")).await.unwrap();
    let bad = new_id();
    c.send(&bad).await.unwrap();
    let snap =
        c.until("the failure", |s| s.turns.last().is_some_and(|t| t.status == TurnStatus::Failed)).await;
    assert!(snap.turns.last().unwrap().error.as_ref().unwrap().contains("nonsense"));
    assert!(!c.log("prompts").contains(&bad));
    // It stays chosen after a crash, until the user chooses again.
    c.crash();
    assert_eq!(c.snapshot().await.thread.model.as_deref(), Some("nonsense"));
    c.client().await.call::<Thread>("thread.set_model", choose("big")).await.unwrap();
    let last = new_id();
    c.send(&last).await.unwrap();
    c.until("the last turn", |s| s.turns.iter().any(|t| t.id == last && t.status == TurnStatus::Completed))
        .await;
}

#[tokio::test]
async fn the_models_of_each_agent() {
    let mut c = Crash::new(Provider::Codex, "finish", "").await;
    for (p, ids) in [("codex", &["big"][..]), ("claude", &["big", "old"]), ("antigravity", &["big", "one"])] {
        let all: Vec<ModelInfo> =
            c.client().await.call("model.list", json!({ "provider": p })).await.unwrap();
        assert_eq!(all.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ids, "{p}");
        assert_eq!(all.last().unwrap().older, p == "claude");
    }
}

#[tokio::test]
async fn a_copy_gets_a_worktree_and_survives_a_crash_before_its_prompt() {
    let mut c = Crash::new(Provider::Claude, "stop halfway", "").await;
    let repo = repo(&c);
    let t = c.worktree(&repo.join("sub"), None).await.unwrap();
    c.thread = t.id.clone();
    c.send(&new_id()).await.unwrap();
    c.until("text", |s| !s.items.is_empty()).await;
    c.mode("lose the prompt");
    let id = new_id();
    let request = json!({ "from": t.id, "id": id, "turn_id": new_id(), "prompt": "aside", "worktree": true });
    let made: Thread = c.client().await.call("thread.fork", request).await.unwrap();
    assert_ne!(made.cwd, t.cwd);
    assert!(std::path::Path::new(&made.cwd).join("a").exists());
    eventually("the prompt", async || (c.log("prompts").len() == 2).then_some(())).await;
    c.mode("finish");
    c.crash();
    c.thread = id;
    c.over(TurnStatus::Completed).await;
    assert_eq!(c.log("forks").len(), 2, "copied again, as the first copy was never saved");
}
