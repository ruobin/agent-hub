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
        self.hub.send(&self.thread, new_id(), prompt.into(), false).await.unwrap()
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
        forked_from: None,
        title: None,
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
    let listed = t.hub.store.read(|db, _| store::list(db, false)).await.unwrap();
    assert_eq!(listed[0].approvals.len(), 1);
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
        t.hub.send(&t.thread, id.clone(), "hello".into(), false).await.unwrap();
        let turn = t.status(&id, TurnStatus::Failed).await;
        assert!(turn.error.as_ref().unwrap().contains(why), "{turn:?}");
    }
}

#[tokio::test]
async fn a_repeated_request_sends_one_prompt() {
    let mut t = Test::new("simple", Setup::default()).await;
    let id = new_id();
    for _ in 0..2 {
        t.hub.send(&t.thread, id.clone(), "hello".into(), false).await.unwrap();
    }
    t.status(&id, TurnStatus::Completed).await;
    assert_eq!(t.snapshot().await.turns.len(), 1);
    assert!(t.hub.send(&t.thread, id, "something else".into(), false).await.is_err());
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
    assert!(list.iter().all(|s| s.status == Some(TurnStatus::Running)));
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

/// A client of the daemon's API, which runs until the test ends.
async fn serve(t: &Test) -> Client {
    let (listener, address) = api::listen(t.dir.path()).await.unwrap();
    tokio::spawn(api::serve(listener, t.hub.clone(), address.token));
    Client::connect(t.dir.path()).await.unwrap()
}

#[tokio::test]
async fn the_list_can_be_watched() {
    let mut t = Test::with_fake("ask", Duration::from_secs(10)).await;
    let mut calls = serve(&t).await;
    let mut watch = Client::connect(t.dir.path()).await.unwrap();
    let start: HubSnapshot = watch.call("hub.watch", json!({})).await.unwrap();
    assert_eq!((start.threads.len(), start.threads[0].status), (1, None));
    let mut single = Client::connect(t.dir.path()).await.unwrap();
    single.call::<Snapshot>("thread.watch", json!({ "thread_id": t.thread })).await.unwrap();

    // Keeps a list the way a window would, until the thread looks as wanted.
    let mut threads: std::collections::HashMap<String, ThreadSummary> =
        start.threads.into_iter().map(|t| (t.thread.id.clone(), t)).collect();
    let mut last = start.seq;
    let mut until = async |id: &str, f: &dyn Fn(&ThreadSummary) -> bool| {
        while !threads.get(id).is_some_and(f) {
            let next = tokio::time::timeout(Duration::from_secs(20), watch.event()).await;
            let e = next.expect("the change never came").unwrap();
            assert!(e.seq > last);
            last = e.seq;
            let Event::Thread { summary } = e.event else { panic!("{e:?}") };
            assert_eq!(e.thread_id, summary.thread.id);
            threads.insert(e.thread_id, summary);
        }
        threads.clone()
    };
    let other = new_thread(&t.hub, t.dir.path()).await;
    until(&other, &|s| s.status.is_none()).await;

    let id = t.thread.clone();
    let turn = t.send("\nFirst line\nsecond").await;
    let asked = until(&id, &|s| !s.approvals.is_empty()).await[&id].clone();
    assert_eq!((asked.title.as_str(), asked.status), ("First line", Some(TurnStatus::Running)));
    // A prompt that waits does not hide the turn at work, or what it asks.
    let waiting = t.send("later").await;
    t.status(&waiting.id, TurnStatus::Queued).await;
    let list: Vec<ThreadSummary> = calls.call("thread.list", json!({})).await.unwrap();
    assert_eq!((list[0].status, list[0].approvals.len()), (Some(TurnStatus::Running), 1));

    let archive = |id: &str, archived: bool| json!({ "thread_id": id, "archived": archived });
    let e = calls.call::<serde_json::Value>("thread.archive", archive(&id, true)).await.unwrap_err();
    assert!(e.to_string().contains("is working"), "{e}");
    t.hub.stop(&id).await.unwrap();
    let over = until(&id, &|s| s.status == Some(TurnStatus::Interrupted)).await[&id].clone();
    assert!(over.approvals.is_empty() && over.title == "First line");
    calls.call::<serde_json::Value>("thread.archive", archive(&id, true)).await.unwrap();
    until(&id, &|s| s.archived).await;
    let list: Vec<ThreadSummary> = calls.call("thread.list", json!({})).await.unwrap();
    assert_eq!(list.iter().map(|t| &t.thread.id).collect::<Vec<_>>(), [&other]);
    // A new prompt brings it back.
    std::fs::write(t.dir.path().join("mode"), "finish").unwrap();
    t.send("again").await;
    let threads = until(&id, &|s| !s.archived && s.status == Some(TurnStatus::Completed)).await;
    // What the changes add up to is what a new reader gets.
    let list: Vec<ThreadSummary> = calls.call("thread.list", json!({})).await.unwrap();
    assert_eq!(list.len(), threads.len());
    for t in list {
        assert_eq!(json!(threads[&t.thread.id]), json!(t));
    }
    assert!(calls.call::<serde_json::Value>("thread.archive", archive("nope", true)).await.is_err());

    // Whoever watches one thread is not told about the list.
    loop {
        match single.event().await.unwrap().event {
            Event::Thread { .. } => panic!("not asked for"),
            Event::Turn { turn: ended } if ended.status == TurnStatus::Completed => break,
            Event::Turn { turn: ended } if ended.id == turn.id && ended.status.is_over() => {
                assert!(ended.ended_at.unwrap() >= ended.created_at);
            }
            _ => {}
        }
    }
    t.hub.shutdown().await;
}

fn old_turn(thread: &str, status: TurnStatus, prompt: &str) -> Turn {
    Turn {
        id: new_id(),
        thread_id: thread.into(),
        prompt: prompt.into(),
        status,
        native_id: None,
        error: None,
        created_at: 1,
        ended_at: None,
    }
}

async fn add_turns(hub: &Hub, turns: Vec<(Turn, usize)>) {
    let save = move |tx: &mut store::Tx| {
        for (turn, text) in &turns {
            tx.save_turn(turn)?;
            let item = Item {
                id: new_id(),
                turn_id: turn.id.clone(),
                native_id: "x".into(),
                kind: ItemKind::Message,
                status: ItemStatus::Completed,
                title: String::new(),
                text: "x".repeat(*text),
                exit_code: None,
                output_file: None,
                parent: None,
                started_at: None,
                ended_at: None,
            };
            tx.save_item(&turn.thread_id, &item)?;
        }
        Ok(())
    };
    hub.store.write(save).await.unwrap();
}

#[tokio::test]
async fn a_long_thread_comes_in_parts() {
    let t = Test::with_fake("finish", Duration::from_secs(10)).await;
    let mut client = serve(&t).await;
    // One turn is larger than a part should be, and larger than a WebSocket frame may be by default.
    let size = |n| if n == 30 { 20_000_000 } else { 10 };
    let turns: Vec<_> =
        (0..45).map(|n| (old_turn(&t.thread, TurnStatus::Completed, &n.to_string()), size(n))).collect();
    let ids: Vec<_> = turns.iter().map(|(t, _)| t.id.clone()).collect();
    add_turns(&t.hub, turns).await;
    let snap: Snapshot = client.call("thread.watch", json!({ "thread_id": t.thread })).await.unwrap();
    let mut parts = vec![Page { turns: snap.turns, items: snap.items, more: snap.more }];
    while parts[0].more {
        let p = json!({ "thread_id": t.thread, "before": parts[0].turns[0].id });
        parts.insert(0, client.call("thread.history", p).await.unwrap());
    }
    assert_eq!(parts.iter().map(|p| p.turns.len()).collect::<Vec<_>>(), [10, 20, 1, 14]);
    let got: Vec<_> = parts.iter().flat_map(|p| &p.turns).map(|t| t.id.clone()).collect();
    assert_eq!(got, ids);
    let owners: Vec<_> = parts.iter().flat_map(|p| &p.items).map(|i| i.turn_id.clone()).collect();
    assert_eq!(owners, ids);

    let other = new_thread(&t.hub, t.dir.path()).await;
    let p = json!({ "thread_id": other, "before": ids[3] });
    assert!(client.call::<Page>("thread.history", p).await.is_err());
    // The turn at work is there however many prompts wait behind it.
    let mut turns = vec![(old_turn(&other, TurnStatus::Completed, "old"), 1)];
    turns.push((old_turn(&other, TurnStatus::Running, "now"), 1));
    turns.extend((0..30).map(|_| (old_turn(&other, TurnStatus::Queued, "later"), 1)));
    add_turns(&t.hub, turns).await;
    let snap = t.hub.snapshot(other).await.unwrap();
    assert_eq!((snap.turns.len(), snap.turns[0].status, snap.more), (31, TurnStatus::Running, true));
}

#[tokio::test]
async fn output_read_midway_joins_what_comes_live() {
    let mut t = Test::new("command_output_streaming", Setup::default()).await;
    let turn = t.send("print lines").await;
    let mut read: Vec<OutputEnd> = Vec::new();
    let (mut live, mut item) = (Vec::new(), String::new());
    loop {
        let e = t.events.recv().await.unwrap();
        match e.event {
            Event::Output { item_id, text } => {
                live.push((e.seq, text));
                read.push(t.hub.output(item_id.clone(), 1 << 20).await.unwrap());
                item = item_id;
            }
            Event::Turn { turn: ended } if ended.id == turn.id && ended.status.is_over() => break,
            _ => {}
        }
    }
    let whole = t.hub.output(item.clone(), 1 << 20).await.unwrap();
    assert!(whole.whole && whole.text.contains("stream line 2"), "{whole:?}");
    assert!(!read.is_empty());
    for start in read {
        let rest: String = live.iter().filter(|(seq, _)| *seq > start.seq).map(|(_, t)| t.as_str()).collect();
        assert_eq!(start.text + &rest, whole.text);
    }
    let end = t.hub.output(item, 5).await.unwrap();
    assert!(!end.whole && end.text.len() == 5 && whole.text.ends_with(&end.text));
    let message = t.snapshot().await.items.into_iter().find(|i| i.kind == ItemKind::Message).unwrap();
    assert_eq!(t.hub.output(message.id, 5).await.unwrap().text, "");
    assert!(t.hub.output("nope".into(), 5).await.is_err());
}
