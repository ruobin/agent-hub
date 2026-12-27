//! Draws the real window without a screen, feeds it news by hand and clicks in it.

use agent_hub::model::*;
use agent_hub_app::link::{Ask, Key, Link, News};
use agent_hub_app::ui::{Desk, StopDaemon, places};
use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AppContext as _, ElementId, Entity, Focusable as _, SharedString, SystemNotificationResponse,
    TestAppContext, VisualTestContext, px, size,
};
use serde_json::{Value, json};
use tokio::sync::mpsc::{Sender, UnboundedReceiver, channel, unbounded_channel};

struct App<'a> {
    news: Sender<News>,
    asks: UnboundedReceiver<Ask>,
    desk: Entity<Desk>,
    cx: &'a mut VisualTestContext,
}

impl<'a> App<'a> {
    fn open(cx: &'a mut TestAppContext) -> Self {
        cx.update(gpui_kit::init);
        let (news, rx) = channel(1000);
        let (tx, asks) = unbounded_channel();
        let mut desk = None;
        let window = cx.open_window(size(px(1360.), px(860.)), |window, cx| {
            let view = cx.new(|cx| Desk::new(Link { news: rx, asks: tx }, window, cx));
            desk = Some(view.clone());
            Root::new(view, window, cx)
        });
        let cx = Box::leak(Box::new(VisualTestContext::from_window(window.into(), cx)));
        Self { news, asks, desk: desk.unwrap(), cx }
    }

    fn send(&mut self, news: News) {
        self.news.try_send(news).unwrap();
        self.draw();
    }

    fn draw(&mut self) {
        self.cx.run_until_parked();
        self.cx.update(|window, cx| window.render_frame(cx));
        self.cx.run_until_parked();
    }

    fn click(&mut self, id: &str) {
        let id = ElementId::from(SharedString::from(id.to_owned()));
        self.cx.update(|window, cx| window.click(id, cx));
        self.draw();
    }

    fn shows(&mut self, id: &str) -> bool {
        let id = ElementId::from(SharedString::from(id.to_owned()));
        self.cx.update(|window, _| window.try_find(id).is_some())
    }

    fn write(&mut self, text: &str) {
        let input = self.desk.read_with(self.cx, |d, _| d.input().clone());
        self.cx.update(|window, cx| input.update(cx, |i, cx| i.set_value(text.to_owned(), window, cx)));
        self.draw();
    }

    fn written(&mut self) -> String {
        self.desk.read_with(self.cx, |d, cx| d.input().read(cx).value().to_string())
    }

    fn typing_goes_to_the_prompt(&mut self) -> bool {
        let input = self.desk.read_with(self.cx, |d, _| d.input().clone());
        self.cx.update(|window, cx| input.focus_handle(cx).is_focused(window))
    }

    /// Lets the approval buttons wake up.
    fn wait(&mut self) {
        self.cx.executor().advance_clock(std::time::Duration::from_secs(1));
        self.draw();
    }

    /// The one thing that was asked for.
    fn did(&mut self) -> (Key, &'static str, Value) {
        let mut all: Vec<_> = std::iter::from_fn(|| self.asks.try_recv().ok()).collect();
        all.retain(|a| matches!(a, Ask::Do { .. }));
        assert_eq!(all.len(), 1, "{all:?}");
        let Some(Ask::Do { key, method, params }) = all.pop() else { unreachable!() };
        (key, method, params)
    }

    fn answer(&mut self, key: &Key, result: Result<(), &str>) {
        self.send(News::Done { key: key.clone(), result: result.map_err(Into::into) });
    }

    fn list(&mut self, threads: Vec<ThreadSummary>) {
        self.send(News::Threads(HubSnapshot { seq: 1, threads }));
    }

    fn asked(&mut self) -> Vec<String> {
        self.asked_all().into_iter().filter(|a| !a.starts_with("Usage") && !a.starts_with("Models")).collect()
    }

    /// Also what the window asks for by itself from time to time.
    fn asked_all(&mut self) -> Vec<String> {
        std::iter::from_fn(|| self.asks.try_recv().ok()).map(|a| format!("{a:?}")).collect()
    }

    fn event(&mut self, seq: u64, event: Event) {
        self.send(News::Event(Envelope { seq, thread_id: "a".into(), event }));
    }

    fn scrolled_up(&mut self) -> bool {
        self.desk.read_with(self.cx, |d, cx| d.scroller().read(cx).is_scrolled_up())
    }
}

fn thread(id: &str) -> Thread {
    let v = json!({ "id": id, "cwd": "/w", "model": null, "effort": null, "access": "workspace", "native_id": null });
    serde_json::from_value(v).unwrap()
}

fn summary(id: &str, status: &str, at: i64) -> ThreadSummary {
    serde_json::from_value(json!({ "thread": thread(id), "title": id, "status": status, "error": null,
        "approvals": [], "archived": false, "created_at": at, "updated_at": at, "parent": null }))
    .unwrap()
}

fn turn(id: &str, status: &str) -> Turn {
    serde_json::from_value(
        json!({ "id": id, "thread_id": "a", "prompt": id, "status": status, "native_id": null,
        "error": null, "created_at": 1, "ended_at": null }),
    )
    .unwrap()
}

fn item(id: &str, turn: &str, kind: &str, text: &str) -> Item {
    serde_json::from_value(json!({ "id": id, "turn_id": turn, "native_id": id, "kind": kind,
        "status": "in_progress", "title": "ls", "text": text, "exit_code": null, "output_file": null }))
    .unwrap()
}

fn opened(id: &str, turns: Vec<Turn>, items: Vec<Item>, more: bool) -> News {
    let s = json!({ "seq": 1, "thread": thread(id), "turns": turns, "items": items, "approvals": [],
        "delegated": [], "more": more });
    News::Opened(serde_json::from_value(s).unwrap())
}

#[gpui_kit::test]
fn opens_threads_and_shows_output_on_a_click(cx: &mut TestAppContext) {
    let mut app = App::open(cx);
    app.send(News::Offline("no daemon".into()));
    assert!(app.shows("offline"));
    assert_eq!(app.asked(), ["Start"]);
    let threads = vec![summary("a", "running", 2), summary("b", "completed", 1)];
    app.send(News::Threads(HubSnapshot { seq: 1, threads }));
    assert!(!app.shows("offline"));
    // The first one that matters opens by itself.
    assert_eq!(app.asked(), [r#"Open("a")"#]);

    app.send(opened("a", vec![turn("t", "running")], vec![item("c", "t", "command", "")], false));
    app.click("item-c");
    assert_eq!(app.asked(), [r#"Output { item_id: "c" }"#]);
    app.send(News::Output {
        item_id: "c".into(),
        end: OutputEnd { seq: 2, text: "one\n".into(), whole: true },
    });
    app.event(2, Event::Output { item_id: "c".into(), text: "one\n".into() });
    app.event(3, Event::Output { item_id: "c".into(), text: "two\n".into() });
    let text = app.desk.read_with(app.cx, |d, _| d.state().open.as_ref().unwrap().outputs["c"].text.clone());
    assert_eq!(text, "one\ntwo\n");
    // Read again after a lost connection, because lines may be missing.
    app.send(opened("a", vec![turn("t", "running")], vec![item("c", "t", "command", "")], false));
    assert_eq!(app.asked(), [r#"Output { item_id: "c" }"#]);

    app.click("thread-b");
    assert_eq!(app.asked(), [r#"Open("b")"#]);
    // Late news about the thread before.
    app.event(4, Event::Turn { turn: turn("t", "completed") });
    app.send(opened("a", vec![turn("t", "running")], vec![], false));
    assert!(app.desk.read_with(app.cx, |d, _| d.state().open.is_none() && d.rows().is_empty()));
    app.send(opened("b", vec![], vec![], false));
    app.desk.read_with(app.cx, |d, _| {
        assert_eq!(d.selected(), Some("b"));
        assert_eq!(d.rows().len(), 0);
    });
}

#[gpui_kit::test]
fn follows_new_text_unless_the_reader_scrolled_up(cx: &mut TestAppContext) {
    let mut app = App::open(cx);
    app.send(News::Threads(HubSnapshot { seq: 1, threads: vec![summary("a", "running", 1)] }));
    let turns: Vec<_> = (0..20).map(|n| turn(&format!("t{n}"), "completed")).collect();
    let mut items: Vec<_> = (0..20)
        .map(|n| item(&format!("m{n}"), &format!("t{n}"), "message", &"line\n\n".repeat(10)))
        .collect();
    items.push(item("live", "t19", "message", "x"));
    app.send(opened("a", turns, items, true));
    for n in 0..50 {
        app.event(n + 2, Event::Text { item_id: "live".into(), text: "more\n\n".into() });
    }
    assert!(!app.scrolled_up(), "follows the text");

    let scroller = app.desk.read_with(app.cx, |d, _| d.scroller().clone());
    scroller.update(app.cx, |s, cx| s.scroll_to_item(5, cx));
    app.draw();
    assert!(app.scrolled_up());
    for n in 0..20 {
        app.event(n + 60, Event::Text { item_id: "live".into(), text: "more\n\n".into() });
    }
    assert!(app.scrolled_up(), "stays where the reader is");
    // Older turns come in above without moving what is on screen.
    let place = |app: &mut App| {
        app.desk.read_with(app.cx, |d, cx| {
            let top = d.scroller().read(cx).logical_scroll_top();
            (d.rows()[top.item_ix].clone(), top.offset_in_item)
        })
    };
    let before = place(&mut app);
    let old: Vec<_> = (0..5).map(|n| turn(&format!("old{n}"), "completed")).collect();
    app.send(News::Older { before: "t0".into(), page: Page { turns: old, items: vec![], more: false } });
    assert_eq!(place(&mut app), before);
}

fn approval(id: &str, detail: &str) -> Approval {
    serde_json::from_value(
        json!({ "id": id, "turn_id": "t", "kind": "command", "detail": detail, "reason": null,
        "status": "open", "decision": null }),
    )
    .unwrap()
}

fn asking(id: &str, provider: Provider, approvals: Vec<Approval>) -> ThreadSummary {
    let mut t = summary(id, "running", 1);
    t.thread.provider = provider;
    t.approvals = approvals;
    t
}

#[gpui_kit::test]
fn a_prompt_leaves_the_box_only_when_the_daemon_has_it(cx: &mut TestAppContext) {
    let mut app = App::open(cx);
    app.list(vec![summary("a", "completed", 2), summary("b", "completed", 1)]);
    app.send(opened("a", vec![], vec![], false));
    app.asked();
    app.click("send");
    assert_eq!(app.asked(), [""; 0], "nothing to send");

    app.write(" fix it\n");
    app.click("send");
    let (key, method, first) = app.did();
    assert_eq!((method, &first["prompt"], &first["thread_id"]), ("turn.send", &json!("fix it"), &json!("a")));
    app.click("send");
    assert_eq!(app.asked(), [""; 0], "it is on its way");
    app.answer(&key, Err("lost the connection to the daemon"));
    assert_eq!(app.written(), " fix it\n");
    // Once more, as the same turn.
    app.click("send");
    let (key, _, again) = app.did();
    assert_eq!(first, again);
    app.write("fix it\nand test it");
    app.answer(&key, Ok(()));
    assert_eq!(app.written(), "and test it", "what came later stays");
    app.click("send");
    let (_, _, other) = app.did();
    assert_ne!(first["turn_id"], other["turn_id"]);

    // Each thread keeps its own text, also when the answer comes while another is open.
    app.click("thread-b");
    assert_eq!(app.written(), "");
    app.send(opened("b", vec![], vec![], false));
    app.write("for b");
    app.answer(&key, Ok(()));
    app.click("thread-a");
    assert_eq!(app.written(), "");
    app.click("thread-b");
    assert_eq!(app.written(), "for b");
}

#[gpui_kit::test]
fn a_prompt_that_arrived_without_an_answer_leaves_the_box(cx: &mut TestAppContext) {
    let mut app = App::open(cx);
    app.list(vec![summary("a", "completed", 1)]);
    app.send(opened("a", vec![], vec![], false));
    app.asked();
    app.write("fix it");
    app.click("send");
    let (key, _, params) = app.did();
    app.answer(&key, Err("lost the connection to the daemon"));
    app.send(News::Offline("gone".into()));
    app.click("send");
    assert_eq!(app.asked(), [""; 0], "not while there is no daemon");
    app.list(vec![summary("a", "running", 1)]);
    app.send(opened("a", vec![turn(params["turn_id"].as_str().unwrap(), "running")], vec![], false));
    assert_eq!(app.written(), "");
}

#[gpui_kit::test]
fn a_click_cannot_answer_an_approval_that_just_moved_there(cx: &mut TestAppContext) {
    let mut app = App::open(cx);
    let (one, two) = (approval("1", "ls"), approval("2", "rm -rf /"));
    app.list(vec![asking("a", Provider::Codex, vec![one, two.clone()])]);
    app.click("open-inbox");
    app.asked();
    app.click("allow-1");
    assert_eq!(app.asked(), [""; 0], "it only just appeared");
    app.wait();
    app.click("allow-1");
    let (key, method, params) = app.did();
    assert_eq!((method, params), ("approval.answer", json!({ "approval_id": "1", "decision": "accept" })));
    app.click("deny-1");
    assert_eq!(app.asked(), [""; 0], "one answer is on its way");
    app.answer(&key, Ok(()));
    app.send(News::Thread(asking("a", Provider::Codex, vec![two])));
    app.click("allow-2");
    assert_eq!(app.asked(), [""; 0], "the second half of a double click");
    app.wait();
    app.click("session-2");
    assert_eq!(app.did().2["decision"], json!("accept_for_session"));

    app.list(vec![asking("a", Provider::Antigravity, vec![approval("3", "ls")])]);
    assert!(app.shows("approval-3") && !app.shows("session-3"), "Antigravity only offers once");
    app.wait();
    app.send(News::Offline("gone".into()));
    app.click("deny-3");
    assert_eq!(app.asked(), [""; 0]);
}

#[gpui_kit::test]
fn stops_and_repeats_a_turn_once(cx: &mut TestAppContext) {
    let mut app = App::open(cx);
    app.list(vec![summary("a", "running", 1)]);
    app.send(opened("a", vec![turn("t", "running")], vec![], false));
    app.asked();
    assert!(!app.shows("again-t"));
    app.click("stop");
    let (key, method, _) = app.did();
    assert_eq!(method, "thread.stop");
    app.answer(&key, Ok(()));
    app.event(2, Event::Turn { turn: turn("t", "needs_review") });
    assert!(app.shows("again-t"));
    app.event(3, Event::Turn { turn: turn("t", "interrupted") });
    app.click("again-t");
    let (key, method, first) = app.did();
    assert_eq!((method, &first["prompt"]), ("turn.send", &json!("t")));
    app.answer(&key, Ok(()));
    // Before the new turn shows up.
    app.click("again-t");
    assert_eq!(app.did().2, first);
    app.event(4, Event::Turn { turn: turn("new", "queued") });
    assert!(!app.shows("again-t"));
}

/// Fills in the form and presses Start.
fn start(app: &mut App, folder: &str) -> (Key, &'static str, Value) {
    app.click("new-thread");
    let form = app.desk.read_with(app.cx, |d, _| d.form().unwrap().clone());
    app.cx.update(|window, cx| form.update(cx, |f, cx| f.write("build it", folder, window, cx)));
    app.draw();
    app.click("start");
    app.did()
}

#[gpui_kit::test]
fn a_new_thread_opens_and_gets_its_task(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().canonicalize().unwrap().to_str().unwrap().to_owned();
    let mut app = App::open(cx);
    app.list(vec![summary("a", "completed", 1)]);
    app.send(opened("a", vec![], vec![], false));
    app.write("a draft for a");
    app.asked();
    let (key, method, params) = start(&mut app, &folder);
    assert_eq!(
        (method, &params["cwd"], &params["access"]),
        ("thread.new", &json!(folder), &json!("workspace"))
    );
    app.answer(&key, Err("the disk is full"));
    // Nothing is lost, and with a repository it gets a worktree.
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    app.draw();
    app.click("start");
    let (key, method, params) = app.did();
    assert_eq!((method, &params["thread"]["cwd"]), ("thread.new_in_worktree", &json!(folder)));
    let id = params["thread"]["id"].as_str().unwrap().to_owned();
    app.answer(&key, Ok(()));
    let (_, method, params) = app.did();
    assert_eq!((method, params["thread_id"].as_str()), ("turn.send", Some(id.as_str())));
    assert_eq!(params["prompt"], "build it");
    app.send(News::Thread(summary(&id, "running", 9)));
    app.send(opened(&id, vec![], vec![], false));
    app.wait();
    assert!(app.typing_goes_to_the_prompt());
    // Neither does an answered approval keep the keyboard.
    let mut asks = approval("1", "ls");
    asks.turn_id = "t".into();
    app.send(News::Event(Envelope { seq: 5, thread_id: id, event: Event::Approval { approval: asks } }));
    app.wait();
    app.click("allow-1");
    assert!(app.typing_goes_to_the_prompt());
    // A late second answer must not send anything.
    app.click("thread-a");
    app.asked();
    app.answer(&key, Ok(()));
    assert_eq!(app.asked(), [""; 0]);
    assert_eq!(app.written(), "a draft for a");
}

#[gpui_kit::test]
fn a_new_thread_whose_answer_was_lost_opens_but_sends_nothing(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(cx);
    app.list(vec![]);
    let (key, _, params) = start(&mut app, dir.path().to_str().unwrap());
    app.answer(&key, Err("lost the connection to the daemon"));
    app.send(News::Offline("gone".into()));
    let id = params["id"].as_str().unwrap();
    app.list(vec![summary(id, "completed", 1)]);
    assert_eq!(app.asked(), [format!("Open({id:?})")]);
    assert_eq!(app.written(), "build it");
    assert!(app.desk.read_with(app.cx, |d, _| d.form().is_none()));
}

#[gpui_kit::test]
fn a_first_thread_gets_its_task_although_it_is_listed_before_the_answer(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::open(cx);
    app.list(vec![]);
    let (key, _, params) = start(&mut app, dir.path().to_str().unwrap());
    let id = params["id"].as_str().unwrap().to_owned();
    let new = ThreadSummary { status: None, ..summary(&id, "completed", 1) };
    app.send(News::Thread(new));
    assert_eq!(app.asked(), [""; 0]);
    app.click("cancel");
    app.wait();
    app.click(&format!("thread-{id}"));
    app.send(opened(&id, vec![], vec![], false));
    app.asked();
    app.answer(&key, Ok(()));
    let (_, method, params) = app.did();
    assert_eq!(
        (method, &params["prompt"], params["thread_id"].as_str()),
        ("turn.send", &json!("build it"), Some(&*id))
    );
    app.wait();
    assert!(!app.shows("start"), "the form is gone");
}

#[gpui_kit::test]
fn starts_the_daemon_once_by_itself_and_then_on_a_click(cx: &mut TestAppContext) {
    let mut app = App::open(cx);
    app.send(News::Offline("none".into()));
    app.send(News::Offline("none".into()));
    assert_eq!(app.asked(), ["Start"]);
    app.click("start-daemon");
    assert_eq!(app.asked(), [""; 0], "it is starting");
    app.answer(&Key::StartDaemon, Err("no hub"));
    app.click("start-daemon");
    assert_eq!(app.asked(), ["Start"]);
    app.answer(&Key::StartDaemon, Ok(()));
    app.list(vec![]);
    assert!(!app.shows("offline"));
    // Stopped later, perhaps on purpose.
    app.send(News::Offline("gone".into()));
    assert_eq!(app.asked(), [""; 0]);
    app.click("start-daemon");
    assert_eq!(app.asked(), ["Start"]);
}

#[gpui_kit::test]
fn stops_the_daemon_only_after_asking(cx: &mut TestAppContext) {
    let mut app = App::open(cx);
    app.list(vec![summary("a", "running", 1)]);
    app.send(opened("a", vec![], vec![], false));
    app.asked();
    app.cx.dispatch_action(StopDaemon);
    app.draw();
    assert_eq!(app.asked(), [""; 0]);
    // Cancel has the focus.
    app.cx.update(|window, cx| window.press("enter", cx));
    app.draw();
    assert_eq!(app.asked(), [""; 0]);
    app.wait();
    app.cx.dispatch_action(StopDaemon);
    app.draw();
    app.click("ok");
    let (key, method, _) = app.did();
    assert_eq!((key, method), (Key::StopDaemon, "hub.stop"));
}

#[gpui_kit::test]
fn tells_what_happens_while_the_user_is_elsewhere(cx: &mut TestAppContext) {
    let mut app = App::open(cx);
    let told = |app: &mut App| -> Vec<String> {
        app.cx.shown_system_notifications().iter().map(|n| format!("{}: {}", n.title, n.body)).collect()
    };
    app.cx.update(|_, cx| cx.set_app_identity("test", "test"));
    let ask = |id: &str| asking("a", Provider::Codex, vec![approval(id, "secret command")]);
    app.cx.deactivate_window();
    app.list(vec![ask("1"), summary("b", "running", 1), summary("old", "completed", 1)]);
    assert!(told(&mut app).is_empty(), "nothing of this is new");
    app.send(News::Thread(ask("1")));
    app.send(News::Thread(summary("old", "completed", 2)));
    assert!(told(&mut app).is_empty());

    app.send(News::Thread(ask("2")));
    app.send(News::Thread(summary("b", "completed", 2)));
    assert_eq!(told(&mut app), ["Codex needs your approval: a", "Codex is done: b"]);
    // What the user stopped, and what works for another thread.
    app.send(News::Thread(summary("c", "running", 1)));
    app.send(News::Thread(summary("c", "interrupted", 2)));
    let child = |status: &str| ThreadSummary { parent: Some("b".into()), ..summary("d", status, 1) };
    app.send(News::Thread(child("running")));
    app.send(News::Thread(child("completed")));
    assert_eq!(told(&mut app).len(), 2);
    // Answered in the terminal.
    app.send(News::Thread(summary("a", "running", 3)));
    assert_eq!(app.cx.dismissed_system_notifications(), ["a"]);
    // After a lost connection.
    app.list(vec![summary("a", "needs_review", 4), summary("b", "completed", 2)]);
    assert_eq!(told(&mut app).len(), 3);

    let click = SystemNotificationResponse { tag: "b".into(), action_id: None };
    app.cx.simulate_system_notification_response(click);
    app.draw();
    assert_eq!(app.desk.read_with(app.cx, |d, _| d.selected().map(str::to_owned)).as_deref(), Some("b"));
    app.cx.update(|window, _| window.activate_window());
    app.draw();
    app.send(News::Thread(summary("b", "running", 5)));
    app.send(News::Thread(summary("b", "failed", 6)));
    assert_eq!(told(&mut app).len(), 3, "the user is looking");
}

#[gpui_kit::test]
fn the_list_shows_how_many_agents_a_thread_started(cx: &mut TestAppContext) {
    let mut app = App::open(cx);
    app.list(vec![summary("a", "running", 1), summary("b", "running", 1)]);
    assert!(!app.shows("agents-a"));
    let subagents = Subagents { total: 1, working: 1 };
    app.send(News::Thread(ThreadSummary { subagents, ..summary("a", "running", 1) }));
    assert!(app.shows("agents-a"));
    assert!(!app.shows("agents-b"));
}

fn node(id: &str, parent: Option<&str>, kind: &str) -> Node {
    let v = json!({ "id": id, "parent": parent, "kind": kind, "thread": id, "provider": "claude", "title": id,
        "status": "working", "started_at": 1, "ended_at": null });
    serde_json::from_value(v).unwrap()
}

#[test]
fn the_map_puts_parents_in_the_middle_of_what_they_started() {
    let nodes = [
        node("root", None, "thread"),
        node("x", Some("root"), "agent"),
        node("y", Some("root"), "agent"),
        node("y1", Some("y"), "agent"),
        node("y2", Some("y"), "agent"),
        node("lost", Some("gone"), "agent"),
    ];
    assert_eq!(places(&nodes), [(0, 0.75), (1, 0.), (1, 1.5), (2, 1.), (2, 2.), (0, 3.)]);
    assert!(places(&[]).is_empty());
}

#[gpui_kit::test]
fn the_map_keeps_up_and_opens_threads(cx: &mut TestAppContext) {
    let mut app = App::open(cx);
    let working = |id: &str| ThreadSummary {
        subagents: Subagents { total: 1, working: 1 },
        ..summary(id, "running", 1)
    };
    app.list(vec![working("a"), summary("b", "running", 1)]);
    app.click("thread-a");
    app.send(opened("a", vec![turn("t", "running")], vec![], false));
    app.asked();
    app.click("map-button");
    assert_eq!(app.asked(), [r#"Graph("a")"#]);
    // Two changes while the answer is on its way need only one more look.
    app.send(News::Thread(working("a")));
    app.send(News::Thread(working("a")));
    assert!(app.asked().is_empty());
    let graph = Graph { nodes: vec![node("a", None, "thread"), node("b", Some("a"), "thread")] };
    app.send(News::Graph { thread: "a".into(), result: Ok(graph.clone()) });
    assert_eq!(app.asked(), [r#"Graph("a")"#]);
    assert!(app.shows("node-a") && app.shows("node-b"));
    app.send(News::Graph { thread: "a".into(), result: Err("away".into()) });
    assert!(app.shows("node-b"), "an error takes nothing away");
    assert!(app.asked().is_empty());

    app.click("node-b");
    assert!(!app.shows("map"));
    assert_eq!(app.desk.read_with(app.cx, |d, _| d.selected().map(str::to_owned)).as_deref(), Some("b"));
    app.send(News::Graph { thread: "a".into(), result: Ok(graph) });
    assert!(!app.shows("map"), "it was for another thread");
}

fn session(id: &str, thread: Option<&str>) -> Session {
    serde_json::from_value(
        json!({ "id": id, "title": id, "cwd": "/w", "updated_at": 5, "scripted": false, "thread": thread }),
    )
    .unwrap()
}

#[gpui_kit::test]
fn imports_the_chosen_sessions_and_opens_the_first(cx: &mut TestAppContext) {
    let mut app = App::open(cx);
    app.list(vec![summary("a", "completed", 1)]);
    app.asked();
    app.click("import");
    let text = app.desk.read_with(app.cx, |d, cx| d.importer().unwrap().read(cx).search_box().clone());
    assert!(app.cx.update(|window, cx| text.focus_handle(cx).is_focused(window)));
    assert!(app.asked()[0].starts_with("Sessions { n: 1, query: SessionQuery { provider: Claude"));
    let found = |ids: &[&str]| Sessions { sessions: ids.iter().map(|i| session(i, None)).collect(), more: 0 };
    app.send(News::Sessions { n: 0, result: Ok(found(&["late"])) });
    assert!(!app.shows("session-late"), "an answer to an earlier search");
    app.send(News::Sessions { n: 1, result: Ok(found(&["x", "y", "z"])) });
    for id in ["session-x", "session-y", "session-z", "session-y"] {
        app.click(id);
    }
    app.click("start-import");
    let asked = app.asked();
    assert!(asked.len() == 1 && asked[0].matches("Import {").count() == 2, "{asked:?}");
    app.click("start-import");
    assert!(app.asked().is_empty(), "not twice");

    let done = |id: &str| Imported { thread: thread(id), turns: 1 };
    app.send(News::Imported { session: "x".into(), result: Ok(done("new-x")) });
    app.send(News::Imported { session: "z".into(), result: Err("no prompts".into()) });
    assert!(app.shows("session-z"), "it stays, to tell about the problem");
    app.click("start-import");
    assert!(app.asked()[0].contains("\"z\""), "only what is left");
    app.send(News::Imported { session: "z".into(), result: Ok(done("new-z")) });
    app.draw();
    assert!(app.desk.read_with(app.cx, |d, _| d.importer().is_none()));
    assert_eq!(app.desk.read_with(app.cx, |d, _| d.selected().map(str::to_owned)).as_deref(), Some("new-x"));
}

#[gpui_kit::test]
fn antigravity_starts_with_the_folder_of_the_open_thread(cx: &mut TestAppContext) {
    let mut app = App::open(cx);
    app.list(vec![summary("a", "completed", 1)]);
    app.send(opened("a", vec![], vec![], false));
    app.click("import");
    app.asked();
    let last = |app: &mut App| app.asked().pop().unwrap();
    app.click("Antigravity");
    assert!(last(&mut app).contains(r#"provider: Antigravity, folder: Some("/w")"#));
    app.click("Codex");
    assert!(last(&mut app).contains("provider: Codex, folder: None"), "it was not the user's choice");
}

#[gpui_kit::test]
fn plans_are_asked_for_once_connected_and_on_a_click(cx: &mut TestAppContext) {
    let mut app = App::open(cx);
    assert!(app.asked_all().iter().all(|a| !a.starts_with("Usage")));
    app.list(vec![]);
    assert!(app.asked_all().contains(&"Usage(false)".into()));
    app.list(vec![]);
    assert!(app.asked_all().iter().all(|a| !a.starts_with("Usage")), "one is on its way");
    let limit = |minutes: i64, used: f64| json!({ "main": true, "name": null, "minutes": minutes, "used": used, "resets_at": null });
    let plan = |provider: &str, limits: Value| json!({ "provider": provider, "plan": null, "limits": limits, "checked_at": 1, "error": null });
    let all = json!([plan("claude", json!([limit(300, 40.), limit(10080, 95.)])), plan("codex", json!([]))]);
    app.send(News::Usage(Ok(serde_json::from_value(all).unwrap())));
    assert!(app.shows("plan-claude") && app.shows("plan-codex") && !app.shows("plan-antigravity"));
    app.click("plan-claude");
    assert_eq!(app.asked_all(), ["Usage(true)"]);
    app.send(News::Usage(Err("away".into())));
    assert!(app.shows("plan-claude"), "an error takes nothing away");
}

#[gpui_kit::test]
fn a_prompt_joins_the_work_or_waits_for_its_end(cx: &mut TestAppContext) {
    let mut app = App::open(cx);
    app.list(vec![summary("a", "running", 1)]);
    app.click("thread-a");
    app.send(opened("a", vec![turn("t", "running")], vec![], false));
    app.asked();
    assert!(!app.shows("queue"), "nothing to queue yet");
    app.write("this too");
    app.click("send");
    let (key, method, params) = app.did();
    assert_eq!((method, &params["now"], &params["prompt"]), ("turn.send", &json!(true), &json!("this too")));
    app.answer(&key, Ok(()));
    assert_eq!(app.written(), "");
    app.write("and then this");
    app.click("queue");
    assert_eq!(app.did().2["now"], false);

    // Added, then too late, so it moves below as a turn of its own.
    let rows = |app: &mut App| app.desk.read_with(app.cx, |d, _| d.state().rows().len());
    let before = rows(&mut app);
    let mut added = item("x", "t", "prompt", "this too");
    app.event(2, Event::Item { item: added.clone() });
    assert_eq!(rows(&mut app), before + 1);
    added.status = ItemStatus::Interrupted;
    app.event(3, Event::Item { item: added });
    app.event(4, Event::Turn { turn: turn("t", "completed") });
    app.event(5, Event::Turn { turn: turn("x", "running") });
    assert_eq!(rows(&mut app), 3, "two prompts, and that the second runs");
}

#[gpui_kit::test]
fn a_copy_opens_once_it_is_made(cx: &mut TestAppContext) {
    let mut app = App::open(cx);
    app.list(vec![summary("a", "running", 1)]);
    app.click("thread-a");
    app.send(opened("a", vec![turn("t", "running")], vec![], false));
    app.asked();
    app.write("aside");
    app.click("alongside");
    app.cx.simulate_keystrokes("down enter");
    app.draw();
    let (key, method, first) = app.did();
    assert_eq!((method, &first["from"], &first["worktree"]), ("thread.fork", &json!("a"), &json!(true)));
    app.answer(&key, Err("not a git repository"));
    assert_eq!(app.written(), "aside", "a failure takes nothing away");
    app.click("alongside");
    app.cx.simulate_keystrokes("down enter");
    app.draw();
    let (key, _, again) = app.did();
    assert_eq!(first, again, "the same copy, not a second one");
    app.answer(&key, Ok(()));
    let id = first["id"].as_str().unwrap().to_owned();
    assert_eq!(app.asked(), [format!("Open({id:?})")]);
    assert_eq!(app.written(), "");
    let mut copy = thread(&id);
    copy.forked_from = Some(Origin { thread_id: "a".into(), native_id: "n".into(), cwd: "/w".into() });
    let s = json!({ "seq": 1, "thread": copy, "turns": [], "items": [], "approvals": [], "delegated": [], "more": false });
    app.send(News::Opened(serde_json::from_value(s).unwrap()));
    app.click("origin");
    assert_eq!(app.asked(), ["Open(\"a\")"]);
}

#[gpui_kit::test]
fn plans_are_asked_for_every_minute(cx: &mut TestAppContext) {
    let mut app = App::open(cx);
    app.cx.update(|window, _| window.activate_window());
    app.list(vec![]);
    app.send(News::Usage(Ok(vec![])));
    app.asked_all();
    let long_ago = std::time::Instant::now() - std::time::Duration::from_secs(50);
    app.desk.update(app.cx, |d, _| d.set_plans_asked(long_ago));
    app.cx.executor().advance_clock(std::time::Duration::from_secs(10));
    app.draw();
    assert!(app.asked_all().is_empty(), "less than a minute ago");
    let long_ago = std::time::Instant::now() - std::time::Duration::from_secs(60);
    app.desk.update(app.cx, |d, _| d.set_plans_asked(long_ago));
    app.cx.executor().advance_clock(std::time::Duration::from_secs(10));
    app.draw();
    assert_eq!(app.asked_all(), ["Usage(false)"]);
}

fn models(provider: Provider) -> News {
    let model = |id: &str, name: &str, efforts: &[&str]| json!({ "id": id, "name": name, "about": null, "efforts": efforts, "older": id == "old", "same_as": null });
    let all = json!([
        model("big", "Big 2", &["low", "high"]),
        model("small", "Small 2", &["low"]),
        model("old", "Big 1", &[])
    ]);
    News::Models { provider, result: Ok(serde_json::from_value(all).unwrap()) }
}

#[gpui_kit::test]
fn the_model_changes_in_a_conversation(cx: &mut TestAppContext) {
    let mut app = App::open(cx);
    app.list(vec![summary("a", "running", 1)]);
    app.click("thread-a");
    let mut snapshot = opened("a", vec![turn("t", "running")], vec![], false);
    if let News::Opened(s) = &mut snapshot {
        s.thread.model = Some("big".into());
        s.thread.effort = Some("high".into());
    }
    app.send(snapshot);
    assert!(app.asked_all().contains(&"Models(Codex)".into()));
    assert!(!app.shows("effort"), "nobody knows its efforts yet");
    app.send(models(Provider::Codex));
    assert!(app.shows("effort"));
    app.click("model");
    app.cx.simulate_keystrokes("down down enter");
    app.draw();
    let (key, method, p) = app.did();
    // It has no high effort.
    assert_eq!(
        (method, p),
        ("thread.set_model", json!({ "thread_id": "a", "model": "small", "effort": "low" }))
    );
    app.answer(&key, Ok(()));
    let mut now = summary("a", "running", 1);
    now.thread.model = Some("small".into());
    now.thread.effort = Some("low".into());
    app.send(News::Thread(now));
    app.click("effort");
    app.cx.simulate_keystrokes("down enter");
    app.draw();
    assert_eq!(app.did().2, json!({ "thread_id": "a", "model": "small", "effort": "low" }));
}

#[gpui_kit::test]
fn a_new_thread_gets_the_chosen_model(cx: &mut TestAppContext) {
    let mut app = App::open(cx);
    app.list(vec![]);
    app.click("new-thread");
    assert!(app.asked_all().contains(&"Models(Codex)".into()));
    app.send(models(Provider::Codex));
    app.click("new-model");
    app.cx.simulate_keystrokes("down down enter");
    app.draw();
    app.click("new-effort");
    app.cx.simulate_keystrokes("down enter");
    app.draw();
    let form = app.desk.read_with(app.cx, |d, _| d.form().cloned()).unwrap();
    let dir = std::env::temp_dir();
    app.cx.update(|window, cx| form.update(cx, |f, cx| f.write("do it", dir.to_str().unwrap(), window, cx)));
    app.draw();
    app.click("start");
    let p = app.did().2;
    let thread = if p["thread"].is_object() { &p["thread"] } else { &p };
    assert_eq!((&thread["model"], &thread["effort"]), (&json!("big"), &json!("low")));
}
