//! The connection and the state against a real daemon, whose store the test fills by itself.

use agent_hub::api::{self, ADDRESS_FILE};
use agent_hub::hub::{Config, Hub};
use agent_hub::model::*;
use agent_hub::store::Stream;
use agent_hub_app::link::{self, Ask, Key, Link, News};
use agent_hub_app::state::State;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Runtime;

/// A daemon that ends as abruptly as a crash when dropped.
struct Daemon {
    runtime: Option<Runtime>,
    hub: Arc<Hub>,
}

impl Daemon {
    fn start(home: &Path) -> Self {
        let runtime = Runtime::new().unwrap();
        let mut config = Config::from_env().unwrap();
        config.home = home.to_owned();
        for program in [&mut config.codex.program, &mut config.claude.program] {
            *program = "/usr/bin/false".into();
        }
        let hub = runtime.block_on(Hub::open(config)).unwrap();
        let (listener, address) = runtime.block_on(api::listen(home)).unwrap();
        runtime.spawn(api::serve(listener, hub.clone(), address.token));
        Self { runtime: Some(runtime), hub }
    }

    fn run<T>(&self, f: impl Future<Output = T>) -> T {
        self.runtime.as_ref().unwrap().block_on(f)
    }

    fn thread(&self, parent_turn: Option<String>) -> String {
        let thread = Thread {
            id: new_id(),
            provider: Provider::Codex,
            cwd: "/tmp".into(),
            model: None,
            effort: None,
            access: Access::Workspace,
            native_id: None,
            worktree: None,
            delegate: false,
            parent_turn,
            forked_from: None,
            title: None,
        };
        self.run(self.hub.new_thread(thread)).unwrap().id
    }

    fn turn(&self, thread: &str, prompt: &str, status: TurnStatus) -> Turn {
        let turn = Turn {
            id: new_id(),
            thread_id: thread.into(),
            prompt: prompt.into(),
            status,
            native_id: None,
            error: None,
            created_at: now(),
            ended_at: None,
        };
        let saved = turn.clone();
        self.run(self.hub.store.write(move |tx| tx.save_turn(&saved))).unwrap();
        turn
    }

    fn item(&self, turn: &Turn, kind: ItemKind, status: ItemStatus, text: &str) -> Item {
        let item = Item {
            id: new_id(),
            turn_id: turn.id.clone(),
            native_id: new_id(),
            kind,
            status,
            title: "ls".into(),
            text: text.into(),
            exit_code: None,
            output_file: None,
            parent: None,
            started_at: None,
            ended_at: None,
        };
        self.save(turn, &item);
        item
    }

    fn save(&self, turn: &Turn, item: &Item) {
        let (thread, item) = (turn.thread_id.clone(), item.clone());
        self.run(self.hub.store.write(move |tx| tx.save_item(&thread, &item))).unwrap();
    }

    fn stream(&self, f: impl FnOnce(&mut Stream) + Send + 'static) {
        let f = |s: &mut Stream| {
            f(s);
            Ok(())
        };
        self.run(self.hub.store.stream(f)).unwrap();
    }

    fn text(&self, turn: &Turn, item: &Item, text: &str) {
        let (thread, item, text) = (turn.thread_id.clone(), item.id.clone(), text.to_owned());
        self.stream(move |s| s.text(&thread, item, text));
    }
}

struct App {
    link: Link,
    state: State,
}

impl App {
    fn new(home: &Path) -> Self {
        Self { link: link::start(home.to_owned()), state: State::default() }
    }

    fn until(&mut self, what: &str, f: impl Fn(&State) -> bool) {
        let end = std::time::Instant::now() + Duration::from_secs(20);
        while !f(&self.state) {
            match self.link.news.try_recv() {
                Ok(news) => self.state.apply(news),
                Err(_) => {
                    assert!(std::time::Instant::now() < end, "timed out waiting for {what}");
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        }
    }

    fn open(&mut self, id: &str) {
        self.link.asks.send(Ask::Open(id.into())).unwrap();
        self.until("the thread", |s| s.open.as_ref().is_some_and(|c| c.thread.id == id));
    }
}

fn text(s: &State, id: &str) -> String {
    s.open.as_ref().and_then(|c| c.items.get(id)).map(|i| i.text.clone()).unwrap_or_default()
}

#[test]
fn nothing_is_lost_or_doubled_when_the_daemon_dies_while_text_arrives() {
    let home = tempfile::tempdir().unwrap();
    let mut app = App::new(home.path());
    app.until("no daemon", |s| s.offline.is_some());
    assert!(!app.state.loaded);

    let mut daemon = Daemon::start(home.path());
    let thread = daemon.thread(None);
    let turn = daemon.turn(&thread, "write a lot", TurnStatus::Running);
    let item = daemon.item(&turn, ItemKind::Message, ItemStatus::InProgress, "");
    app.until("the list", |s| s.threads.len() == 1 && s.offline.is_none());
    app.open(&thread);
    let mut n = 0;
    for round in 0..4 {
        for _ in 0..300 {
            daemon.text(&turn, &item, &format!("{n} "));
            n += 1;
        }
        let last = format!(" {} ", n - 1);
        app.until("the text", |s| text(s, &item.id).ends_with(&last));
        if round < 3 {
            // Half a second for more to be on its way, unseen by the window, when the daemon goes.
            for _ in 0..50 {
                daemon.text(&turn, &item, &format!("{n} "));
                n += 1;
            }
            // A read saves the text, as a finished turn or two seconds would.
            daemon.run(daemon.hub.snapshot(thread.clone())).unwrap();
            // Its actor would settle the turn, which has no agent here.
            daemon
                .run(daemon.hub.store.write({
                    let mut turn = turn.clone();
                    move |tx| {
                        turn.status = TurnStatus::Completed;
                        tx.save_turn(&turn)
                    }
                }))
                .unwrap();
            daemon.runtime.take().unwrap().shutdown_background();
            drop(daemon);
            app.until("offline", |s| s.offline.is_some());
            assert_eq!(app.state.threads.len(), 1, "the list stays while offline");
            let _ = std::fs::remove_file(home.path().join(ADDRESS_FILE));
            daemon = Daemon::start(home.path());
            app.until("online", |s| s.offline.is_none());
        }
    }
    let all: String = (0..n).map(|n| format!("{n} ")).collect();
    app.until("all of it", |s| text(s, &item.id).len() >= all.len());
    assert_eq!(text(&app.state, &item.id), all);
    // The finished text replaces the streamed one.
    let done = Item { status: ItemStatus::Completed, text: all.clone(), ..item.clone() };
    daemon.save(&turn, &done);
    app.until("the end", |s| s.open.as_ref().unwrap().items[&item.id].status == ItemStatus::Completed);
    assert_eq!(text(&app.state, &item.id), all);
}

#[test]
fn older_turns_stay_after_a_lost_connection_and_threads_do_not_mix() {
    let home = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(home.path());
    let (long, other) = (daemon.thread(None), daemon.thread(None));
    let prompts: Vec<_> = (0..50).map(|n| n.to_string()).collect();
    for p in &prompts {
        let turn = daemon.turn(&long, p, TurnStatus::Completed);
        daemon.item(&turn, ItemKind::Message, ItemStatus::Completed, &format!("answer {p}"));
    }
    let turn = daemon.turn(&other, "other", TurnStatus::Running);
    let item = daemon.item(&turn, ItemKind::Message, ItemStatus::InProgress, "");

    let mut app = App::new(home.path());
    // Quickly back and forth, while the other one writes.
    for id in [&long, &other, &long, &other, &long] {
        app.link.asks.send(Ask::Open(id.clone())).unwrap();
        daemon.text(&turn, &item, "x");
    }
    app.until("the last one", |s| s.open.as_ref().is_some_and(|c| c.thread.id == long));
    let shown =
        |s: &State| -> Vec<_> { s.open.as_ref().unwrap().turns.iter().map(|t| t.prompt.clone()).collect() };
    let older = |app: &mut App, count: usize| {
        let before = app.state.open.as_ref().unwrap().turns[0].id.clone();
        app.link.asks.send(Ask::Older { thread_id: long.clone(), before }).unwrap();
        app.until("older turns", |s| s.open.as_ref().unwrap().turns.len() == count);
    };
    assert_eq!(shown(&app.state), prompts[30..]);
    older(&mut app, 40);
    assert_eq!(shown(&app.state), prompts[10..]);

    daemon.runtime.unwrap().shutdown_background();
    drop(daemon.hub);
    app.until("offline", |s| s.offline.is_some());
    let _ = std::fs::remove_file(home.path().join(ADDRESS_FILE));
    let daemon = Daemon::start(home.path());
    app.until("online", |s| s.offline.is_none());
    let new = daemon.turn(&long, "new", TurnStatus::Completed);
    app.until("the new turn", |s| s.open.as_ref().unwrap().turn(&new.id).is_some());
    assert_eq!(shown(&app.state).len(), 41, "the older ones are still here");
    older(&mut app, 51);
    let mut all = prompts.clone();
    all.push("new".into());
    assert_eq!(shown(&app.state), all);
    assert!(!app.state.open.as_ref().unwrap().more);
    let rows = app.state.rows();
    assert_eq!(rows.len(), 101, "each prompt and answer once");
}

#[test]
fn output_opened_midway_goes_on_live() {
    let home = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(home.path());
    let thread = daemon.thread(None);
    let turn = daemon.turn(&thread, "run", TurnStatus::Running);
    let mut item = daemon.item(&turn, ItemKind::Command, ItemStatus::InProgress, "");
    let name = format!("{}.log", item.id);
    item.output_file = Some(name.clone());
    daemon.save(&turn, &item);
    let file = home.path().join("output").join(name);
    let mut app = App::new(home.path());
    app.open(&thread);
    let print = |n: usize| {
        let (file, thread, id) = (file.clone(), thread.clone(), item.id.clone());
        daemon.stream(move |s| {
            use std::io::Write;
            let text = format!("line {n}\n");
            let mut f = std::fs::File::options().create(true).append(true).open(file).unwrap();
            f.write_all(text.as_bytes()).unwrap();
            s.emit(&thread, Event::Output { item_id: id, text });
        });
    };
    (0..200).for_each(print);
    app.link.asks.send(Ask::Output { item_id: item.id.clone() }).unwrap();
    (200..400).for_each(print);
    let all: String = (0..400).map(|n| format!("line {n}\n")).collect();
    let output = |s: &State| s.open.as_ref().unwrap().outputs.get(&item.id).map(|o| o.text.clone());
    app.until("the output", |s| output(s).is_some_and(|o| o.len() >= all.len()));
    assert_eq!(output(&app.state).unwrap(), all);
}

#[test]
fn what_the_window_asks_for_reaches_the_daemon() {
    let home = tempfile::tempdir().unwrap();
    let daemon = Daemon::start(home.path());
    let mut app = App::new(home.path());
    app.until("the list", |s| s.loaded);
    let key = Key::New("x".into());
    let mut call = |method: &'static str, params: serde_json::Value| {
        app.link.asks.send(Ask::Do { key: key.clone(), method, params }).unwrap();
        daemon.run(async {
            loop {
                match app.link.news.recv().await.unwrap() {
                    News::Done { key: k, result } if k == key => return result,
                    news => app.state.apply(news),
                }
            }
        })
    };
    let thread = |cwd: &str| {
        serde_json::json!({ "id": "11111111-aaaa", "provider": "codex", "cwd": cwd, "model": null, "effort": null,
            "access": "workspace", "native_id": null, "worktree": null, "delegate": false, "parent_turn": null })
    };
    assert!(call("thread.new", thread("/does/not/exist")).unwrap_err().contains("/does/not/exist"));
    call("thread.new", thread("/tmp")).unwrap();
    // The same turn twice is one turn.
    let send = serde_json::json!({ "thread_id": "11111111-aaaa", "turn_id": "t1", "prompt": "hello" });
    call("turn.send", send.clone()).unwrap();
    call("turn.send", send).unwrap();
    call("thread.stop", serde_json::json!({ "thread_id": "11111111-aaaa" })).unwrap();
    let decision = serde_json::json!({ "approval_id": "none", "decision": Decision::AcceptForSession });
    assert!(call("approval.answer", decision).unwrap_err().contains("no approval"));
    let snapshot = daemon.run(daemon.hub.snapshot("11111111-aaaa".into())).unwrap();
    assert_eq!(snapshot.turns.len(), 1);
}
