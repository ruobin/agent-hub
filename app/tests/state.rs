//! How threads are grouped, and what a conversation shows.

use agent_hub::model::*;
use agent_hub_app::link::News;
use agent_hub_app::state::{Group, Row, State};
use serde_json::json;

fn thread(id: &str, status: Option<&str>, at: i64, parent: Option<&str>, asks: bool) -> ThreadSummary {
    let approval = json!({ "id": format!("a-{id}"), "turn_id": "t", "kind": "command", "detail": "ls",
        "reason": null, "status": "open", "decision": null });
    let v = json!({
        "thread": { "id": id, "cwd": "/w", "model": null, "effort": null, "access": "workspace", "native_id": null,
            "parent_turn": parent.map(|_| "t") },
        "title": id, "status": status, "error": null, "approvals": if asks { vec![approval] } else { vec![] },
        "archived": false, "created_at": at, "updated_at": at, "parent": parent,
    });
    serde_json::from_value(v).unwrap()
}

fn list(threads: Vec<ThreadSummary>) -> State {
    let mut s = State::default();
    s.apply(News::Threads(HubSnapshot { seq: 0, threads }));
    s
}

fn names(s: &State) -> Vec<(Group, Vec<String>)> {
    let family = |f: &agent_hub_app::state::Family| {
        let children: String = f.children.iter().map(|c| format!(" >{}", c.title)).collect();
        f.parent.title.clone() + &children
    };
    s.groups().iter().map(|(g, f)| (*g, f.iter().map(family).collect())).collect()
}

#[test]
fn threads_are_grouped_by_what_they_need() {
    let mut s = list(vec![
        thread("new", None, 1, None, false),
        thread("done", Some("completed"), 9, None, false),
        thread("failed", Some("failed"), 5, None, false),
        thread("busy", Some("queued"), 2, None, false),
        thread("unsure", Some("needs_review"), 3, None, false),
        thread("asks", Some("running"), 4, None, true),
        // Its parent goes on working, but the child needs you.
        thread("parent", Some("running"), 1, None, false),
        thread("child", Some("running"), 6, Some("parent"), true),
        thread("child of a hidden one", Some("completed"), 7, Some("gone"), false),
    ]);
    let want = |a: &[&str], b: &[&str], c: &[&str]| {
        let text = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        vec![(Group::NeedsYou, text(a)), (Group::Working, text(b)), (Group::Finished, text(c))]
    };
    let finished = ["done", "child of a hidden one", "failed", "new"];
    assert_eq!(names(&s), want(&["parent >child", "asks", "unsure"], &["busy"], &finished));
    s.apply(News::Thread(thread("child", Some("completed"), 8, Some("parent"), false)));
    assert_eq!(names(&s)[1].1, ["parent >child", "busy"]);
    let mut hidden = thread("done", Some("completed"), 9, None, false);
    hidden.archived = true;
    s.apply(News::Thread(hidden));
    assert_eq!(names(&s)[2].1.len(), 3);
}

#[test]
fn a_conversation_shows_what_matters() {
    let mut s = list(vec![
        thread("p", Some("running"), 1, None, false),
        thread("c", Some("running"), 2, Some("p"), true),
    ]);
    let turn = |id: &str, status: &str| {
        json!({ "id": id, "thread_id": "p", "prompt": id, "status": status, "native_id": null, "error": null,
            "created_at": 1, "ended_at": null })
    };
    let item = |id: &str, kind: &str, text: &str| {
        json!({ "id": id, "turn_id": "t", "native_id": id, "kind": kind, "status": "completed", "title": "x",
            "text": text, "exit_code": null, "output_file": null })
    };
    let snapshot = json!({
        "seq": 5, "thread": thread("p", None, 1, None, false).thread, "more": true,
        "turns": [turn("s", "completed"), turn("t", "running"), turn("u", "queued")],
        "items": [item("1", "reasoning", " "), item("2", "message", "hi"), item("3", "command", "")],
        "approvals": [], "delegated": [],
    });
    s.apply(News::Opened(serde_json::from_value(snapshot).unwrap()));
    let id = |s: &str| s.to_string();
    let rows = vec![
        Row::Older,
        Row::Prompt(id("s")),
        Row::Prompt(id("t")),
        Row::Item(id("2")),
        Row::Item(id("3")),
        Row::Child(id("c")),
        Row::End(id("t")),
        Row::Prompt(id("u")),
        Row::End(id("u")),
    ];
    assert_eq!(s.rows(), rows);
    // The child's question shows in its parent too.
    let asks = s.open_approvals();
    assert_eq!((asks.len(), asks[0].0.unwrap().title.as_str()), (1, "c"));
}

#[test]
fn folders_are_those_the_threads_were_made_for() {
    let mut inside = thread("w", Some("completed"), 5, None, false);
    inside.thread.cwd = "/hub/worktrees/1/shop/api".into();
    inside.thread.worktree = Some(Worktree {
        repo: "/code/shop/.git".into(),
        path: "/hub/worktrees/1/shop".into(),
        branch: "b".into(),
    });
    let mut top = inside.clone();
    (top.thread.id, top.updated_at) = ("top".into(), 4);
    top.thread.cwd = "/hub/worktrees/1/shop".into();
    let s = list(vec![inside, top, thread("x", None, 3, None, false), thread("y", None, 2, None, false)]);
    assert_eq!(s.folders(9), ["/code/shop/api", "/code/shop", "/w"]);
    assert_eq!(s.folders(1).len(), 1);
}

#[test]
fn agents_are_the_providers_own_and_the_threads_it_started() {
    let mut a = thread("a", Some("running"), 1, None, false);
    a.subagents = Subagents { total: 2, working: 1 };
    let b = thread("b", Some("running"), 2, Some("a"), true);
    let c = thread("c", Some("completed"), 3, Some("a"), false);
    let s = list(vec![a, b, c]);
    assert_eq!(s.agents("a"), Subagents { total: 4, working: 2 });
    assert_eq!(s.agents("b"), Subagents::default());
    // A daemon from before this says nothing about them.
    let mut old = serde_json::to_value(&s.threads["a"]).unwrap();
    old.as_object_mut().unwrap().remove("subagents");
    assert_eq!(serde_json::from_value::<ThreadSummary>(old).unwrap().subagents, Subagents::default());
}
