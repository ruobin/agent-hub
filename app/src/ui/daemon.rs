//! Starting and stopping the daemon, and telling the user what happens while they are elsewhere.

use super::*;
use gpui_kit::SystemNotification;
use gpui_kit::component::button::ButtonVariant;
use gpui_kit::component::{Disableable as _, WindowExt as _};
use serde_json::json;

impl Desk {
    pub(super) fn daemon_news(&mut self, news: &News, cx: &mut Context<Self>) {
        if let News::Offline(_) = news {
            // However the request to stop was answered, it did.
            self.problems.remove(&Key::StopDaemon);
            self.busy.remove(&Key::StopDaemon);
        }
        match news {
            // Only when the app opens. Later it may have been stopped on purpose.
            News::Offline(_) if !self.state.loaded && !self.start_tried => self.start_daemon(cx),
            News::Threads(_) => {
                self.start_tried = true;
                self.problems.remove(&Key::StartDaemon);
            }
            _ => {}
        }
    }

    fn start_daemon(&mut self, cx: &mut Context<Self>) {
        self.start_tried = true;
        if self.busy.insert(Key::StartDaemon) {
            self.problems.remove(&Key::StartDaemon);
            let _ = self.asks.send(Ask::Start);
            cx.notify();
        }
    }

    pub(super) fn daemon_status(&self) -> &'static str {
        match &self.state.offline {
            Some(_) if self.busy.contains(&Key::StartDaemon) => "Starting the daemon",
            Some(_) => "Daemon stopped",
            None if self.busy.contains(&Key::StopDaemon) => "Stopping the daemon",
            None if self.state.loaded => "Daemon running",
            None => "Connecting",
        }
    }

    pub(super) fn daemon_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let c = colors(cx);
        let bar = h_flex()
            .id("offline")
            .test_support()
            .flex_none()
            .gap_3()
            .px(px(28.))
            .py(px(10.))
            .bg(c.ask_background)
            .border_b_1()
            .border_color(cx.theme().border);
        if self.state.offline.is_none() {
            let problem = self.problems.get(&Key::StopDaemon)?;
            return Some(bar.child(format!("The daemon was not stopped: {problem}")).into_any_element());
        }
        let starting = self.busy.contains(&Key::StartDaemon);
        let title = if starting { "Starting the daemon" } else { "The daemon is not running" };
        let what = match self.problems.get(&Key::StartDaemon) {
            Some(problem) => problem.clone(),
            None if self.state.loaded => "These are the threads as they were.".into(),
            None => "It runs the agents, and goes on when this window closes.".into(),
        };
        let button = Button::new("start-daemon").primary().small().label("Start").disabled(starting);
        let button = button.on_click(cx.listener(|this, _, _, cx| this.start_daemon(cx)));
        let text = v_flex().flex_1().min_w_0().child(div().font_semibold().child(title)).child(what);
        Some(bar.child(text).child(button).into_any_element())
    }

    pub(super) fn ask_to_stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.offline.is_some() || !self.state.loaded || window.has_active_dialog(cx) {
            return;
        }
        let working = self.state.threads.values().filter(|t| t.status.is_some_and(|s| !s.is_over())).count();
        let what = match working {
            0 => "No agent is working.".to_owned(),
            1 => "1 thread is working and will be interrupted.".to_owned(),
            n => format!("{n} threads are working and will be interrupted."),
        };
        let desk = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let desk = desk.clone();
            alert
                .title("Stop the daemon?")
                .description(what.clone())
                .ok_text("Stop")
                .ok_variant(ButtonVariant::Danger)
                .show_cancel(true)
                .on_ok(move |_, _, cx| {
                    let _ = desk.update(cx, |this, cx| this.ask(Key::StopDaemon, "hub.stop", json!({}), cx));
                    true
                })
        });
    }

    /// Tells the user what is new, unless they are looking at this window.
    pub(super) fn notify(&mut self, news: &News, window: &mut Window, cx: &mut Context<Self>) {
        // What was there when the app opened is not new.
        if !self.state.loaded {
            return;
        }
        let threads = match news {
            News::Threads(list) => &list.threads[..],
            News::Thread(t) => std::slice::from_ref(t),
            _ => return,
        };
        for new in threads {
            let id = &new.thread.id;
            if new.approvals.is_empty() && self.noticed.get(id) == Some(&notices::Kind::Asks) {
                self.dismiss(&id.clone(), cx);
            }
            if new.archived || window.is_window_active() {
                continue;
            }
            if let Some((kind, what)) = notices::news(self.state.threads.get(id), new) {
                // Not the command: notifications also show on a locked screen.
                cx.show_system_notification(SystemNotification {
                    tag: id.clone().into(),
                    title: format!("{} {what}", agent(new.thread.provider)).into(),
                    body: plain(&new.title).into(),
                    actions: vec![],
                });
                self.noticed.insert(id.clone(), kind);
            }
        }
    }

    /// Has macOS ask about notifications when the first prompt is sent, unless `flag` exists.
    /// It would otherwise ask at the first notice, and lose that one.
    pub fn introduce_notices_once(&mut self, flag: PathBuf) {
        self.introduce = (!flag.exists()).then_some(flag);
    }

    pub(super) fn introduce_notices(&mut self, cx: &mut Context<Self>) {
        if let Some(flag) = self.introduce.take()
            && std::fs::write(flag, "").is_ok()
        {
            cx.show_system_notification(SystemNotification {
                tag: "introduction".into(),
                title: "Agent Hub tells you here".into(),
                body: "When a thread needs you or ends while you use another app.".into(),
                actions: vec![],
            });
        }
    }

    fn dismiss(&mut self, thread: &str, cx: &mut Context<Self>) {
        if self.noticed.remove(thread).is_some() {
            cx.dismiss_system_notification(thread).detach();
        }
    }

    /// The user looks at the open thread.
    pub(super) fn seen(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.selected.clone() {
            self.dismiss(&id, cx);
        }
    }

    /// A click on a notification opens its thread.
    pub(super) fn open_from_notices(window: &mut Window, cx: &mut Context<Self>) {
        let (desk, handle) = (cx.entity().downgrade(), window.window_handle());
        cx.on_system_notification_response(move |response, cx| {
            let id = response.tag.to_string();
            cx.activate(true);
            let _ = handle.update(cx, |_, window, cx| {
                window.activate_window();
                desk.update(cx, |this, cx| {
                    if this.state.threads.contains_key(&id) {
                        this.select(id, window, cx);
                    }
                    cx.notify();
                })
            });
        });
    }
}
