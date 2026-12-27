use agent_hub::hub::Config;
use agent_hub_app::{link, ui};
use gpui_kit::component::TitleBar;
use gpui_kit::{
    App, AppContext as _, KeyBinding, Menu, MenuItem, TaskExt as _, WindowBounds, WindowOptions, actions, px,
    size,
};

actions!(agent_hub, [Hide, Quit]);

fn main() {
    let home = match Config::from_env() {
        Ok(config) => config.home,
        Err(e) => {
            eprintln!("agent-hub: {e:#}");
            std::process::exit(1);
        }
    };
    gpui_kit::application().with_assets(agent_hub_app::icons::Icons).run(move |cx: &mut App| {
        gpui_kit::init(cx);
        cx.set_app_identity("local.agent-hub", "Agent Hub");
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            // There is one window, and the agents go on without it.
            KeyBinding::new("cmd-w", Quit, None),
            KeyBinding::new("cmd-h", Hide, None),
            KeyBinding::new("cmd-n", ui::NewThread, None),
        ]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_action(|_: &Hide, cx| cx.hide());
        cx.set_menus([
            Menu::new("Agent Hub").items([
                MenuItem::action("Hide Agent Hub", Hide),
                MenuItem::separator(),
                MenuItem::action("Stop Daemon…", ui::StopDaemon),
                MenuItem::separator(),
                MenuItem::action("Quit Agent Hub", Quit),
            ]),
            Menu::new("File").items([
                MenuItem::action("New Thread", ui::NewThread),
                MenuItem::action("Import Session…", ui::ImportSession),
            ]),
        ]);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(None, size(px(1360.), px(860.)), cx)),
            window_min_size: Some(size(px(760.), px(480.))),
            ..TitleBar::window_options()
        };
        gpui_kit::open_window(options, cx, |window, cx| {
            window.set_window_title("Agent Hub");
            window.activate_window();
            // Without a bundle there are no notifications to ask about.
            let bundled = cx.app_path().is_ok_and(|p| p.extension().is_some_and(|e| e == "app"));
            let flag = home.join("asked-to-notify");
            cx.new(|cx| {
                let mut desk = ui::Desk::new(link::start(home), window, cx);
                if bundled {
                    desk.introduce_notices_once(flag);
                }
                desk
            })
        })
        .detach_and_log_err(cx);
    });
}
