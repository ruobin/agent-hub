//! How much of each agent's plan is used, below the list of threads.

use super::*;
use crate::icons::logo;
use crate::text::{ago, span};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::{relative, svg};
use std::time::{Duration, Instant};

/// From here on the user may want to hold back. Claude uses the same two.
const MUCH: f64 = 75.;
const NEARLY_ALL: f64 = 90.;

const TICK: Duration = Duration::from_secs(30);
/// How long the numbers are good for, while an agent works and while none does.
const WORKING: Duration = Duration::from_secs(180);
const RESTING: Duration = Duration::from_secs(600);

pub struct Plans {
    all: Vec<Usage>,
    asked: Option<Instant>,
    /// The daemon was asked, and has not answered yet.
    waiting: bool,
    _clock: Task<()>,
}

impl Plans {
    pub fn new(window: &mut Window, cx: &mut Context<Desk>) -> Self {
        let clock = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let tick = |this: &mut Desk, window: &mut Window, cx: &mut Context<Desk>| {
                    // Nobody looks, and each look costs the computer some work.
                    if window.is_window_active() {
                        this.look_at_plans(window);
                        cx.notify();
                    }
                };
                if this.update_in(cx, tick).is_err() {
                    return;
                }
            }
        });
        Self { all: Vec::new(), asked: None, waiting: false, _clock: clock }
    }
}

fn window_name(minutes: i64) -> String {
    match minutes {
        10_080 => "Week".into(),
        m if m % 1440 == 0 => format!("{} days", m / 1440),
        m if m % 60 == 0 => format!("{} hours", m / 60),
        m => format!("{m} min"),
    }
}

/// A window that has ended since has nothing used, as far as we know.
fn used(l: &Limit) -> f64 {
    if l.resets_at.is_some_and(|at| at <= now()) { 0. } else { l.used.clamp(0., 100.) }
}

fn shade(used: f64, cx: &App) -> Hsla {
    let c = colors(cx);
    match used {
        NEARLY_ALL.. => c.bad,
        MUCH.. => c.ask,
        _ => c.work,
    }
}

fn bar(used: f64, cx: &App) -> Div {
    // A little shows as soon as anything is used.
    let part = if used > 0. { (used / 100.).max(0.03) } else { 0. };
    div()
        .h(px(4.))
        .w_full()
        .rounded_full()
        .overflow_hidden()
        .bg(cx.theme().border)
        .child(div().h_full().w(relative(part as f32)).rounded_full().bg(shade(used, cx)))
}

fn resets(l: &Limit) -> Option<String> {
    l.resets_at.filter(|at| *at > now()).map(|at| format!("Resets in {}", span(at - now())))
}

/// One limit: its name and how much is used, with a bar below.
fn gauge(l: &Limit, cx: &App) -> Div {
    let used = used(l);
    let much = used >= MUCH;
    let number = div().flex_none().font_semibold().child(format!("{used:.0}%"));
    v_flex()
        .flex_1()
        .min_w_0()
        .gap(px(4.))
        .child(
            h_flex()
                .justify_between()
                .gap_1()
                .text_size(px(11.5))
                .line_height(px(14.))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(cx.theme().muted_foreground)
                        .child(window_name(l.minutes)),
                )
                .child(if much { number.text_color(shade(used, cx)) } else { number }),
        )
        .child(bar(used, cx))
        // Then it matters most.
        .children(
            resets(l)
                .filter(|_| much)
                .map(|t| quiet(t, cx).text_size(px(11.)).line_height(px(13.)).truncate()),
        )
}

/// Everything there is to know, for the tooltip.
fn details(u: &Usage, cx: &App) -> Div {
    let title = match &u.plan {
        Some(plan) => format!("{} {}", agent(u.provider), plain(plan)),
        None => agent(u.provider).to_owned(),
    };
    let mut all = v_flex()
        .w(px(272.))
        .py_1()
        .gap(px(10.))
        .text_size(px(12.5))
        .child(div().font_semibold().child(title));
    let mut group = None;
    for l in &u.limits {
        if l.name != group {
            all = all.children(l.name.as_ref().map(|n| quiet(plain(n), cx).text_size(px(12.))));
            group = l.name.clone();
        }
        let used = used(l);
        all = all.child(
            v_flex()
                .gap(px(4.))
                .child(
                    h_flex()
                        .justify_between()
                        .child(window_name(l.minutes))
                        .child(div().font_semibold().child(format!("{used:.0}% used"))),
                )
                .child(bar(used, cx))
                .children(resets(l).map(|t| quiet(t, cx).text_size(px(11.5)))),
        );
    }
    if u.limits.is_empty() && u.error.is_none() {
        all = all.child(quiet("This account has no plan limits.", cx));
    }
    if let Some(why) = &u.error {
        let why: String = plain(why).chars().take(300).collect();
        all = all.child(div().text_color(colors(cx).ask).child(format!("Could not check: {why}")));
    }
    let checked =
        if u.checked_at > 0 { format!("Checked {}. ", ago(now(), u.checked_at)) } else { String::new() };
    all.child(quiet(checked + "Click to check again.", cx).text_size(px(11.5)))
}

impl Desk {
    /// Asks for new numbers if those that are here are old.
    pub(super) fn look_at_plans(&mut self, window: &Window) {
        if !window.is_window_active() && self.plans.asked.is_some() {
            return;
        }
        let working = self.state.threads.values().any(|t| t.status.is_some_and(|s| !s.is_over()));
        let good_for = if working { WORKING } else { RESTING };
        // One that has started again since.
        let over = |l: &Limit| l.resets_at.is_some_and(|at| at <= now());
        let over = self.plans.all.iter().any(|u| u.error.is_none() && u.limits.iter().any(over));
        if over || self.plans.asked.is_none_or(|at| at.elapsed() >= good_for) {
            self.ask_plans(false);
        }
    }

    fn ask_plans(&mut self, fresh: bool) {
        if self.state.offline.is_none() && !self.plans.waiting {
            self.plans.waiting = true;
            self.plans.asked = Some(Instant::now());
            let _ = self.asks.send(Ask::Usage(fresh));
        }
    }

    pub(super) fn plans_found(&mut self, found: Result<Vec<Usage>, String>, cx: &mut Context<Self>) {
        self.plans.waiting = false;
        // Without an answer, what is here stays.
        if let Ok(all) = found {
            self.plans.all = all;
        }
        cx.notify();
    }

    pub(super) fn plans(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.plans.all.is_empty() {
            return None;
        }
        let state = if self.plans.waiting { "Checking" } else { "" };
        let mut all = v_flex()
            .flex_none()
            .px(px(10.))
            .pt(px(10.))
            .pb(px(8.))
            .border_t_1()
            .border_color(cx.theme().border)
            .when(self.state.offline.is_some(), |d| d.opacity(0.5))
            .child(
                h_flex()
                    .justify_between()
                    .px_2()
                    .pb(px(2.))
                    .child(quiet("Plan usage", cx).text_size(px(12.)).font_semibold())
                    .child(quiet(state, cx).text_size(px(11.5))),
            );
        for u in &self.plans.all {
            let main: Vec<_> = u.limits.iter().filter(|l| l.main).collect();
            let gauges = h_flex().flex_1().min_w_0().gap(px(14.));
            let gauges = if main.is_empty() {
                let text = if u.error.is_some() { "Could not check" } else { "No limits" };
                gauges.child(quiet(text, cx).text_size(px(11.5)))
            } else {
                gauges.children(main.into_iter().map(|l| gauge(l, cx)))
            };
            let shown = u.clone();
            all = all.child(
                h_flex()
                    .id(SharedString::from(format!("plan-{}", u.provider.as_str())))
                    .test_support()
                    .gap(px(10.))
                    .px_2()
                    .py(px(7.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .hover(|d| d.bg(cx.theme().muted))
                    // Older numbers.
                    .when(u.error.is_some(), |d| d.opacity(0.6))
                    .child(
                        svg()
                            .path(logo(u.provider))
                            .flex_none()
                            .size(px(15.))
                            .text_color(cx.theme().foreground),
                    )
                    .child(gauges)
                    .tooltip(move |window, cx| {
                        let shown = shown.clone();
                        Tooltip::element(move |_, cx| details(&shown, cx)).build(window, cx)
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.ask_plans(true);
                        cx.notify();
                    })),
            );
        }
        Some(all.into_any_element())
    }
}
