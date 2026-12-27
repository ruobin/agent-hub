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
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(move |cx: &mut App| {
        gpui_kit::init(cx);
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
            Menu::new("agent-hub").items([
                MenuItem::action("Hide agent-hub", Hide),
                MenuItem::separator(),
                MenuItem::action("Quit agent-hub", Quit),
            ]),
            Menu::new("File").items([MenuItem::action("New Thread", ui::NewThread)]),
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
            window.set_window_title("agent-hub");
            window.activate_window();
            cx.new(|cx| ui::Desk::new(link::start(home), window, cx))
        })
        .detach_and_log_err(cx);
    });
}
