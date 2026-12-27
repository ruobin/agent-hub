//! Draws the real window without a screen, feeds it news by hand and clicks in it.

use agent_hub::model::*;
use agent_hub_app::link::{Ask, Link, News};
use agent_hub_app::ui::Desk;
use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AppContext as _, ElementId, Entity, SharedString, TestAppContext, VisualTestContext, px, size,
};
use serde_json::json;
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

    fn asked(&mut self) -> Vec<String> {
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
