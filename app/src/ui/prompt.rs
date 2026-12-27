//! Writing to a thread, stopping it, and starting new ones.

use super::*;
use crate::state::origin;
use crate::text::rest;
use gpui_kit::component::input::Textarea;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, WindowExt as _};
use new_thread::FormEvent;
use serde_json::json;

/// Asked for again with the same IDs, the daemon makes it only once.
pub struct Copy {
    id: String,
    turn_id: String,
    prompt: String,
    worktree: bool,
}

impl Desk {
    /// Gives what is in the box to a copy of the agent, which works alongside it.
    fn fork(&mut self, worktree: bool, cx: &mut Context<Self>) {
        let Some(thread) = self.selected.clone() else { return };
        let prompt = self.input.read(cx).value().trim().to_owned();
        let key = Key::Fork(thread.clone());
        if prompt.is_empty() || self.state.offline.is_some() || self.busy.contains(&key) {
            return;
        }
        let same = |c: &Copy| c.prompt == prompt && c.worktree == worktree;
        if !self.forking.get(&thread).is_some_and(same) {
            let copy = Copy { id: new_id(), turn_id: new_id(), prompt, worktree };
            self.forking.insert(thread.clone(), copy);
        }
        let c = &self.forking[&thread];
        let params = json!({ "from": thread, "id": c.id, "turn_id": c.turn_id, "prompt": c.prompt,
            "worktree": c.worktree });
        self.ask(key, "thread.fork", params, cx);
    }

    pub(super) fn forked(&mut self, thread: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(copy) = self.forking.remove(thread) else { return };
        self.take_out(thread, &copy.prompt, window, cx);
        if self.selected.as_deref() == Some(thread) {
            self.select(copy.id, window, cx);
        }
    }

    /// Sends what is in the box. If the agent works, `now` brings it into that work instead of after it.
    pub(super) fn send(&mut self, now: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.selected.clone() else { return };
        let prompt = self.input.read(cx).value().trim().to_owned();
        let key = Key::Send(thread.clone());
        if prompt.is_empty() || self.state.offline.is_some() || self.busy.contains(&key) {
            return;
        }
        let turn_id = match self.sending.get(&thread) {
            // Not known to have arrived. The daemon takes the same turn only once.
            Some((id, before)) if *before == prompt => id.clone(),
            _ => new_id(),
        };
        self.sending.insert(thread.clone(), (turn_id.clone(), prompt.clone()));
        let params = json!({ "thread_id": thread, "turn_id": turn_id, "prompt": prompt, "now": now });
        self.ask(key, "turn.send", params, cx);
        self.scroller.update(cx, |s, cx| s.scroll_to_end(cx));
        self.focus_prompt(window, cx);
    }

    pub(super) fn focus_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.inbox && !window.has_active_dialog(cx) {
            self.input.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    /// The daemon has the prompt, so it leaves the box. What was added meanwhile stays.
    pub(super) fn sent(&mut self, thread: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, prompt)) = self.sending.remove(thread) else { return };
        self.problems.remove(&Key::Send(thread.to_owned()));
        self.take_out(thread, &prompt, window, cx);
    }

    fn take_out(&mut self, thread: &str, prompt: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.as_deref() == Some(thread) {
            let left = rest(&self.input.read(cx).value(), prompt);
            self.input.update(cx, |input, cx| input.set_value(left, window, cx));
        } else if let Some(draft) = self.drafts.get_mut(thread) {
            *draft = rest(draft, prompt);
        }
    }

    /// Finds what the daemon did although its answer was lost.
    pub(super) fn notice_what_arrived(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(open) = &self.state.open {
            let id = open.thread.id.clone();
            if let Some((turn, _)) = self.sending.get(&id)
                && (open.turn(turn).is_some() || open.items.contains_key(turn))
                && !self.busy.contains(&Key::Send(id.clone()))
            {
                self.sent(&id, window, cx);
            }
        }
        if let Some(form) = &self.form {
            let id = form.read(cx).id().to_owned();
            if self.state.threads.contains_key(&id) && !self.busy.contains(&Key::New(id.clone())) {
                self.created(id.clone(), window, cx);
                let why = "The thread was made, but the connection was lost before the prompt was sent.";
                self.problems.insert(Key::Send(id), why.into());
            }
        }
    }

    /// Opens a thread that the form made, with its task in the box. Says whether to send it now.
    pub(super) fn created(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(form) = self.form.take_if(|f| f.read(cx).id() == id) else { return false };
        if let Some(dialog) = self.dialog.take() {
            window.close_dialog_by_id(dialog, cx);
        }
        let task = form.read(cx).task(cx);
        if self.selected.as_ref() == Some(&id) {
            // Opened from the list before the answer came, and perhaps written in.
            let old = self.input.read(cx).value().trim().to_owned();
            let text = if old.is_empty() { task } else { format!("{task}\n\n{old}") };
            self.input.update(cx, |input, cx| input.set_value(text, window, cx));
            return old.is_empty();
        }
        self.drafts.insert(id.clone(), task);
        self.select(id, window, cx);
        true
    }

    pub(super) fn open_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.offline.is_some() || !self.state.loaded || window.has_active_dialog(cx) {
            return;
        }
        let mut folders = self.state.folders(4);
        let current = self.state.open.as_ref().map(|c| origin(&c.thread));
        if let Some(current) = current {
            folders.retain(|f| *f != current);
            folders.insert(0, current);
            folders.truncate(4);
        }
        let form = match &self.form {
            Some(form) => form.clone(),
            None => {
                let models = self.models.clone();
                let form = cx.new(|cx| Form::new(folders, models, window, cx));
                let events = cx.subscribe_in(&form, window, |this, form, event, window, cx| match event {
                    FormEvent::Start(method, params) => {
                        let key = Key::New(form.read(cx).id().to_owned());
                        if this.state.offline.is_some() {
                            let why = "The daemon is not running.".into();
                            return form.update(cx, |form, cx| form.failed(why, cx));
                        }
                        this.ask(key, method, params.clone(), cx);
                    }
                    FormEvent::Cancel => {
                        if let Some(dialog) = this.dialog.take() {
                            window.close_dialog_by_id(dialog, cx);
                        }
                    }
                });
                // Goes with the form.
                form.update(cx, |form, _| form.events = Some(events));
                self.form = Some(form.clone());
                form
            }
        };
        let shown = form.clone();
        let id = window.open_dialog(cx, move |dialog, _, _| {
            dialog.title("New thread").w(px(600.)).overlay_closable(false).child(shown.clone())
        });
        // Only now, or the dialog moves the focus a moment later, away from what the user has clicked.
        form.update(cx, |form, cx| form.focus(window, cx));
        self.dialog = Some(id);
    }

    pub(super) fn sidebar_top(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let waiting = self.state.all_approvals().len();
        let off = self.state.offline.is_some() || !self.state.loaded;
        let count = if waiting > 0 { format!("{waiting} waiting") } else { "None".into() };
        let color = if waiting > 0 { colors(cx).ask } else { cx.theme().muted_foreground };
        v_flex()
            .px(px(10.))
            .pt(px(12.))
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        second("new-thread", cx)
                            .flex_1()
                            .label("New thread")
                            .disabled(off)
                            .on_click(cx.listener(|this, _, window, cx| this.open_form(window, cx))),
                    )
                    .child(
                        second("import", cx)
                            .label("Import")
                            .disabled(off)
                            .on_click(cx.listener(|this, _, window, cx| this.open_importer(window, cx))),
                    ),
            )
            .child(
                h_flex()
                    .id("open-inbox")
                    .test_support()
                    .justify_between()
                    .px_3()
                    .py_2()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(if self.inbox { cx.theme().accent } else { cx.theme().muted })
                    .cursor_pointer()
                    .child(div().font_medium().child("Approvals"))
                    .child(div().text_color(color).text_size(px(13.)).child(count))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.inbox = true;
                        this.settle(cx);
                        cx.notify();
                    })),
            )
    }

    pub(super) fn prompt_box(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(open) = &self.state.open else { return div().into_any_element() };
        let id = open.thread.id.clone();
        let (send, stop) = (Key::Send(id.clone()), Key::Stop(id.clone()));
        let working = open.busy();
        let off = self.state.offline.is_some();
        let empty = self.input.read(cx).value().trim().is_empty();
        let hint = if working {
            format!("Tell {} something while it works", agent(open.thread.provider))
        } else {
            format!("Write to {}", agent(open.thread.provider))
        };
        let bad = colors(cx).bad;
        // Also of a turn that was to run again.
        let last = open.turns.last().map(|t| Key::Again(t.id.clone()));
        let fork = Key::Fork(id.clone());
        let model = Key::Model(id.clone());
        let problems =
            [Some(&send), Some(&stop), Some(&fork), Some(&model), last.as_ref()].into_iter().flatten();
        let problems = problems.filter_map(|key| self.problems.get(key));
        let desk = cx.entity().downgrade();
        let thread = id.clone();
        let place = models::Place {
            anchor: gpui_kit::Anchor::BottomLeft,
            own: None,
            note: working.then_some("From the next prompt on"),
            effort: true,
            off: off || self.busy.contains(&model),
        };
        let choose = move |choice: Choice, _: &mut Window, cx: &mut App| {
            let params = json!({ "thread_id": thread, "model": choice.model, "effort": choice.effort });
            let key = Key::Model(thread.clone());
            let _ = desk.update(cx, |desk, cx| desk.ask(key, "thread.set_model", params, cx));
        };
        let provider = open.thread.provider;
        let menus = models::menus(&self.models, provider, &Choice::of(&open.thread), place, choose, cx);
        let buttons = h_flex()
            .gap_2()
            .child(menus.flex_1().min_w_0())
            .when(working, |d| {
                let label = if self.busy.contains(&stop) { "Stopping" } else { "Stop" };
                let button = second("stop", cx).label(label);
                d.child(button.disabled(off || self.busy.contains(&stop)).on_click(cx.listener(
                    move |this, _, _, cx| {
                        let params = json!({ "thread_id": id });
                        this.ask(Key::Stop(id.clone()), "thread.stop", params, cx);
                    },
                )))
            })
            .when(working && !empty, |d| {
                let copying = self.busy.contains(&fork);
                let desk = cx.entity().downgrade();
                let alongside = second("alongside", cx)
                    .label(if copying { "Copying" } else { "Run alongside" })
                    .disabled(off || copying)
                    .tooltip("Give this to a copy of the agent, which works at the same time")
                    .dropdown_menu_with_anchor(gpui_kit::Anchor::BottomRight, move |menu, _, _| {
                        let place = |label: &'static str, worktree: bool| {
                            let desk = desk.clone();
                            PopupMenuItem::new(label).on_click(move |_, _, cx| {
                                let _ = desk.update(cx, |desk, cx| desk.fork(worktree, cx));
                            })
                        };
                        menu.item(place("In a new worktree, from the last commit", true))
                            .item(place("In the same folder", false))
                    });
                let button = second("queue", cx).label("Queue").disabled(off || self.busy.contains(&send));
                d.child(alongside).child(
                    button
                        .tooltip("Send it when this work is done")
                        .on_click(cx.listener(|this, _, window, cx| this.send(false, window, cx))),
                )
            })
            .child(
                Button::new("send")
                    .primary()
                    .label(if working { "Send now" } else { "Send" })
                    .disabled(off || empty || self.busy.contains(&send))
                    .on_click(cx.listener(|this, _, window, cx| this.send(true, window, cx))),
            );
        v_flex()
            .gap_2()
            .children(problems.map(|p| div().text_color(bad).child(p.clone())))
            .child(
                v_flex()
                    .gap_1()
                    .p_2()
                    .rounded(px(11.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
                    .child(
                        div()
                            .relative()
                            .child(Textarea::new(&self.input).appearance(false).aria_label(hint.clone()))
                            .when(self.input.read(cx).value().is_empty(), |d| {
                                d.child(quiet(hint, cx).absolute().left_3().top(px(7.)))
                            }),
                    )
                    .child(buttons),
            )
            .into_any_element()
    }

    pub(super) fn again_button(&self, turn: &Turn, cx: &mut Context<Self>) -> impl IntoElement {
        let key = Key::Again(turn.id.clone());
        let off = self.state.offline.is_some() || self.busy.contains(&key);
        let turn = turn.clone();
        let button = second(SharedString::from(format!("again-{}", turn.id)), cx)
            .small()
            .label("Send the prompt again")
            .disabled(off)
            .on_click(cx.listener(move |this, _, _, cx| {
                // The same ID each time, so a second click cannot run it twice.
                let new = this.again.entry(turn.id.clone()).or_insert_with(new_id).clone();
                let params = json!({ "thread_id": turn.thread_id, "turn_id": new, "prompt": turn.prompt });
                this.ask(Key::Again(turn.id.clone()), "turn.send", params, cx);
            }));
        h_flex().pt_1().child(button)
    }
}
