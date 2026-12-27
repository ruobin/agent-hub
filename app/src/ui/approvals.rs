//! What waits for the user's yes or no: above the prompt box, and all in one place.

use super::*;
use crate::text::exact;
use gpui_kit::component::Disableable as _;
use serde_json::json;
use std::time::Duration;

/// How long the buttons rest after the cards moved. Longer than a double click.
const REST: Duration = Duration::from_millis(700);

/// Where a card is, and so what it says about its thread.
enum Place {
    /// Above the prompt box of the thread that asks.
    Own,
    /// Above that of the thread it works for.
    Parent,
    Inbox,
}

impl Desk {
    /// Lets the buttons rest if other approvals are on show than before.
    pub(super) fn settle(&mut self, cx: &mut Context<Self>) {
        let ids = |a: Vec<&Approval>| a.into_iter().map(|a| a.id.clone()).collect();
        let on_show = if self.inbox {
            (true, ids(self.state.all_approvals().into_iter().map(|(_, a)| a).collect()))
        } else {
            (false, ids(self.state.open_approvals().into_iter().map(|(_, a)| a).collect()))
        };
        if on_show == self.on_show {
            return;
        }
        self.on_show = on_show;
        self.settled = false;
        self._settle = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REST).await;
            let _ = this.update(cx, |this, cx| {
                this.settled = true;
                cx.notify();
            });
        }));
    }

    fn answer(&mut self, id: String, decision: Decision, window: &mut Window, cx: &mut Context<Self>) {
        if self.settled {
            let params = json!({ "approval_id": id, "decision": decision });
            self.ask(Key::Answer(id), "approval.answer", params, cx);
            // The button is about to go, and the keyboard with it.
            self.focus_prompt(window, cx);
        }
    }

    /// Those of the open thread, and of the ones that work for it.
    pub(super) fn approvals(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let open = self.state.open.as_ref()?;
        let cards: Vec<_> = (self.state.open_approvals().into_iter())
            .map(|(from, a)| match from {
                None => self.card(&open.thread, "", a, Place::Own, cx),
                Some(t) => self.card(&t.thread, &t.title, a, Place::Parent, cx),
            })
            .collect();
        if cards.is_empty() {
            return None;
        }
        let list = v_flex().id("approvals").gap(px(10.)).max_h(px(380.)).overflow_y_scroll().children(cards);
        Some(list.into_any_element())
    }

    pub(super) fn inbox(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let all = self.state.all_approvals();
        let empty = all.is_empty();
        let cards = all.into_iter().map(|(t, a)| self.card(&t.thread, &t.title, a, Place::Inbox, cx));
        let cards: Vec<_> = cards.collect();
        v_flex()
            .size_full()
            .min_h_0()
            .child(
                div()
                    .px(px(28.))
                    .py(px(16.))
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .text_size(px(17.))
                    .font_semibold()
                    .child("Approvals"),
            )
            .child(
                v_flex().id("inbox").flex_1().min_h_0().overflow_y_scroll().px(px(28.)).py(px(20.)).child(
                    v_flex()
                        .max_w(px(900.))
                        .gap(px(14.))
                        .when(empty, |d| d.child(quiet("Nothing waits for you", cx)))
                        .children(cards),
                ),
            )
    }

    fn card(
        &self,
        t: &Thread,
        title: &str,
        a: &Approval,
        place: Place,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = colors(cx);
        let key = Key::Answer(a.id.clone());
        let detail = exact(&a.detail);
        let styles = match a.kind {
            ItemKind::Command => {
                self.paint.code(format!("{}/asked", a.id), "bash", &detail, &cx.theme().highlight_theme)
            }
            _ => Styles::new(),
        };
        let what = if a.kind == ItemKind::Command { "Run a command?" } else { "Allow this?" };
        let what = match place {
            Place::Parent => format!("{}, working for this thread, asks: {what}", agent(t.provider)),
            _ => what.into(),
        };
        let off = !self.settled || self.state.offline.is_some() || self.busy.contains(&key);
        let named = |name: &str| SharedString::from(format!("{name}-{}", a.id));
        let button = |button: Button, label: &'static str, decision: Decision| {
            let id = a.id.clone();
            button.label(label).disabled(off).on_click(
                cx.listener(move |this, _, window, cx| this.answer(id.clone(), decision, window, cx)),
            )
        };
        let buttons = h_flex()
            .flex_wrap()
            .gap_2()
            .child(button(Button::new(named("allow")).primary(), "Allow once", Decision::Accept))
            // Antigravity only offers "once".
            .when(t.provider != Provider::Antigravity, |d| {
                d.child(button(
                    second(named("session"), cx),
                    "Allow for this session",
                    Decision::AcceptForSession,
                ))
            })
            .child(button(second(named("deny"), cx), "Deny", Decision::Decline));
        let from = matches!(place, Place::Inbox).then(|| {
            let id = t.id.clone();
            Button::new(SharedString::from(format!("from-{}", a.id)))
                .link()
                .small()
                .label(format!("{}: {title}", agent(t.provider)))
                .on_click(cx.listener(move |this, _, window, cx| this.select(id.clone(), window, cx)))
        });
        v_flex()
            .id(SharedString::from(format!("approval-{}", a.id)))
            .test_support()
            .flex_none()
            .gap_2()
            .px_4()
            .py_3()
            .rounded(px(10.))
            .border_1()
            .border_color(c.ask)
            .bg(c.ask_background)
            .child(
                h_flex().gap_3().child(div().flex_1().min_w_0().font_semibold().child(what)).children(from),
            )
            // All of it: the user must be able to see what they allow.
            .child(
                mono(cx)
                    .id(SharedString::from(format!("detail-{}", a.id)))
                    .max_h(px(160.))
                    .overflow_y_scroll()
                    .px_3()
                    .py_2()
                    .rounded(px(6.))
                    .bg(cx.theme().background)
                    .child(painted(detail, styles)),
            )
            .children(a.reason.as_ref().map(|r| div().text_size(px(13.)).child(exact(r))))
            .children(self.problems.get(&key).map(|p| div().text_color(c.bad).child(p.clone())))
            .child(buttons)
            .into_any_element()
    }
}
