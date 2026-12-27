//! The window: the list of threads on the left, and one conversation.

use crate::link::{Ask, Link, News};
use crate::state::{Family, Group, Row, State, group};
use crate::text::{changes, last_lines, plain, short_path};
use agent_hub::model::*;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_kit::component::text::{TextView, TextViewState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, StyledExt as _, Theme, TitleBar, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Div, Entity, Hsla, ImageSource,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, StyleRefinement, Styled as _, Subscription, Task, TestSupportExt as _,
    Window, div, px, rgb,
};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use tokio::sync::mpsc::UnboundedSender;

/// How many finished threads to list before a button offers more.
const FINISHED: usize = 50;
/// Long text costs time to lay out, and few read all of it.
const MAX_LINES: usize = 300;
const MAX_PROMPT: usize = 3000;

pub struct Desk {
    state: State,
    asks: UnboundedSender<Ask>,
    selected: Option<String>,
    rows: Vec<Row>,
    scroller: Entity<MessageScrollerState>,
    /// The agents' messages, laid out as Markdown once they have been on screen.
    texts: HashMap<String, Entity<TextViewState>>,
    /// Commands, changes and long prompts that show all they have.
    unfolded: HashSet<String>,
    loading_older: bool,
    finished_shown: usize,
    _news: Task<()>,
    _appearance: Subscription,
}

struct Colors {
    ask: Hsla,
    ask_background: Hsla,
    work: Hsla,
    bad: Hsla,
    added: Hsla,
    removed: Hsla,
}

fn colors(cx: &App) -> Colors {
    let [ask, ask_background, work, bad, added, removed] = if cx.theme().is_dark() {
        [0xffab66, 0x3a2a1c, 0x7db0ff, 0xff8f8f, 0x9ccfff, 0xffb58a]
    } else {
        [0xa04a00, 0xfff1e3, 0x1f5fd0, 0xb3261e, 0x1a56b8, 0xa04a00]
    };
    let c = |hex| rgb(hex).into();
    Colors {
        ask: c(ask),
        ask_background: c(ask_background),
        work: c(work),
        bad: c(bad),
        added: c(added),
        removed: c(removed),
    }
}

/// Puts the app's colours into the toolkit's two themes, so that they stay when the system switches
/// between light and dark.
fn set_theme(window: &mut Window, cx: &mut App) {
    Theme::update(cx, |theme| {
        let light = ["#ffffff", "#f1f1f4", "#f7f7f9", "#d9d9e0", "#1a1a1f", "#5f5f6b"];
        let dark = ["#1b1b1e", "#242428", "#2c2c32", "#3a3a42", "#efeff2", "#a9a9b4"];
        for (config, colors) in [(&mut theme.light_theme, light), (&mut theme.dark_theme, dark)] {
            let [background, side, raised, line, ink, quiet] = colors.map(|c| Some(SharedString::from(c)));
            let c = &mut Rc::make_mut(config).colors;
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

fn mono(cx: &App) -> Div {
    div().font_family(cx.theme().mono_font_family.clone()).text_size(px(12.5)).line_height(px(20.))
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
        let listen = cx.spawn(async move |this, cx| {
            while let Some(first) = news.recv().await {
                let done = this.update(cx, |this, cx| {
                    this.apply(first);
                    // All that has come meanwhile makes one new picture.
                    for _ in 0..500 {
                        let Ok(next) = news.try_recv() else { break };
                        this.apply(next);
                    }
                    this.refresh(cx);
                });
                if done.is_err() {
                    return;
                }
            }
        });
        Self {
            state: State::default(),
            asks,
            selected: None,
            rows: Vec::new(),
            scroller: cx.new(|cx| MessageScrollerState::new(0, cx)),
            texts: HashMap::new(),
            unfolded: HashSet::new(),
            loading_older: false,
            finished_shown: FINISHED,
            _news: listen,
            _appearance: appearance,
        }
    }

    fn apply(&mut self, news: News) {
        // An answer about the thread before may still be on its way.
        if let News::Opened(s) = &news
            && self.selected.as_ref() != Some(&s.thread.id)
        {
            return;
        }
        self.state.apply(news);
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

    fn select(&mut self, id: String, cx: &mut Context<Self>) {
        if self.selected.as_ref() == Some(&id) {
            return;
        }
        self.state.open = None;
        self.texts.clear();
        self.unfolded.clear();
        self.loading_older = false;
        self.rows.clear();
        self.scroller.update(cx, |s, cx| s.reset(0, cx));
        let _ = self.asks.send(Ask::Open(id.clone()));
        self.selected = Some(id);
        cx.notify();
    }

    /// Brings the rows and texts in line with the state.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.selected.is_none() {
            let first =
                self.state.groups().iter().flat_map(|(_, f)| f).next().map(|f| f.parent.thread.id.clone());
            if let Some(id) = first {
                self.select(id, cx);
            }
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
        let on = self.selected.as_ref() == Some(&t.thread.id);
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
                    .child(quiet(about, cx).text_size(px(12.)).truncate()),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.select(id.clone(), cx)))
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
            let hint = "No threads yet. Start one in a terminal:";
            list = list
                .child(quiet(hint, cx).px_2().pt_4())
                .child(mono(cx).px_2().child("hub new --cwd <folder>"));
        }
        let status = if self.state.offline.is_some() { "Daemon stopped" } else { "Daemon running" };
        v_flex()
            .w(px(292.))
            .flex_none()
            .h_full()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().border)
            .child(list)
            .child(
                quiet(if self.state.loaded { status } else { "Connecting" }, cx)
                    .text_size(px(12.))
                    .px(px(18.))
                    .py(px(10.))
                    .border_t_1()
                    .border_color(cx.theme().border),
            )
    }

    fn header(&self, t: &Thread, cx: &App) -> impl IntoElement {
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
        let about = [
            Some(agent(t.provider).to_owned()),
            t.model.clone(),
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
            .child(div().text_size(px(17.)).font_semibold().truncate().child(title))
            .child(quiet(about.into_iter().flatten().collect::<Vec<_>>().join("  ·  "), cx).truncate())
    }

    /// What waits for an answer, and how to give it for now.
    fn approvals(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let mut all = v_flex().gap(px(10.));
        for (from, a) in self.state.open_approvals() {
            let what = if a.kind == ItemKind::Command { "Run a command?" } else { "Allow this?" };
            let what = match from {
                Some(t) => format!("{}, working for this thread, asks: {what}", agent(t.thread.provider)),
                None => what.into(),
            };
            let command = format!("hub approve {}", &a.id[..8.min(a.id.len())]);
            let copy = command.clone();
            let detail = plain(&a.detail);
            let (shown, before) = last_lines(&detail, 12);
            all = all.child(
                h_flex()
                    .id(SharedString::from(format!("approval-{}", a.id)))
                    .test_support()
                    .gap_4()
                    .px_4()
                    .py(px(10.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(c.ask)
                    .bg(c.ask_background)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().font_semibold().child(what))
                            .when(before > 0, |d| d.child(quiet(format!("{before} lines before these"), cx)))
                            .child(mono(cx).child(shown.to_owned()))
                            .children(a.reason.clone().map(|r| div().text_size(px(13.)).child(r))),
                    )
                    .child(
                        v_flex()
                            .flex_none()
                            .items_end()
                            .gap_1()
                            .child(quiet("Answer in a terminal", cx))
                            .child(
                                Button::new(SharedString::from(format!("copy-{}", a.id)))
                                    .outline()
                                    .small()
                                    .label(command)
                                    .tooltip("Copy")
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                                    }),
                            ),
                    ),
            );
        }
        all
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
        let long = turn.prompt.len() > MAX_PROMPT;
        let whole = !long || self.unfolded.contains(id);
        let text = if whole {
            turn.prompt.trim().to_owned()
        } else {
            turn.prompt[..turn.prompt.floor_char_boundary(MAX_PROMPT)].to_owned() + "…"
        };
        let key = id.to_owned();
        let toggle = Button::new(SharedString::from(format!("prompt-{id}")))
            .ghost()
            .xsmall()
            .label(if whole { "Show less" } else { "Show all" })
            .on_click(cx.listener(move |this, _, _, cx| this.unfold(&key, ix, cx)));
        h_flex()
            .justify_end()
            .child(
                v_flex()
                    .max_w(px(680.))
                    .min_w_0()
                    .px(px(14.))
                    .py(px(10.))
                    .rounded(px(12.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
                    .when(turn.status == TurnStatus::Queued, |d| d.opacity(0.7))
                    .child(text)
                    .when(long, |d| d.child(h_flex().child(toggle))),
            )
            .into_any_element()
    }

    fn item(&mut self, id: &str, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(open) = &self.state.open else { return div().into_any_element() };
        let Some(item) = open.items.get(id) else { return div().into_any_element() };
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
            _ => "done".into(),
        };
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
            parts.push(div().text_color(cx.theme().foreground).pb_2().child(plain(&item.title)));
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
            parts.extend(text.lines().map(|l| {
                let line = div().min_h(px(20.)).child(l.to_owned());
                match l.as_bytes().first() {
                    Some(b'+') => line.text_color(c.added),
                    Some(b'-') => line.text_color(c.removed),
                    _ => line,
                }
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
            .on_click(cx.listener(move |this, _, _, cx| this.select(key.clone(), cx)))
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
        if !turn.status.is_over() || (turn.error.is_none() && turn.status == TurnStatus::Interrupted) {
            return title.into_any_element();
        }
        let retry =
            format!("To send the prompt again: hub retry {}", &open.thread.id[..8.min(open.thread.id.len())]);
        let last = open.turns.last().is_some_and(|t| t.id == turn.id);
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
            .when(last, |d| d.child(quiet(retry, cx)))
            .into_any_element()
    }
}

impl Render for Desk {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let mut main = v_flex().flex_1().min_w_0().h_full();
        if self.state.offline.is_some() {
            let what = if self.state.loaded {
                "These are the threads as they were. Starting it checks how each turn ended."
            } else {
                "This window connects by itself once it runs."
            };
            main = main.child(
                h_flex()
                    .id("offline")
                    .test_support()
                    .flex_wrap()
                    .gap_2()
                    .px(px(28.))
                    .py(px(10.))
                    .bg(c.ask_background)
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(div().font_semibold().child("The daemon is not running."))
                    .child(what)
                    .child(div().child("Start it in a terminal:"))
                    .child(mono(cx).child("hub daemon")),
            );
        }
        if let Some(open) = &self.state.open {
            main = main.child(self.header(&open.thread, cx));
            let desk = cx.entity().downgrade();
            let rows = MessageScroller::new("conversation", self.scroller.clone(), move |ix, _, cx| {
                desk.update(cx, |desk, cx| desk.row(ix, cx)).unwrap_or_else(|_| div().into_any_element())
            });
            main = main.child(
                div().flex_1().min_h_0().child(rows.with_row_style(StyleRefinement::default().py(px(6.)))),
            );
            if !self.state.open_approvals().is_empty() {
                let asks = div().w_full().max_w(px(800.)).mx_auto().child(self.approvals(cx));
                main = main.child(div().px(px(28.)).py_4().child(asks));
            }
        }
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .text_size(px(14.))
            .child(TitleBar::new().bg(cx.theme().sidebar).border_color(cx.theme().border))
            .child(h_flex().flex_1().min_h_0().items_start().child(self.sidebar(cx)).child(main))
    }
}
