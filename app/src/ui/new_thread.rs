//! The form for a new thread.

use super::*;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState, Textarea};
use gpui_kit::component::{Disableable as _, Selectable as _};
use gpui_kit::{EventEmitter, PathPromptOptions};
use std::path::{Path, PathBuf};

pub struct Form {
    /// Chosen before asking, so that a thread whose answer got lost can be found.
    id: String,
    task: Entity<TextareaState>,
    folder: Entity<InputState>,
    models: Entity<Models>,
    choice: Choice,
    folders: Vec<String>,
    provider: Provider,
    access: Access,
    worktree: bool,
    delegate: bool,
    starting: bool,
    problem: Option<String>,
    pub(super) events: Option<Subscription>,
    _inputs: Vec<Subscription>,
}

pub enum FormEvent {
    /// The daemon's method and its parameters.
    Start(&'static str, Value),
    Cancel,
}

impl EventEmitter<FormEvent> for Form {}

/// The folder as the daemon wants it.
pub(super) fn full(folder: &str) -> PathBuf {
    let folder = folder.trim();
    match (folder.strip_prefix('~'), std::env::var_os("HOME")) {
        (Some(inside), Some(home)) if inside.is_empty() || inside.starts_with('/') => {
            PathBuf::from(home).join(inside.trim_start_matches('/'))
        }
        _ => folder.into(),
    }
}

fn in_git(folder: &Path) -> bool {
    folder.is_absolute() && folder.ancestors().any(|f| f.join(".git").exists())
}

impl Form {
    pub(super) fn new(
        folders: Vec<String>,
        models: Entity<Models>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let task = cx.new(|cx| TextareaState::new(window, cx).auto_grow(3, 10));
        let first = folders.first().cloned().unwrap_or_default();
        let folder =
            cx.new(|cx| InputState::new(window, cx).default_value(first).placeholder("~/code/project"));
        let changed = |_: &mut Self, _: Entity<_>, _: &InputEvent, cx: &mut Context<Self>| cx.notify();
        models.update(cx, |m, _| m.look(Provider::Codex));
        let inputs = vec![
            cx.observe(&models, |_, _, cx| cx.notify()),
            cx.subscribe(&task, |_, _, _: &InputEvent, cx| cx.notify()),
            cx.subscribe(&folder, changed),
        ];
        Self {
            id: new_id(),
            task,
            folder,
            models,
            choice: Choice::default(),
            folders,
            provider: Provider::Codex,
            access: Access::Workspace,
            worktree: true,
            delegate: false,
            starting: false,
            problem: None,
            events: None,
            _inputs: inputs,
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn task(&self, cx: &App) -> String {
        self.task.read(cx).value().trim().to_owned()
    }

    pub fn write(&mut self, task: &str, folder: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.task.update(cx, |input, cx| input.set_value(task.to_owned(), window, cx));
        self.folder.update(cx, |input, cx| input.set_value(folder.to_owned(), window, cx));
    }

    pub(super) fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.task.update(cx, |task, cx| task.focus(window, cx));
    }

    pub(super) fn failed(&mut self, why: String, cx: &mut Context<Self>) {
        self.starting = false;
        self.problem = Some(why);
        cx.notify();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.starting || self.task(cx).is_empty() {
            return;
        }
        let folder = full(&self.folder.read(cx).value());
        // As the command line does it, so that both name a folder the same way.
        let cwd = match folder.canonicalize() {
            Ok(folder) if folder.is_dir() => folder,
            _ => return self.failed(format!("There is no folder {}", folder.display()), cx),
        };
        let Some(cwd) = cwd.to_str() else {
            return self.failed("The folder's name is not valid text".into(), cx);
        };
        let thread = Thread {
            id: self.id.clone(),
            provider: self.provider,
            cwd: cwd.to_owned(),
            model: self.choice.model.clone(),
            effort: self.choice.effort.clone(),
            access: self.access,
            native_id: None,
            worktree: None,
            delegate: self.delegate,
            parent_turn: None,
            forked_from: None,
            title: None,
        };
        self.starting = true;
        self.problem = None;
        cx.emit(if self.worktree && in_git(Path::new(cwd)) {
            let params = serde_json::json!({ "thread": thread, "branch": null });
            FormEvent::Start("thread.new_in_worktree", params)
        } else {
            FormEvent::Start("thread.new", serde_json::json!(thread))
        });
        cx.notify();
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let options = PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        };
        let chosen = cx.prompt_for_paths(options);
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = chosen.await
                && let Some(path) = paths.first()
            {
                let path = path.to_string_lossy().into_owned();
                let _ = this.update_in(cx, |this, window, cx| {
                    this.folder.update(cx, |input, cx| input.set_value(path, window, cx));
                });
            }
        })
        .detach();
    }

    /// What the agent may do, in words that are true for it.
    fn access_note(&self) -> String {
        access_note(self.access, self.provider)
    }
}

pub(super) fn access_note(access: Access, provider: Provider) -> String {
    match (access, provider) {
        (Access::Full, _) => "It never asks. It can run any command on this Mac.".into(),
        (Access::ReadOnly, Provider::Codex) => "It can read. It asks before it changes anything.".into(),
        (Access::ReadOnly, _) => "It asks before every edit and command.".into(),
        (_, Provider::Codex) => "It can change files in the folder, and asks before going further.".into(),
        (_, p) => format!(
            "It can change files in the folder. There is no sandbox: it asks about the rest, unless your own settings for {} allow it.",
            agent(p)
        ),
    }
}

pub(super) fn choice(name: &'static str, chosen: bool, cx: &App) -> Button {
    let button = second(name, cx).flex_1().label(name).selected(chosen);
    button.when(chosen, |b| b.border_color(cx.theme().primary).bg(cx.theme().accent).font_semibold())
}

pub(super) fn field(name: &'static str, content: impl IntoElement) -> Div {
    v_flex().gap(px(6.)).child(div().font_semibold().child(name)).child(content)
}

impl Render for Form {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = colors(cx);
        let mut agents = h_flex().gap_2();
        for p in [Provider::Codex, Provider::Claude, Provider::Antigravity] {
            let button = choice(agent(p), self.provider == p, cx);
            agents = agents.child(button.on_click(cx.listener(move |this, _, _, cx| {
                if this.provider != p {
                    this.provider = p;
                    this.choice = Choice::default();
                    this.models.update(cx, |m, _| m.look(p));
                }
                cx.notify();
            })));
        }
        let mut accesses = h_flex().gap_2();
        for (a, name) in
            [(Access::ReadOnly, "Read only"), (Access::Workspace, "Workspace"), (Access::Full, "Full access")]
        {
            let button = choice(name, self.access == a, cx);
            accesses = accesses.child(button.on_click(cx.listener(move |this, _, _, cx| {
                this.access = a;
                cx.notify();
            })));
        }
        let git = in_git(&full(&self.folder.read(cx).value()));
        let tree_note = if git {
            "Made from the last commit. Changes that are not committed are not in it."
        } else {
            "Only in a Git repository. The agent works in the folder itself."
        };
        let mut recent = h_flex().gap_1().flex_wrap();
        for (n, path) in self.folders.iter().enumerate() {
            let label = folder(path).to_owned();
            let path = path.clone();
            let button = Button::new(("folder", n)).ghost().xsmall().label(label).tooltip(path.clone());
            recent = recent.child(button.on_click(cx.listener(move |this, _, window, cx| {
                this.folder.update(cx, |input, cx| input.set_value(path.clone(), window, cx));
            })));
        }
        let note = quiet(self.access_note(), cx).when(self.access == Access::Full, |d| d.text_color(c.ask));
        let empty = self.task(cx).is_empty();
        let form = cx.entity().downgrade();
        let place = models::Place {
            anchor: gpui_kit::Anchor::TopLeft,
            own: Some("The agent's own default"),
            note: None,
            effort: true,
            off: self.starting,
        };
        let model_menus = models::menus(
            &self.models,
            self.provider,
            &self.choice,
            place,
            move |choice, _, cx| {
                let _ = form.update(cx, |form, cx| {
                    form.choice = choice;
                    cx.notify();
                });
            },
            cx,
        );
        v_flex()
            .gap_4()
            .text_size(px(14.))
            .child(field("What should it do?", Textarea::new(&self.task)))
            .child(field(
                "Folder",
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(Input::new(&self.folder)))
                            .child(
                                second("choose", cx)
                                    .label("Choose")
                                    .on_click(cx.listener(|this, _, window, cx| this.choose(window, cx))),
                            ),
                    )
                    .child(recent),
            ))
            .child(field("Agent", agents))
            .child(field("Model", model_menus))
            .child(field("Access", accesses.into_any_element()).child(note))
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        Checkbox::new("worktree")
                            .label("Work in its own worktree and branch")
                            .checked(self.worktree && git)
                            .disabled(!git)
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                this.worktree = *on;
                                cx.notify();
                            })),
                    )
                    .child(quiet(tree_note, cx).pl(px(24.))),
            )
            .child(
                Checkbox::new("delegate")
                    .label("Let it give work to other agents, which uses your plans")
                    .checked(self.delegate)
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        this.delegate = *on;
                        cx.notify();
                    })),
            )
            .children(self.problem.clone().map(|p| div().text_color(c.bad).child(p)))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        second("cancel", cx)
                            .label("Cancel")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(FormEvent::Cancel))),
                    )
                    .child(
                        Button::new("start")
                            .primary()
                            .label(if self.starting { "Starting" } else { "Start" })
                            .disabled(self.starting || empty)
                            .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
                    ),
            )
    }
}
