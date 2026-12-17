//! Workspaces: window setup, global actions and key bindings.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")] // no console window in release

mod assets;
mod spike;
mod theme;

use std::path::PathBuf;

use gpui_kit::*;

// Actions are unit structs. `gpui_kit::actions!` (not gpui's own macro) so that the app only
// depends on gpui-kit.
actions!(workspaces, [Save, Quit]);

fn main() {
    // Spike inputs: the folder to show and the file to open first.
    let root = std::env::var_os("WS_SPIKE_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    let initial_file = std::env::var_os("WS_SPIKE_FILE").filter(|f| !f.is_empty()).map(PathBuf::from);

    gpui_kit::application().with_assets(assets::AppAssets).run(move |cx: &mut App| {
        // Must come first: registers the component library (theme, inputs, dialogs, ...).
        gpui_kit::init(cx);
        theme::apply(cx);

        // Cmd on macOS, Ctrl elsewhere. ("secondary-s" is NOT accepted by KeyBinding::new: it panics.)
        // The third argument is the key context: None = everywhere, Some("Workspaces") = only
        // while focus is inside an element with `.key_context("Workspaces")`.
        #[cfg(target_os = "macos")]
        const MOD: &str = "cmd";
        #[cfg(not(target_os = "macos"))]
        const MOD: &str = "ctrl";
        let key = |k: &str| -> &'static str { Box::leak(format!("{MOD}-{k}").into_boxed_str()) };
        cx.bind_keys([
            KeyBinding::new(key("s"), Save, Some("Workspaces")),
            KeyBinding::new(key("q"), Quit, None),
        ]);
        // App-wide action handler (works whatever has focus).
        cx.on_action(|_: &Quit, cx| cx.quit());
        // Without this the process keeps running after the last window closes (macOS habit).
        cx.on_window_closed(|cx, _window_id| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1280.), px(800.)), cx))),
            window_min_size: Some(size(px(800.), px(500.))),
            titlebar: Some(TitlebarOptions { title: Some("Workspaces".into()), ..Default::default() }),
            ..Default::default()
        };
        // gpui_kit::open_window wraps the view in the library's Root, which draws dialogs,
        // notifications and tooltips. Do not use cx.open_window directly.
        gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| spike::Spike::new(root, initial_file, window, cx))
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
