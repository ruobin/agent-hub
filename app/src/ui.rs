//! The window: the list of threads on the left, and one conversation.

mod approvals;
mod daemon;
mod import;
mod map;
mod models;
mod new_thread;
mod prompt;
mod usage;

use crate::link::{Ask, Key, Link, News};
use crate::notices;
use crate::paint::{self, Painter, Side, Styles};
use crate::state::{Family, Group, Row, State, group};
use crate::text::{changes, last_lines, plain, short_path};
use agent_hub::agent::Choice;
use agent_hub::model::*;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogId;
use gpui_kit::component::input::{InputEvent, TextareaState};
use gpui_kit::component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_kit::component::text::{TextView, TextViewState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, StyledExt as _, Theme, TitleBar, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Div, ElementId, Entity, FocusHandle, Hsla,
    ImageSource, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, StyleRefinement, Styled as _, StyledText, Subscription, Task,
    TestSupportExt as _, Window, actions, div, px, rgb,
};
pub use import::Importer;
pub use map::places;
use models::Models;
pub use new_thread::Form;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use tokio::sync::mpsc::UnboundedSender;

/// How many finished threads to list before a button offers more.
const FINISHED: usize = 50;
/// Long text costs time to lay out, and few read all of it.
const MAX_LINES: usize = 300;
const MAX_PROMPT: usize = 3000;

actions!(agent_hub, [NewThread, ImportSession, StopDaemon]);

pub struct Desk {
    focus: FocusHandle,
    state: State,
    asks: UnboundedSender<Ask>,
    selected: Option<String>,
    rows: Vec<Row>,
    scroller: Entity<MessageScrollerState>,
    /// The agents' messages, laid out as Markdown once they have been on screen.
    texts: HashMap<String, Entity<TextViewState>>,
    paint: Painter,
    /// Commands, changes and long prompts that show all they have.
    unfolded: HashSet<String>,
    loading_older: bool,
    finished_shown: usize,
    /// Shows all approvals instead of a conversation.
    inbox: bool,
    /// Asked for, and not answered yet.
    busy: HashSet<Key>,
    problems: HashMap<Key, String>,
    input: Entity<TextareaState>,
    /// The prompt box should get the keyboard once the thread is there. Before that it is not drawn.
    focus_input: bool,
    /// What was written for the threads that are not open.
    drafts: HashMap<String, String>,
    /// The turn's ID and prompt that a thread's next turn has, until the daemon is known to have it.
    /// Sending the same prompt again then cannot run it twice.
    sending: HashMap<String, (String, String)>,
    /// Copies that were asked for, by the thread that is copied.
    forking: HashMap<String, prompt::Copy>,
    /// The same for turns to repeat: the ID of the new one. Kept, since its news may come late.
    again: HashMap<String, String>,
    /// The approvals on show. Their buttons rest for a moment when these change, so that a click
    /// meant for one that just left does not answer the next.
    on_show: (bool, Vec<String>),
    settled: bool,
    _settle: Option<Task<()>>,
    /// Stays while hidden, so that nothing written in it is lost.
    form: Option<Entity<Form>>,
    dialog: Option<DialogId>,
    importer: Option<Entity<Importer>>,
    plans: usage::Plans,
    models: Entity<Models>,
    /// Shown instead of the conversation.
    map: Option<map::Map>,
    /// Started once by itself. After that the user decides.
    start_tried: bool,
    /// Threads with a notification that may still be on screen.
    noticed: HashMap<String, notices::Kind>,
    /// Where to remember that macOS has asked whether this app may show notifications. `None` once it has.
    introduce: Option<PathBuf>,
    _news: Task<()>,
    _subscriptions: Vec<Subscription>,
}

struct Colors {
    ask: Hsla,
    ask_background: Hsla,
    work: Hsla,
    bad: Hsla,
    added: Hsla,
    added_background: Hsla,
    removed: Hsla,
    removed_background: Hsla,
}

fn colors(cx: &App) -> Colors {
    let [ask, ask_background, work, bad, added, added_background, removed, removed_background] =
        if cx.theme().is_dark() {
            [0xffab66, 0x3a2a1c, 0x7db0ff, 0xff8f8f, 0x9ccfff, 0x1d2c40, 0xffb58a, 0x3a271d]
        } else {
            [0xa04a00, 0xfff1e3, 0x1f5fd0, 0xb3261e, 0x1a56b8, 0xe6effc, 0xa04a00, 0xfdeee1]
        };
    let c = |hex| rgb(hex).into();
    Colors {
        ask: c(ask),
        ask_background: c(ask_background),
        work: c(work),
        bad: c(bad),
        added: c(added),
        added_background: c(added_background),
        removed: c(removed),
        removed_background: c(removed_background),
    }
}

/// Puts the app's colours into the toolkit's two themes, so that they stay when the system switches
/// between light and dark.
fn set_theme(window: &mut Window, cx: &mut App) {
    paint::add_names();
    Theme::update(cx, |theme| {
        let light = ["#ffffff", "#f1f1f4", "#f7f7f9", "#d9d9e0", "#1a1a1f", "#5f5f6b"];
        let dark = ["#1b1b1e", "#242428", "#2c2c32", "#3a3a42", "#efeff2", "#a9a9b4"];
        let themes = [
            (&mut theme.light_theme, light, ["#1f5fd0", "#ffffff", "#1a50b0"]),
            (&mut theme.dark_theme, dark, ["#7db0ff", "#0b1a33", "#9cc3ff"]),
        ];
        for (config, colors, go) in themes {
            let [background, side, raised, line, ink, quiet] = colors.map(|c| Some(SharedString::from(c)));
            let config = Rc::make_mut(config);
            config.highlight = Some(paint::palette(config.mode.is_dark()));
            let c = &mut config.colors;
            c.background = background.clone();
            c.table = background.clone();
            c.popover = background;
            c.sidebar = side.clone();
            c.title_bar = side;
            c.muted = raised.clone();
            c.table_head = raised;
            c.border = line.clone();
            c.table_row_border = line.clone();
            c.accent = line;
            let [go, go_ink, go_hover] = go.map(|c| Some(SharedString::from(c)));
            c.primary = go.clone();
            c.primary_foreground = go_ink.clone();
            c.button_primary = go;
            c.button_primary_foreground = go_ink;
            c.button_primary_hover = go_hover.clone();
            c.button_primary_active = go_hover;
            c.foreground = ink.clone();
            c.popover_foreground = ink;
            c.muted_foreground = quiet.clone();
            c.table_head_foreground = quiet;
        }
    });
    Theme::sync_system_appearance(Some(window), cx);
}

fn agent(p: Provider) -> &'static str {
    match p {
        Provider::Codex => "Codex",
        Provider::Claude => "Claude",
        Provider::Antigravity => "Antigravity",
    }
}

fn folder(cwd: &str) -> &str {
    cwd.rsplit('/').find(|p| !p.is_empty()).unwrap_or(cwd)
}

fn standing(t: &ThreadSummary) -> &'static str {
    match t.status {
        _ if !t.approvals.is_empty() => "needs approval",
        None => "new",
        Some(TurnStatus::Queued | TurnStatus::Starting | TurnStatus::Running) => "working",
        Some(TurnStatus::Completed) => "done",
        Some(TurnStatus::Failed) => "failed",
        Some(TurnStatus::Interrupted) => "stopped",
        Some(TurnStatus::NeedsReview) => "needs a look",
    }
}

/// "2 agents, 1 working", or nothing for a thread that works alone.
fn agents(n: Subagents) -> Option<String> {
    let total = match n.total {
        0 => return None,
        1 => "1 agent".to_owned(),
        n => format!("{n} agents"),
    };
    Some(if n.working > 0 { format!("{total}, {} working", n.working) } else { total })
}

fn mono(cx: &App) -> Div {
    div().font_family(cx.theme().mono_font_family.clone()).text_size(px(12.5)).line_height(px(20.))
}

/// Code with its colours.
fn painted(code: impl Into<SharedString>, styles: Styles) -> StyledText {
    StyledText::new(code).with_highlights(styles)
}

/// A button that is not the main one.
fn second(id: impl Into<ElementId>, cx: &App) -> Button {
    Button::new(id).outline().border_1().border_color(cx.theme().border).bg(cx.theme().background)
}

fn quiet(text: impl Into<SharedString>, cx: &App) -> Div {
    div().text_size(px(13.)).text_color(cx.theme().muted_foreground).child(text.into())
}

impl Desk {
    pub fn new(link: Link, window: &mut Window, cx: &mut Context<Self>) -> Self {
        set_theme(window, cx);
        let appearance = cx.observe_window_appearance(window, |_, window, cx| {
            Theme::sync_system_appearance(Some(window), cx);
        });
        let Link { mut news, asks } = link;
        let listen = cx.spawn_in(window, async move |this, cx| {
            while let Some(first) = news.recv().await {
                let done = this.update_in(cx, |this, window, cx| {
                    this.apply(first, window, cx);
                    // All that has come meanwhile makes one new picture.
                    for _ in 0..500 {
                        let Ok(next) = news.try_recv() else { break };
                        this.apply(next, window, cx);
                    }
                    this.refresh(window, cx);
                });
                if done.is_err() {
                    return;
                }
            }
        });
        let models = cx.new(|_| Models::new(asks.clone()));
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 10).submit_on_enter(true));
        let entered = cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::PressEnter { shift: false, .. } => this.send(true, window, cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        });
        let activated = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.seen(cx);
                this.look_at_plans(window);
            }
        });
        Self::open_from_notices(window, cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            focus,
            state: State::default(),
            asks,
            selected: None,
            rows: Vec::new(),
            scroller: cx.new(|cx| MessageScrollerState::new(0, cx)),
            texts: HashMap::new(),
            paint: Painter::default(),
            unfolded: HashSet::new(),
            loading_older: false,
            finished_shown: FINISHED,
            inbox: false,
            busy: HashSet::new(),
            problems: HashMap::new(),
            input,
            focus_input: false,
            drafts: HashMap::new(),
            sending: HashMap::new(),
            forking: HashMap::new(),
            again: HashMap::new(),
            on_show: Default::default(),
            settled: true,
            _settle: None,
            form: None,
            dialog: None,
            importer: None,
            map: None,
            plans: usage::Plans::new(window, cx),
            models,
            start_tried: false,
            noticed: HashMap::new(),
            introduce: None,
            _news: listen,
            _subscriptions: vec![appearance, entered, activated],
        }
    }

    fn apply(&mut self, news: News, window: &mut Window, cx: &mut Context<Self>) {
        if let News::Done { key, result } = news {
            return self.done(key, result, window, cx);
        }
        let news = match news {
            News::Sessions { n, result } => return self.found(n, result, cx),
            News::Imported { session, result } => return self.imported(&session, result, window, cx),
            News::Models { provider, result } => {
                return self.models.update(cx, |m, cx| {
                    m.found(provider, result);
                    cx.notify();
                });
            }
            News::Usage(result) => return self.plans_found(result, cx),
            News::Graph { thread, result } => return self.mapped(&thread, result, cx),
            news => news,
        };
        // These come with every change to who works.
        if matches!(news, News::Thread(_) | News::Threads(_)) {
            self.update_map();
        }
        // An answer about the thread before may still be on its way.
        if let News::Opened(s) = &news
            && self.selected.as_ref() != Some(&s.thread.id)
        {
            return;
        }
        if let News::Opened(s) = &news {
            let provider = s.thread.provider;
            self.models.update(cx, |m, _| m.look(provider));
        }
        self.notify(&news, window, cx);
        self.daemon_news(&news, cx);
        let connected = matches!(news, News::Threads(_));
        self.state.apply(news);
        if connected {
            self.look_at_plans(window);
        }
    }

    /// Asks the daemon for something, unless that is already on its way.
    fn ask(&mut self, key: Key, method: &'static str, params: Value, cx: &mut Context<Self>) {
        if self.state.offline.is_none() && self.busy.insert(key.clone()) {
            self.problems.remove(&key);
            let _ = self.asks.send(Ask::Do { key, method, params });
            cx.notify();
        }
    }

    fn done(&mut self, key: Key, result: Result<(), String>, window: &mut Window, cx: &mut Context<Self>) {
        self.busy.remove(&key);
        match (key, result) {
            (Key::StartDaemon, Ok(())) => {}
            // It ends its agents first.
            (Key::StopDaemon, Ok(())) => drop(self.busy.insert(Key::StopDaemon)),
            (Key::New(_), Err(why)) => {
                if let Some(form) = &self.form {
                    form.update(cx, |form, cx| form.failed(plain(&why), cx));
                }
            }
            (key, Err(why)) => {
                self.problems.insert(key, plain(&why));
            }
            (Key::New(id), Ok(())) => {
                if self.created(id, window, cx) {
                    self.send(true, window, cx);
                }
            }
            (Key::Send(thread), Ok(())) => {
                self.sent(&thread, window, cx);
                self.introduce_notices(cx);
            }
            (Key::Fork(thread), Ok(())) => self.forked(&thread, window, cx),
            // The change itself comes with the news.
            (Key::Again(_) | Key::Model(_) | Key::Stop(_) | Key::Answer(_), Ok(())) => {}
        }
    }

    pub fn input(&self) -> &Entity<TextareaState> {
        &self.input
    }

    pub fn form(&self) -> Option<&Entity<Form>> {
        self.form.as_ref()
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    pub fn scroller(&self) -> &Entity<MessageScrollerState> {
        &self.scroller
    }

    fn select(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.inbox = false;
        self.settle(cx);
        cx.notify();
        if self.selected.as_ref() == Some(&id) {
            return;
        }
        self.map = None;
        let draft = self.drafts.remove(&id).unwrap_or_default();
        let old = self.input.read(cx).value().to_string();
        if let Some(before) = self.selected.take()
            && !old.is_empty()
        {
            self.drafts.insert(before, old);
        }
        self.input.update(cx, |input, cx| input.set_value(draft, window, cx));
        self.state.open = None;
        self.texts.clear();
        self.paint.clear();
        self.unfolded.clear();
        self.loading_older = false;
        self.rows.clear();
        self.scroller.update(cx, |s, cx| s.reset(0, cx));
        let _ = self.asks.send(Ask::Open(id.clone()));
        self.selected = Some(id);
        self.focus_input = true;
        if window.is_window_active() {
            self.seen(cx);
        }
    }

    /// Brings the rows and texts in line with the state.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.notice_what_arrived(window, cx);
        self.settle(cx);
        // A new thread opens with its task, once the daemon has made it.
        if self.selected.is_none() && !self.busy.iter().any(|k| matches!(k, Key::New(_))) {
            let first =
                self.state.groups().iter().flat_map(|(_, f)| f).next().map(|f| f.parent.thread.id.clone());
            if let Some(id) = first {
                self.select(id, window, cx);
            }
        }
        if self.focus_input && self.state.open.is_some() {
            self.focus_input = false;
            self.focus_prompt(window, cx);
        }
        let new = self.state.rows();
        let changed = self.state.open.as_mut().map(|c| c.take_changed()).unwrap_or_default();
        if let Some(open) = &self.state.open {
            for id in &changed {
                if let (Some(view), Some(item)) = (self.texts.get(id), open.items.get(id)) {
                    view.update(cx, |view, cx| view.set_text(&item.text, cx));
                }
                // After a lost connection, and for output that began after the row was opened.
                let command = open.items.get(id).is_some_and(|i| i.kind == ItemKind::Command);
                if command && self.unfolded.contains(id) && !open.outputs.contains_key(id) {
                    let _ = self.asks.send(Ask::Output { item_id: id.clone() });
                }
            }
        }
        let same_start = self.rows.iter().zip(&new).take_while(|(a, b)| a == b).count();
        let left = self.rows.len().min(new.len()) - same_start;
        let same_end =
            self.rows.iter().rev().zip(new.iter().rev()).take(left).take_while(|(a, b)| a == b).count();
        if new.first() != self.rows.first() || new.len() != self.rows.len() {
            self.loading_older = false;
        }
        self.scroller.update(cx, |s, cx| {
            if self.rows.is_empty() {
                s.reset(new.len(), cx);
            } else if same_start < self.rows.len() || same_start < new.len() {
                s.splice(same_start..self.rows.len() - same_end, new.len() - same_end - same_start, cx);
            }
            for (ix, row) in new.iter().enumerate() {
                if let Row::Item(id) | Row::Prompt(id) | Row::End(id) = row
                    && changed.contains(id)
                {
                    s.remeasure_items(ix..ix + 1, cx);
                }
            }
        });
        self.rows = new;
        cx.notify();
    }

    fn unfold(&mut self, id: &str, row: usize, cx: &mut Context<Self>) {
        if !self.unfolded.remove(id) {
            self.unfolded.insert(id.to_owned());
            if let Some(open) = &self.state.open
                && !open.outputs.contains_key(id)
                && open.items.get(id).is_some_and(|i| i.kind == ItemKind::Command)
            {
                let _ = self.asks.send(Ask::Output { item_id: id.to_owned() });
            }
        }
        self.scroller.update(cx, |s, cx| s.remeasure_items(row..row + 1, cx));
        cx.notify();
    }

    fn older(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = &self.state.open
            && let Some(first) = open.turns.first()
        {
            self.loading_older = true;
            let (thread_id, before) = (open.thread.id.clone(), first.id.clone());
            let _ = self.asks.send(Ask::Older { thread_id, before });
            cx.notify();
        }
    }

    fn thread_row(&self, t: &ThreadSummary, child: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let c = colors(cx);
        let on = !self.inbox && self.selected.as_ref() == Some(&t.thread.id);
        let color = match group(t) {
            Group::NeedsYou => c.ask,
            Group::Working => c.work,
            Group::Finished => cx.theme().muted_foreground,
        };
        let id = t.thread.id.clone();
        let title = if t.title.is_empty() { "New thread".into() } else { t.title.clone() };
        let about = format!("{}, {}, {}", agent(t.thread.provider), folder(&t.thread.cwd), standing(t));
        h_flex()
            .id(SharedString::from(format!("thread-{id}")))
            .test_support()
            .items_start()
            .gap(px(10.))
            .px(px(10.))
            .when(child, |d| d.pl(px(28.)))
            .py(px(7.))
            .rounded(px(8.))
            .cursor_pointer()
            .map(|d| if on { d.bg(cx.theme().accent) } else { d.hover(|s| s.bg(cx.theme().muted)) })
            .child(
                div()
                    .flex_none()
                    .mt(px(6.))
                    .size(px(8.))
                    .rounded_full()
                    .border_1()
                    .border_color(color)
                    .when(group(t) != Group::Finished, |d| d.bg(color)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().font_medium().child(title))
                    .child(quiet(about, cx).text_size(px(12.)).truncate())
                    .children(agents(self.state.agents(&t.thread.id)).map(|n| {
                        let id = SharedString::from(format!("agents-{}", t.thread.id));
                        div().id(id).test_support().child(quiet(n, cx).text_size(px(12.)))
                    })),
            )
            .on_click(cx.listener(move |this, _, window, cx| this.select(id.clone(), window, cx)))
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list =
            v_flex().id("threads").test_support().flex_1().min_h_0().overflow_y_scroll().px(px(10.)).pb_3();
        let groups = self.state.groups();
        let empty = groups.iter().all(|(_, families)| families.is_empty());
        for (kind, families) in groups {
            if families.is_empty() {
                continue;
            }
            let name = match kind {
                Group::NeedsYou => "Needs you",
                Group::Working => "Working",
                Group::Finished => "Finished",
            };
            list = list.child(quiet(name, cx).text_size(px(12.)).font_semibold().px_2().pt(px(14.)).pb_1());
            let limit = if kind == Group::Finished { self.finished_shown } else { usize::MAX };
            let hidden = families.len().saturating_sub(limit);
            for Family { parent, children } in families.into_iter().take(limit) {
                list = list.child(self.thread_row(parent, false, cx));
                for child in children {
                    list = list.child(self.thread_row(child, true, cx));
                }
            }
            if hidden > 0 {
                let more =
                    Button::new("more-finished").ghost().small().label(format!("Show more ({hidden})"));
                list = list.child(more.on_click(cx.listener(|this, _, _, cx| {
                    this.finished_shown += 200;
                    cx.notify();
                })));
            }
        }
        if empty && self.state.loaded {
            list = list.child(quiet("No threads yet", cx).px_2().pt_4());
        }
        let status = self.daemon_status();
        v_flex()
            .w(px(292.))
            .flex_none()
            .h_full()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().border)
            .child(self.sidebar_top(cx))
            .child(list)
            .children(self.plans(cx))
            .child(
                quiet(status, cx)
                    .text_size(px(12.))
                    .px(px(18.))
                    .py(px(10.))
                    .border_t_1()
                    .border_color(cx.theme().border),
            )
    }

    fn header(&self, t: &Thread, cx: &mut Context<Self>) -> impl IntoElement {
        let title = match self.state.threads.get(&t.id) {
            Some(s) if !s.title.is_empty() => s.title.clone(),
            _ => "New thread".into(),
        };
        let access = match t.access {
            Access::ReadOnly => "Read only",
            Access::Workspace => "Workspace",
            Access::Full => "Full access",
        };
        let place = t.worktree.as_ref().map(|w| w.branch.clone());
        let team = t.parent_turn.is_some() || self.state.agents(&t.id).total > 0;
        let about = [
            Some(agent(t.provider).to_owned()),
            agents(self.state.agents(&t.id)),
            self.models.read(cx).name(t.provider, &Choice::of(t)),
            Some(access.into()),
            Some(t.cwd.clone()),
            place,
            Some(t.id[..8.min(t.id.len())].to_owned()),
        ];
        v_flex()
            .px(px(28.))
            .py(px(12.))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .justify_between()
                    .gap_3()
                    .child(div().min_w_0().text_size(px(17.)).font_semibold().truncate().child(title))
                    .when(self.map.is_some() || team, |d| {
                        d.child(
                            second("map-button", cx)
                                .small()
                                .label(if self.map.is_some() { "Conversation" } else { "Map" })
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_map(cx))),
                        )
                    }),
            )
            .child(quiet(about.into_iter().flatten().collect::<Vec<_>>().join("  ·  "), cx).truncate())
    }

    fn row(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let row = self.rows.get(ix).cloned();
        let content = match row {
            Some(Row::Older) => h_flex()
                .justify_center()
                .child(
                    Button::new("older")
                        .ghost()
                        .small()
                        .label(if self.loading_older { "Loading" } else { "Show earlier turns" })
                        .on_click(cx.listener(|this, _, _, cx| this.older(cx))),
                )
                .into_any_element(),
            Some(Row::Origin(id)) => {
                let title = self.state.threads.get(&id).map(|t| t.title.clone()).filter(|t| !t.is_empty());
                let title = title.unwrap_or_else(|| "another thread".into());
                h_flex()
                    .justify_center()
                    .child(
                        Button::new("origin")
                            .ghost()
                            .small()
                            .label(format!("Continues from a copy of “{}”", plain(&title)))
                            .on_click(
                                cx.listener(move |this, _, window, cx| this.select(id.clone(), window, cx)),
                            ),
                    )
                    .into_any_element()
            }
            Some(Row::Prompt(id)) => self.prompt(&id, ix, cx),
            Some(Row::Item(id)) => self.item(&id, ix, cx),
            Some(Row::Child(id)) => self.child(&id, cx),
            Some(Row::End(id)) => self.end(&id, cx),
            None => div().into_any_element(),
        };
        div()
            .w_full()
            .px(px(28.))
            .child(div().w_full().max_w(px(800.)).mx_auto().child(content))
            .into_any_element()
    }

    fn prompt(&self, id: &str, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(turn) = self.state.open.as_ref().and_then(|c| c.turn(id)) else {
            return div().into_any_element();
        };
        let (prompt, faded) = (turn.prompt.clone(), turn.status == TurnStatus::Queued);
        self.bubble(id, &prompt, faded, ix, cx).into_any_element()
    }

    /// What the user added while the agent worked.
    fn added(&self, item: &Item, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let note = match item.status {
            ItemStatus::InProgress => Some("The agent gets this at its next step"),
            ItemStatus::Completed => None,
            _ => Some("The agent may not have seen this"),
        };
        v_flex()
            .gap_1()
            .child(self.bubble(&item.id, &item.text, note.is_some(), ix, cx))
            .children(note.map(|n| h_flex().justify_end().child(quiet(n, cx).text_size(px(12.)))))
            .into_any_element()
    }

    /// The user's words, on the right.
    fn bubble(&self, id: &str, prompt: &str, faded: bool, ix: usize, cx: &mut Context<Self>) -> Div {
        let long = prompt.len() > MAX_PROMPT;
        let whole = !long || self.unfolded.contains(id);
        let text = if whole {
            prompt.trim().to_owned()
        } else {
            prompt[..prompt.floor_char_boundary(MAX_PROMPT)].to_owned() + "…"
        };
        let key = id.to_owned();
        let toggle = Button::new(SharedString::from(format!("prompt-{id}")))
            .ghost()
            .xsmall()
            .label(if whole { "Show less" } else { "Show all" })
            .on_click(cx.listener(move |this, _, _, cx| this.unfold(&key, ix, cx)));
        h_flex().justify_end().child(
            v_flex()
                .max_w(px(680.))
                .min_w_0()
                .px(px(14.))
                .py(px(10.))
                .rounded(px(12.))
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().muted)
                .when(faded, |d| d.opacity(0.7))
                .child(text)
                .when(long, |d| d.child(h_flex().child(toggle))),
        )
    }

    fn item(&mut self, id: &str, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(open) = &self.state.open else { return div().into_any_element() };
        let Some(item) = open.items.get(id) else { return div().into_any_element() };
        if item.kind == ItemKind::Prompt {
            return self.added(&item.clone(), ix, cx);
        }
        if item.kind == ItemKind::Message {
            let view = self.texts.entry(id.to_owned()).or_insert_with(|| {
                let text = item.text.clone();
                cx.new(|cx| TextViewState::markdown(&text, cx))
            });
            let text = TextView::new(view)
                .selectable(true)
                // Text from an agent must not make this Mac ask other computers for pictures.
                .image_source(|_| ImageSource::Custom(std::sync::Arc::new(|_, _| None)))
                .on_link_click(|url, _, _, cx| {
                    if url.starts_with("https://") || url.starts_with("http://") {
                        cx.open_url(url);
                    }
                });
            return div().text_size(px(14.5)).line_height(px(23.)).child(text).into_any_element();
        }
        let c = colors(cx);
        let running = item.status == ItemStatus::InProgress;
        let first = |text: &str| plain(text).lines().next().unwrap_or_default().to_owned();
        let (mut name, title) = match item.kind {
            ItemKind::Command => (if running { "Runs" } else { "Ran" }, first(&item.title)),
            ItemKind::FileChange => ("Edited", short_path(&item.title, &open.thread.cwd)),
            ItemKind::Agent => ("Agent", first(&item.title)),
            ItemKind::Reasoning => ("Thought", first(&item.text)),
            _ => ("Used", first(&item.title)),
        };
        let mut bad = false;
        let result = match (item.status, item.exit_code) {
            (ItemStatus::InProgress, _) => "working".into(),
            (ItemStatus::Declined, _) => {
                name = "Asked";
                "denied".into()
            }
            (ItemStatus::Interrupted, _) => "stopped".into(),
            (_, Some(code)) if code != 0 => {
                bad = true;
                format!("failed ({code})")
            }
            (ItemStatus::Failed, _) => {
                bad = true;
                "failed".into()
            }
            _ if item.kind == ItemKind::FileChange => match changes(&item.text) {
                (0, 0) => "done".into(),
                (added, removed) => format!("+{added} −{removed}"),
            },
            _ if item.kind == ItemKind::Reasoning => String::new(),
            // The others do not tell when it ends.
            _ if item.kind == ItemKind::Agent && open.thread.provider != Provider::Claude => "started".into(),
            _ => "done".into(),
        };
        let styles = match item.kind {
            ItemKind::Command => {
                self.paint.code(format!("{id}/first"), "bash", &title, &cx.theme().highlight_theme)
            }
            _ => Styles::new(),
        };
        let title = painted(title, styles);
        let shown = self.unfolded.contains(id);
        let key = id.to_owned();
        let line = cx.theme().border;
        div()
            .rounded(px(9.))
            .border_1()
            .border_color(line)
            .overflow_hidden()
            .child(
                h_flex()
                    .id(SharedString::from(format!("item-{id}")))
                    .test_support()
                    .h(px(38.))
                    .gap_3()
                    .px_3()
                    .bg(cx.theme().muted)
                    .cursor_pointer()
                    .hover(|s| s.bg(line))
                    .child(quiet(name, cx).flex_none().w(px(52.)).text_size(px(12.)))
                    .child(mono(cx).flex_1().min_w_0().truncate().child(title))
                    .child(
                        quiet(result, cx).flex_none().text_size(px(12.)).when(bad, |d| d.text_color(c.bad)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.unfold(&key, ix, cx))),
            )
            .when(shown, |d| d.child(self.details(id, cx).border_t_1().border_color(line)))
            .into_any_element()
    }

    /// What an open row shows: a command's output, or the changed lines.
    fn details(&self, id: &str, cx: &mut Context<Self>) -> Div {
        let block = mono(cx).py(px(10.)).px(px(14.)).text_color(cx.theme().muted_foreground);
        let Some((open, item)) = self.state.open.as_ref().and_then(|c| Some((c, c.items.get(id)?))) else {
            return block;
        };
        let c = colors(cx);
        let mut parts = Vec::new();
        if item.kind != ItemKind::Reasoning && item.title.trim().contains('\n') {
            let title = plain(&item.title);
            let styles = match item.kind {
                ItemKind::Command => {
                    self.paint.code(format!("{id}/all"), "bash", &title, &cx.theme().highlight_theme)
                }
                _ => Styles::new(),
            };
            parts.push(div().text_color(cx.theme().foreground).pb_2().child(painted(title, styles)));
        }
        let mut whole = true;
        let text = match (item.kind, open.outputs.get(id)) {
            (ItemKind::Command, Some(output)) => {
                whole = output.whole;
                plain(&output.text)
            }
            (ItemKind::Command, None) => "Loading".into(),
            _ => plain(&item.text),
        };
        let copy = text.clone();
        let (text, before) = last_lines(&text, MAX_LINES);
        if text.is_empty() {
            parts.push(div().child(if item.status == ItemStatus::InProgress {
                "Nothing yet"
            } else {
                "Nothing to show"
            }));
        } else if before > 0 || !whole {
            parts.push(div().pb_1().child("Only the end is shown."));
        }
        if item.kind == ItemKind::FileChange {
            let lines = self.paint.diff(id, &item.title, text, &cx.theme().highlight_theme);
            parts.extend(lines.into_iter().map(|l| {
                let (sign, ink, back) = match l.side {
                    Side::Added => ("+", c.added, Some(c.added_background)),
                    Side::Removed => ("-", c.removed, Some(c.removed_background)),
                    _ => ("", c.added, None),
                };
                // The tint reaches the edges of the block.
                h_flex()
                    .items_start()
                    .min_h(px(20.))
                    .mx(px(-14.))
                    .px(px(14.))
                    .when_some(back, |d, back| d.bg(back))
                    .when(l.side != Side::Place, |d| {
                        d.text_color(cx.theme().foreground)
                            .child(div().flex_none().w(px(18.)).text_color(ink).child(sign))
                    })
                    .child(div().flex_1().min_w_0().child(painted(l.text, l.styles)))
            }));
        } else if !text.is_empty() {
            parts.push(div().child(text.to_owned()));
        }
        let button = Button::new(SharedString::from(format!("copy-{id}"))).ghost().xsmall().label("Copy");
        let button =
            button.on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone())));
        block.relative().children(parts).child(div().absolute().top_1().right_1().child(button))
    }

    fn child(&self, id: &str, cx: &mut Context<Self>) -> AnyElement {
        let Some(t) = self.state.threads.get(id) else { return div().into_any_element() };
        let key = id.to_owned();
        h_flex()
            .id(SharedString::from(format!("child-{id}")))
            .test_support()
            .gap_3()
            .px(px(14.))
            .py(px(10.))
            .rounded(px(9.))
            .border_1()
            .border_color(cx.theme().border)
            .cursor_pointer()
            .hover(|s| s.bg(cx.theme().muted))
            .child(div().flex_1().min_w_0().truncate().child(format!(
                "Gave work to {}: {}",
                agent(t.thread.provider),
                t.title
            )))
            .child(quiet(standing(t), cx).flex_none())
            .on_click(cx.listener(move |this, _, window, cx| this.select(key.clone(), window, cx)))
            .into_any_element()
    }

    fn end(&self, id: &str, cx: &mut Context<Self>) -> AnyElement {
        let Some((open, turn)) = self.state.open.as_ref().and_then(|c| Some((c, c.turn(id)?))) else {
            return div().into_any_element();
        };
        let c = colors(cx);
        let (title, color) = match turn.status {
            TurnStatus::Queued => {
                return h_flex().justify_end().child(quiet("Waits for its turn", cx)).into_any_element();
            }
            TurnStatus::Starting | TurnStatus::Running if !open.approvals.is_empty() => {
                ("Waits for you", c.ask)
            }
            TurnStatus::Starting | TurnStatus::Running => ("Working", c.work),
            TurnStatus::Interrupted => ("Stopped", cx.theme().muted_foreground),
            TurnStatus::Failed => ("Failed", c.bad),
            TurnStatus::NeedsReview => ("Not sure how this ended", c.ask),
            TurnStatus::Completed => return div().into_any_element(),
        };
        let title = div().text_color(color).child(title);
        if !turn.status.is_over() {
            return title.into_any_element();
        }
        let last = open.turns.last().is_some_and(|t| t.id == turn.id);
        if turn.error.is_none() && turn.status == TurnStatus::Interrupted {
            return title.when(last, |d| d.child(self.again_button(turn, cx))).into_any_element();
        }
        v_flex()
            .gap_1()
            .px_4()
            .py_3()
            .rounded(px(10.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted)
            .child(title.font_semibold())
            .children(turn.error.as_ref().map(|e| quiet(plain(e), cx)))
            .when(turn.status == TurnStatus::NeedsReview, |d| d.child(quiet("Look at the folder first.", cx)))
            .when(last, |d| d.child(self.again_button(turn, cx)))
            .into_any_element()
    }
}

impl Render for Desk {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut main = v_flex().flex_1().min_w_0().h_full();
        main = main.children(self.daemon_banner(cx));
        if self.inbox {
            main = main.child(self.inbox(cx));
        } else if let Some(open) = &self.state.open {
            main = main.child(self.header(&open.thread, cx));
            let content = if let Some(map) = &self.map {
                self.draw_map(map, cx)
            } else {
                let desk = cx.entity().downgrade();
                let rows = MessageScroller::new("conversation", self.scroller.clone(), move |ix, _, cx| {
                    desk.update(cx, |desk, cx| desk.row(ix, cx)).unwrap_or_else(|_| div().into_any_element())
                });
                let rows = rows.with_row_style(StyleRefinement::default().py(px(6.)));
                div().flex_1().min_h_0().child(rows).into_any_element()
            };
            let below = v_flex().w_full().max_w(px(800.)).mx_auto().gap(px(10.));
            main = main.child(content).child(
                div()
                    .px(px(28.))
                    .pt_2()
                    .pb_4()
                    .child(below.children(self.approvals(cx)).child(self.prompt_box(cx))),
            );
        }
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &NewThread, window, cx| this.open_form(window, cx)))
            .on_action(cx.listener(|this, _: &ImportSession, window, cx| this.open_importer(window, cx)))
            .on_action(cx.listener(|this, _: &StopDaemon, window, cx| this.ask_to_stop(window, cx)))
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .text_size(px(14.))
            .child(TitleBar::new().bg(cx.theme().sidebar).border_color(cx.theme().border))
            .child(h_flex().flex_1().min_h_0().items_start().child(self.sidebar(cx)).child(main))
    }
}
