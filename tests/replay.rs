//! Runs the whole daemon against recorded Codex sessions.

use agent_hub::acp::AcpConfig;
use agent_hub::claude::ClaudeConfig;
use agent_hub::client::Client;
use agent_hub::codex::SessionConfig;
use agent_hub::hub::{Config, Hub};
use agent_hub::model::*;
use agent_hub::{api, store};
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::broadcast::Receiver;

struct Setup {
    program: String,
    env: Vec<(&'static str, &'static str)>,
    idle: Duration,
    stop_timeout: Duration,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            program: env!("CARGO_BIN_EXE_codex-replay").into(),
            env: vec![],
            idle: Duration::from_secs(60),
            stop_timeout: Duration::from_secs(10),
        }
    }
}

struct Test {
    dir: tempfile::TempDir,
    hub: Arc<Hub>,
    events: Receiver<Envelope>,
    thread: String,
}

impl Test {
    async fn new(recording: &str, setup: Setup) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let hub = Hub::open(config(dir.path(), recording, setup)).await.unwrap();
        let events = hub.store.subscribe();
        let thread = new_thread(&hub, dir.path()).await;
        Self { dir, hub, events, thread }
    }

    /// With the pretend Codex, which can serve several threads.
    async fn with_fake(mode: &str, stop_timeout: Duration) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("mode"), mode).unwrap();
        let program = env!("CARGO_BIN_EXE_fake-codex").into();
        let mut config = config(dir.path(), "simple", Setup { program, stop_timeout, ..Setup::default() });
        config.codex.env.push(("FAKE_CODEX".into(), dir.path().to_str().unwrap().into()));
        let hub = Hub::open(config).await.unwrap();
        let events = hub.store.subscribe();
        let thread = new_thread(&hub, dir.path()).await;
        Self { dir, hub, events, thread }
    }

    async fn send(&self, prompt: &str) -> Turn {
        self.hub.send(&self.thread, new_id(), prompt.into()).await.unwrap()
    }

    /// Waits for the first event that `f` accepts.
    async fn until<T>(&mut self, f: impl Fn(Event) -> Option<T>) -> T {
        let wait = async {
            loop {
                if let Some(t) = f(self.events.recv().await.unwrap().event) {
                    return t;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(20), wait).await.expect("the event never came")
    }

    async fn status(&mut self, id: &str, status: TurnStatus) -> Turn {
        self.until(|e| match e {
            Event::Turn { turn } if turn.id == id && turn.status == status => Some(turn),
            Event::Turn { turn } if turn.id == id && turn.status.is_over() => {
                panic!("wanted {status:?}, got {turn:?}")
            }
            _ => None,
        })
        .await
    }

    async fn snapshot(&self) -> Snapshot {
        self.hub.snapshot(self.thread.clone()).await.unwrap()
    }
}

fn config(home: &std::path::Path, recording: &str, setup: Setup) -> Config {
    let mut env = vec![
        ("CODEX_REPLAY".into(), format!("{}/tests/fixtures/{recording}.ndjson", env!("CARGO_MANIFEST_DIR"))),
        ("CODEX_REPLAY_RUNS".into(), home.join("runs").to_str().unwrap().into()),
    ];
    env.extend(setup.env.into_iter().map(|(k, v)| (k.to_owned(), v.to_owned())));
    Config {
        home: home.to_owned(),
        idle: setup.idle,
        program: "false".into(),
        max_delegated: 4,
        antigravity: AcpConfig {
            program: "false".into(),
            read_only_dir: home.to_owned(),
            stop_timeout: Duration::from_secs(1),
        },
        claude: ClaudeConfig {
            program: "false".into(),
            config_dir: home.to_owned(),
            stop_timeout: Duration::from_secs(1),
        },
        codex: SessionConfig { program: setup.program, env, stop_timeout: setup.stop_timeout },
    }
}

async fn new_thread(hub: &Hub, cwd: &std::path::Path) -> String {
    let thread = Thread {
        id: new_id(),
        provider: Provider::Codex,
        cwd: cwd.to_str().unwrap().into(),
        model: None,
        effort: None,
        access: Access::Workspace,
        native_id: None,
        worktree: None,
        delegate: false,
        parent_turn: None,
    };
    hub.new_thread(thread).await.unwrap().id
}

fn messages(snap: &Snapshot, turn: &str) -> Vec<String> {
    let of_turn = snap.items.iter().filter(|i| i.turn_id == turn && i.kind == ItemKind::Message);
    of_turn.map(|i| i.text.clone()).collect()
}

#[tokio::test]
async fn one_prompt() {
    let mut t = Test::new("simple", Setup::default()).await;
    let turn = t.send("hello").await;
    let streamed = t.until(|e| match e {
        Event::Text { text, .. } => Some(text),
        _ => None,
    });
    assert_eq!(streamed.await, "fixture simple ok");
    t.status(&turn.id, TurnStatus::Completed).await;
    let snap = t.snapshot().await;
    assert_eq!(messages(&snap, &turn.id), ["fixture simple ok"]);
    assert!(snap.thread.native_id.is_some());
    // The finished text replaced its chunks.
    let chunks = t
        .hub
        .store
        .read(|db, _| Ok(db.query_row("SELECT count(*) FROM item_chunk", [], |r| r.get::<_, i64>(0))?));
    assert_eq!(chunks.await.unwrap(), 0);
}

#[tokio::test]
async fn a_second_prompt_waits_its_turn() {
    let mut t = Test::new("multi_turn", Setup::default()).await;
    let first = t.send("one").await;
    let second = t.send("two").await;
    assert_eq!(second.status, TurnStatus::Queued);
    t.status(&first.id, TurnStatus::Completed).await;
    t.status(&second.id, TurnStatus::Completed).await;
    let snap = t.snapshot().await;
    assert!(!messages(&snap, &first.id).is_empty() && !messages(&snap, &second.id).is_empty());
}

#[tokio::test]
async fn an_idle_agent_closes_and_resumes() {
    let setup = Setup { idle: Duration::from_millis(50), ..Setup::default() };
    let mut t = Test::new("provider_thread_resume", setup).await;
    let first = t.send("one").await;
    t.status(&first.id, TurnStatus::Completed).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    // The replay tool insists on `thread/resume` here.
    let second = t.send("two").await;
    t.status(&second.id, TurnStatus::Completed).await;
    assert_eq!(std::fs::read_to_string(t.dir.path().join("runs")).unwrap(), "2");
}

#[tokio::test]
async fn an_approval_is_asked_and_answered() {
    let mut t = Test::new("tool_call_read_only_on_request", Setup::default()).await;
    let turn = t.send("write a file").await;
    let approval = t.until(|e| match e {
        Event::Approval { approval } => Some(approval),
        _ => None,
    });
    let approval = approval.await;
    assert!(approval.detail.contains("printf"), "{approval:?}");
    let listed = t.hub.store.read(|db, _| store::list(db)).await.unwrap();
    assert_eq!(listed[0].open_approvals, 1);
    t.hub.answer(approval.id.clone(), Decision::Accept).await.unwrap();
    t.status(&turn.id, TurnStatus::Completed).await;
    assert!(t.hub.answer(approval.id.clone(), Decision::Accept).await.is_err());
    let (saved, _) = t.hub.store.read(move |db, _| store::approval(db, &approval.id)).await.unwrap().unwrap();
    assert_eq!((saved.status, saved.decision), (ApprovalStatus::Answered, Some(Decision::Accept)));
}

#[tokio::test]
async fn stop_ends_the_turn_and_drops_waiting_prompts() {
    for recording in ["turn_interrupt", "turn_interrupt_mid_tool"] {
        let mut t = Test::new(recording, Setup::default()).await;
        let turn = t.send("long task").await;
        t.status(&turn.id, TurnStatus::Running).await;
        if recording.ends_with("tool") {
            let command =
                |e| matches!(e, Event::Item { item } if item.kind == ItemKind::Command).then_some(());
            t.until(command).await;
        }
        let waiting = t.send("next").await;
        let start = Instant::now();
        t.hub.stop(&t.thread).await.unwrap();
        // Well under the timeout, after which Codex would be shut down instead.
        assert!(start.elapsed() < Duration::from_secs(3), "took {:?}", start.elapsed());
        let snap = t.snapshot().await;
        assert!(snap.turns.iter().all(|t| t.status == TurnStatus::Interrupted), "{:?}", snap.turns);
        assert_eq!(snap.turns.last().unwrap().id, waiting.id);
        assert!(snap.items.iter().all(|i| i.status != ItemStatus::InProgress));
    }
}

#[tokio::test]
async fn stop_works_when_codex_ignores_it() {
    let setup = Setup {
        env: vec![("CODEX_REPLAY_IGNORE_STOP", "1")],
        stop_timeout: Duration::from_millis(300),
        ..Setup::default()
    };
    let mut t = Test::new("turn_interrupt", setup).await;
    let turn = t.send("long task").await;
    t.status(&turn.id, TurnStatus::Running).await;
    let start = Instant::now();
    t.hub.stop(&t.thread).await.unwrap();
    assert!(start.elapsed() < Duration::from_secs(3), "took {:?}", start.elapsed());
    assert_eq!(t.snapshot().await.turns[0].status, TurnStatus::Interrupted);
}

#[tokio::test]
async fn command_output_goes_to_a_file() {
    let mut t = Test::new("command_output_streaming", Setup::default()).await;
    let turn = t.send("print lines").await;
    t.status(&turn.id, TurnStatus::Completed).await;
    let snap = t.snapshot().await;
    let command = snap.items.iter().find(|i| i.kind == ItemKind::Command).unwrap();
    let file = t.dir.path().join("output").join(command.output_file.as_ref().unwrap());
    assert!(std::fs::read_to_string(file).unwrap().contains("stream line 2"));
}

#[tokio::test]
async fn an_agent_that_cannot_start_fails_the_prompt() {
    for (program, why) in [("/does/not/exist", "cannot start"), ("/usr/bin/false", "exited while starting")] {
        let mut t = Test::new("simple", Setup { program: program.into(), ..Setup::default() }).await;
        let id = new_id();
        t.hub.send(&t.thread, id.clone(), "hello".into()).await.unwrap();
        let turn = t.status(&id, TurnStatus::Failed).await;
        assert!(turn.error.as_ref().unwrap().contains(why), "{turn:?}");
    }
}

#[tokio::test]
async fn a_repeated_request_sends_one_prompt() {
    let mut t = Test::new("simple", Setup::default()).await;
    let id = new_id();
    for _ in 0..2 {
        t.hub.send(&t.thread, id.clone(), "hello".into()).await.unwrap();
    }
    t.status(&id, TurnStatus::Completed).await;
    assert_eq!(t.snapshot().await.turns.len(), 1);
    assert!(t.hub.send(&t.thread, id, "something else".into()).await.is_err());
}

#[tokio::test]
async fn shutdown_interrupts_and_a_restart_keeps_history() {
    let t = Test::new("turn_interrupt", Setup::default()).await;
    let mut t = t;
    let turn = t.send("long task").await;
    t.status(&turn.id, TurnStatus::Running).await;
    // A second daemon must not share the folder.
    assert!(Hub::open(config(t.dir.path(), "simple", Setup::default())).await.is_err());
    t.hub.shutdown().await;
    let Test { dir, hub, events, thread } = t;
    drop((hub, events));
    let hub = Hub::open(config(dir.path(), "simple", Setup::default())).await.unwrap();
    let snap = hub.snapshot(thread).await.unwrap();
    assert_eq!(snap.turns[0].status, TurnStatus::Interrupted);
}

#[tokio::test]
async fn two_threads_run_at_once_over_the_api() {
    let t = Test::with_fake("stop halfway", Duration::from_secs(10)).await;
    let other = new_thread(&t.hub, t.dir.path()).await;
    let (listener, address) = api::listen(t.dir.path()).await.unwrap();
    let url = format!("ws://127.0.0.1:{}/", address.port);
    tokio::spawn(api::serve(listener, t.hub.clone(), address.token.clone()));

    // No token, or a web page's origin, gets nowhere.
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    assert!(tokio_tungstenite::connect_async(url.as_str()).await.is_err());
    let mut page = url.as_str().into_client_request().unwrap();
    page.headers_mut().insert("authorization", format!("Bearer {}", address.token).parse().unwrap());
    page.headers_mut().insert("origin", "https://example.com".parse().unwrap());
    assert!(tokio_tungstenite::connect_async(page).await.is_err());

    let mut running = Vec::new();
    for thread in [t.thread.clone(), other] {
        let mut client = Client::connect(t.dir.path()).await.unwrap();
        let _: Snapshot = client.call("thread.watch", json!({ "thread_id": thread })).await.unwrap();
        let p = json!({ "thread_id": thread, "turn_id": new_id(), "prompt": "long task" });
        let _: Turn = client.call("turn.send", p).await.unwrap();
        loop {
            let e = client.event().await.unwrap();
            assert_eq!(e.thread_id, thread);
            if matches!(&e.event, Event::Turn { turn } if turn.status == TurnStatus::Running) {
                break;
            }
        }
        running.push((client, thread));
    }
    let list: Vec<ThreadSummary> = running[0].0.call("thread.list", json!({})).await.unwrap();
    assert!(list.iter().all(|s| s.last_turn.as_ref().unwrap().status == TurnStatus::Running));
    for (mut client, thread) in running {
        let _: serde_json::Value = client.call("thread.stop", json!({ "thread_id": thread })).await.unwrap();
    }
    t.hub.shutdown().await;
}

#[tokio::test]
async fn a_stop_that_codex_ignores_leaves_other_threads_recoverable() {
    let mut t = Test::with_fake("stop halfway", Duration::from_millis(300)).await;
    let first = t.send("long task").await;
    t.status(&first.id, TurnStatus::Running).await;
    let other = std::mem::replace(&mut t.thread, new_thread(&t.hub, t.dir.path()).await);
    let second = t.send("long task").await;
    t.status(&second.id, TurnStatus::Running).await;
    std::fs::write(t.dir.path().join("mode"), "ignore stop").unwrap();
    t.hub.stop(&t.thread).await.unwrap();
    assert_eq!(t.snapshot().await.turns[0].status, TurnStatus::Interrupted);
    // The only way to stop it was to end Codex, so the other turn was cut off too, and says why.
    let cut = t.status(&first.id, TurnStatus::Interrupted).await;
    assert!(cut.error.as_ref().unwrap().contains("did not stop a turn in time"), "{cut:?}");
    std::fs::write(t.dir.path().join("mode"), "finish").unwrap();
    t.thread = other;
    let next = t.send("go on").await;
    t.status(&next.id, TurnStatus::Completed).await;
}
