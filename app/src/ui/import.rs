//! The window for making threads of sessions that were started elsewhere.

use super::new_thread::{access_note, choice, field, full};
use super::*;
use crate::state::origin;
use crate::text::ago;
use gpui_kit::EventEmitter;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Disableable as _, WindowExt as _};
use std::time::Duration;

/// Used this lately, it may still be open elsewhere.
const RECENT: i64 = 15 * 60;
const TYPING: Duration = Duration::from_millis(400);

pub struct Importer {
    provider: Provider,
    text: Entity<InputState>,
    folder: Entity<InputState>,
    models: Entity<Models>,
    choice: Choice,
    folders: Vec<String>,
    /// Filled in for Antigravity, which needs one. It goes again with the choice of another agent.
    filled_in: Option<String>,
    scripted: bool,
    access: Access,
    /// The number of the latest search. Answers to those before it no longer matter.
    search: u64,
    found: Option<Result<Sessions, String>>,
    chosen: Vec<Session>,
    /// Those that are still to come.
    waiting: Vec<String>,
    problems: HashMap<String, String>,
    first: Option<String>,
    _typing: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

pub enum ImporterEvent {
    Search(u64, SessionQuery),
    Import(Vec<Import>),
    Cancel,
}

impl EventEmitter<ImporterEvent> for Importer {}

impl Importer {
    fn new(
        folders: Vec<String>,
        models: Entity<Models>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = |hint: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(hint))
        };
        let text = input("Words from the title or folder", window, cx);
        let folder = input("Any folder", window, cx);
        models.update(cx, |m, _| m.look(Provider::Claude));
        let typed = |this: &mut Self, _: Entity<InputState>, event: &InputEvent, cx: &mut Context<Self>| {
            if matches!(event, InputEvent::Change) {
                this.search_soon(cx);
            }
        };
        let subscriptions = vec![
            cx.observe(&models, |_, _, cx| cx.notify()),
            cx.subscribe(&text, typed),
            cx.subscribe(&folder, typed),
        ];
        Self {
            provider: Provider::Claude,
            text,
            folder,
            models,
            choice: Choice::default(),
            folders,
            filled_in: None,
            scripted: false,
            access: Access::Workspace,
            search: 0,
            found: None,
            chosen: Vec::new(),
            waiting: Vec::new(),
            problems: HashMap::new(),
            first: None,
            _typing: None,
            _subscriptions: subscriptions,
        }
    }

    fn fill_in_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = self.folder.read(cx).value().to_string();
        let new = if self.provider == Provider::Antigravity {
            if !now.trim().is_empty() {
                return;
            }
            self.filled_in = self.folders.first().cloned();
            self.filled_in.clone()
        } else {
            // What the user wrote stays.
            self.filled_in.take().filter(|f| *f == now).map(|_| String::new())
        };
        if let Some(new) = new {
            self.folder.update(cx, |input, cx| input.set_value(new, window, cx));
        }
    }

    fn search_soon(&mut self, cx: &mut Context<Self>) {
        self._typing = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TYPING).await;
            let _ = this.update(cx, |this, cx| this.search(cx));
        }));
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        self._typing = None;
        self.search += 1;
        self.found = None;
        let value = |input: &Entity<InputState>| {
            Some(input.read(cx).value().trim().to_owned()).filter(|v| !v.is_empty())
        };
        let folder = value(&self.folder).map(|f| {
            let folder = full(&f);
            // The agents name folders by their real paths.
            folder.canonicalize().unwrap_or(folder).to_string_lossy().into_owned()
        });
        if self.provider == Provider::Antigravity && folder.is_none() {
            self.found = Some(Err("Choose a folder. Antigravity is too slow to list everything.".into()));
        } else {
            let (provider, text, scripted) = (self.provider, value(&self.text), self.scripted);
            cx.emit(ImporterEvent::Search(self.search, SessionQuery { provider, folder, text, scripted }));
        }
        cx.notify();
    }

    fn import(&mut self, cx: &mut Context<Self>) {
        if self.chosen.is_empty() || !self.waiting.is_empty() {
            return;
        }
        let import = |s: &Session| Import {
            provider: self.provider,
            session: s.id.clone(),
            cwd: s.cwd.clone(),
            access: self.access,
            model: self.choice.model.clone(),
        };
        let all: Vec<_> = self.chosen.iter().map(import).collect();
        self.waiting = all.iter().map(|i| i.session.clone()).collect();
        self.problems.clear();
        cx.emit(ImporterEvent::Import(all));
        cx.notify();
    }

    fn toggle(&mut self, session: &Session, cx: &mut Context<Self>) {
        let before = self.chosen.len();
        self.chosen.retain(|s| s.id != session.id);
        if self.chosen.len() == before {
            self.chosen.push(session.clone());
        }
        cx.notify();
    }

    fn row(&self, s: &Session, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let c = colors(cx);
        let chosen = self.chosen.iter().any(|x| x.id == s.id);
        // Antigravity cannot tell which turns are new.
        let done = s.thread.is_some() && self.provider == Provider::Antigravity;
        let busy = !self.waiting.is_empty();
        let mut about = format!("{}, {}", folder(&s.cwd), ago(now(), s.updated_at));
        if s.thread.is_some() {
            about += if done { ". Already here" } else { ". Already here: adds what is new" };
        }
        let recent = s.updated_at > 0 && now() - s.updated_at < RECENT && s.thread.is_none();
        let session = s.clone();
        h_flex()
            .id(SharedString::from(format!("session-{}", s.id)))
            .test_support()
            .items_start()
            .gap_3()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .when(chosen, |d| d.bg(cx.theme().accent))
            .when(!done && !busy, |d| {
                d.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| this.toggle(&session, cx)))
            })
            .when(done, |d| d.opacity(0.6))
            .child(
                div()
                    .flex_none()
                    .mt(px(3.))
                    .size(px(14.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(if chosen { cx.theme().primary } else { cx.theme().muted_foreground })
                    .when(chosen, |d| d.bg(cx.theme().primary)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().child(if s.title.is_empty() {
                        "No title".into()
                    } else {
                        plain(&s.title)
                    }))
                    .child(quiet(about, cx).text_size(px(12.)).truncate())
                    .when(recent, |d| {
                        let note =
                            "Used a moment ago. Do not continue it here and elsewhere at the same time.";
                        d.child(div().text_size(px(12.)).text_color(c.ask).child(note))
                    })
                    .children(self.problems.get(&s.id).map(|p| div().text_color(c.bad).child(p.clone()))),
            )
    }

    pub fn search_box(&self) -> &Entity<InputState> {
        &self.text
    }

    pub fn found(&self) -> Option<&Result<Sessions, String>> {
        self.found.as_ref()
    }
}

impl Render for Importer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let busy = !self.waiting.is_empty();
        let mut agents = h_flex().gap_2();
        for p in [Provider::Codex, Provider::Claude, Provider::Antigravity] {
            let button = choice(agent(p), self.provider == p, cx).disabled(busy);
            agents = agents.child(button.on_click(cx.listener(move |this, _, window, cx| {
                if this.provider != p {
                    this.provider = p;
                    this.choice = Choice::default();
                    this.models.update(cx, |m, _| m.look(p));
                }
                this.chosen.clear();
                this.fill_in_folder(window, cx);
                if p == Provider::Antigravity && this.access == Access::ReadOnly {
                    this.access = Access::Workspace;
                }
                this.search(cx);
            })));
        }
        let mut recent = h_flex().gap_1().flex_wrap();
        for (n, path) in self.folders.iter().enumerate() {
            let button = Button::new(("in", n)).ghost().xsmall().label(folder(path).to_owned());
            let path = path.clone();
            recent = recent.child(button.on_click(cx.listener(move |this, _, window, cx| {
                this.folder.update(cx, |input, cx| input.set_value(path.clone(), window, cx));
                this.search(cx);
            })));
        }
        let mut list = v_flex()
            .id("sessions")
            .test_support()
            .h(px(270.))
            .overflow_y_scroll()
            .rounded(px(8.))
            .border_1()
            .border_color(cx.theme().border);
        match &self.found {
            None => list = list.child(quiet("Looking", cx).p_3()),
            Some(Err(why)) => list = list.child(div().p_3().child(why.clone())),
            Some(Ok(found)) => {
                if found.sessions.is_empty() {
                    list = list.child(quiet("None found", cx).p_3());
                }
                for s in &found.sessions {
                    list = list.child(self.row(s, cx));
                }
                if found.more > 0 {
                    let more = format!("{} more. Search to find them.", found.more);
                    list = list.child(quiet(more, cx).p_3());
                }
            }
        }
        let mut accesses = h_flex().gap_2();
        for (a, name) in
            [(Access::ReadOnly, "Read only"), (Access::Workspace, "Workspace"), (Access::Full, "Full access")]
        {
            // Its read-only threads have a history of their own, without this session.
            let off = busy || (a == Access::ReadOnly && self.provider == Provider::Antigravity);
            let button = choice(name, self.access == a, cx).disabled(off);
            accesses = accesses.child(button.on_click(cx.listener(move |this, _, _, cx| {
                this.access = a;
                cx.notify();
            })));
        }
        let note = quiet(access_note(self.access, self.provider), cx)
            .when(self.access == Access::Full, |d| d.text_color(c.ask));
        let this = cx.entity().downgrade();
        let place = models::Place {
            anchor: gpui_kit::Anchor::BottomLeft,
            own: Some("As the agent decides"),
            note: None,
            effort: false,
            off: busy,
        };
        let model_menu = models::menus(
            &self.models,
            self.provider,
            &self.choice,
            place,
            move |choice, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.choice = choice;
                    cx.notify();
                });
            },
            cx,
        );
        let label = match (busy, self.chosen.len()) {
            (true, _) => "Importing".to_owned(),
            (_, 0) => "Import".into(),
            (_, n) => format!("Import {n}"),
        };
        v_flex()
            .gap_3()
            .text_size(px(14.))
            .child(agents)
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(Input::new(&self.text)))
                    .child(div().flex_1().min_w_0().child(Input::new(&self.folder))),
            )
            .child(recent)
            .child(list)
            .when(self.provider == Provider::Claude, |d| {
                d.child(
                    Checkbox::new("scripted")
                        .label("Also those that a program started")
                        .checked(self.scripted)
                        .on_click(cx.listener(|this, on: &bool, _, cx| {
                            this.scripted = *on;
                            this.search(cx);
                        })),
                )
            })
            .child(field("Access, if you continue it", accesses.into_any_element()).child(note))
            .child(field("Model, if you continue it", model_menu))
            .child(
                h_flex()
                    .justify_between()
                    .gap_3()
                    .child(quiet("The agent's own copy does not change.", cx))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                second("cancel-import", cx)
                                    .label("Cancel")
                                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ImporterEvent::Cancel))),
                            )
                            .child(
                                Button::new("start-import")
                                    .primary()
                                    .label(label)
                                    .disabled(busy || self.chosen.is_empty())
                                    .on_click(cx.listener(|this, _, _, cx| this.import(cx))),
                            ),
                    ),
            )
    }
}

impl Desk {
    pub fn importer(&self) -> Option<&Entity<Importer>> {
        self.importer.as_ref()
    }

    pub(super) fn open_importer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.offline.is_some() || !self.state.loaded || window.has_active_dialog(cx) {
            return;
        }
        let mut folders = self.state.folders(4);
        if let Some(current) = self.state.open.as_ref().map(|o| origin(&o.thread)) {
            folders.retain(|f| *f != current);
            folders.insert(0, current);
            folders.truncate(4);
        }
        let this_models = self.models.clone();
        let importer = cx.new(|cx| Importer::new(folders, this_models, window, cx));
        let events = cx.subscribe_in(&importer, window, |this, _, event, window, cx| match event {
            ImporterEvent::Search(n, query) => {
                let _ = this.asks.send(Ask::Sessions { n: *n, query: query.clone() });
            }
            ImporterEvent::Import(all) => {
                let _ = this.asks.send(Ask::Import(all.clone()));
            }
            ImporterEvent::Cancel => this.close_importer(window, cx),
        });
        importer.update(cx, |importer, cx| {
            importer._subscriptions.push(events);
            importer.search(cx);
        });
        self.importer = Some(importer.clone());
        let id = window.open_dialog(cx, move |dialog, _, _| {
            dialog.title("Import sessions").w(px(660.)).overlay_closable(false).child(importer.clone())
        });
        self.dialog = Some(id);
        // Only now, or the dialog moves the focus a moment later, away from what the user has clicked.
        if let Some(importer) = &self.importer {
            let text = importer.read(cx).text.clone();
            text.update(cx, |text, cx| text.focus(window, cx));
        }
    }

    fn close_importer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.importer = None;
        if let Some(dialog) = self.dialog.take() {
            window.close_dialog_by_id(dialog, cx);
        }
    }

    pub(super) fn found(&mut self, n: u64, result: Result<Sessions, String>, cx: &mut Context<Self>) {
        if let Some(importer) = &self.importer {
            importer.update(cx, |importer, cx| {
                if importer.search == n {
                    importer.found = Some(result.map_err(|why| plain(&why)));
                    cx.notify();
                }
            });
        }
    }

    pub(super) fn imported(
        &mut self,
        session: &str,
        result: Result<Imported, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // It was open before, and its new turns came quietly.
        if let Ok(done) = &result
            && self.selected.as_ref() == Some(&done.thread.id)
        {
            let _ = self.asks.send(Ask::Open(done.thread.id.clone()));
        }
        // Closed meanwhile. The thread is in the list.
        let Some(importer) = self.importer.clone() else { return };
        let open = importer.update(cx, |importer, cx| {
            importer.waiting.retain(|s| s != session);
            match result {
                Ok(done) => {
                    importer.first.get_or_insert(done.thread.id);
                    importer.chosen.retain(|s| s.id != session);
                }
                Err(why) => drop(importer.problems.insert(session.to_owned(), plain(&why))),
            }
            cx.notify();
            if importer.waiting.is_empty() && importer.problems.is_empty() {
                importer.first.clone()
            } else {
                None
            }
        });
        if let Some(thread) = open {
            self.close_importer(window, cx);
            self.select(thread, window, cx);
        }
    }
}
