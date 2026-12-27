//! Tandom: window setup, global actions and key bindings.

mod access;
mod app_tools;
mod assets;
mod branch_dialog;
mod branch_popup;
#[cfg(target_os = "macos")]
mod browser_panel;
#[cfg(target_os = "macos")]
mod extensions;
#[cfg(target_os = "macos")]
mod extensions_page;
// Parts of the contract are only used by the real Claude panel.
#[allow(dead_code)]
mod claude_contract;
mod change_marks;
mod checks_view;
mod claude_panel;
mod clone_dialog;
mod collapse;
mod commit_panel;
mod conflicts_dialog;
mod diagnostics;
mod diff_view;
mod editor_pane;
mod file_icons;
mod file_menu;
mod file_tree;
mod files_panel;
mod finish_dialog;
mod git_log;
mod git_panel;
mod history_view;
mod hunk_choices;
mod image_view;
mod isolate_dialog;
mod jira_page;
mod jira_picker;
mod languages;
mod markdown_preview;
mod merge_view;
mod new_ticket_dialog;
mod new_workspace_dialog;
mod notifications;
mod pull_dialog;
mod pull_dialogs;
mod pull_view;
mod scripts_bar;
mod search_modal;
mod search_view;
mod settings_dialog;
mod shell;
mod sign_in;
#[cfg(target_os = "macos")]
mod stalls;
mod symbols;
mod terminal_panel;
mod terminal_view;
mod theme;
mod toast;
mod ui;
mod ui_state;
mod updater;
mod vcs_dialogs;
mod vue;
#[cfg(target_os = "macos")]
mod web_access;
mod window_state;

use gpui_kit::*;

use shell::Shell;
use crate::theme::px;

// Actions are unit structs. `gpui_kit::actions!` (not gpui's own macro) so that the app only
// depends on gpui-kit.
actions!(
    tandom,
    [
        Save,
        CloseTab,
        ReopenClosedTab,
        NextTab,
        FocusSearch,
        GoToSymbol,
        FindUsages,
        Quit,
        GitCommit,
        GitPush,
        GitPull,
        OpenSettings,
        DebugInject,
        NextArea,
        PreviousArea,
        ToggleTerminal,
        OpenFolder,
        CloneRepository,
        CheckForUpdates,
        NewFile,
        NewBrowserTab,
        ZoomInterfaceIn,
        ZoomInterfaceOut,
        ZoomInterfaceReset
    ]
);

/// The main window's view, for the app-wide key bindings.
struct MainShell(WeakEntity<Shell>, AnyWindowHandle);

impl Global for MainShell {}

/// Runs `f` on the shell in its window; a no-op when the window is gone. Deferred, because an
/// app-wide action handler runs while the window is busy dispatching the key press, and a
/// window can not be updated from inside its own update.
fn with_shell(cx: &mut App, f: impl FnOnce(&mut Shell, &mut Window, &mut Context<Shell>) + 'static) {
    cx.defer(move |cx| {
        let Some((shell, window)) = cx.try_global::<MainShell>().map(|main| (main.0.clone(), main.1)) else {
            return;
        };
        let _ = window.update(cx, |_, window, cx| {
            let _ = shell.update(cx, |shell, cx| f(shell, window, cx));
        });
    });
}

/// Keys of the terminal panel. Must be bound after the app-wide keys: a binding with the
/// "Terminal" context and one without are of equal rank while a terminal has focus, and then
/// the one bound later wins.
///
/// - Alt+F12 (PhpStorm) and Ctrl+` show, focus or hide the panel, from anywhere.
/// - In a terminal, Cmd+C/Cmd+V copy and paste (Ctrl+Shift+C/V elsewhere), Cmd+W closes the
///   terminal tab instead of the editor tab, Cmd+T opens another terminal tab (instead of Pull).
/// - Keys the shell needs are taken away from the app and the library while a terminal has
///   focus (`NoAction`): Tab and Shift+Tab (focus moving), Escape, and off macOS the Ctrl
///   combinations the app uses (Ctrl+W, Ctrl+K, Ctrl+P, Ctrl+T, Ctrl+S, Ctrl+Q, ...), so
///   readline and editors get them. The terminal's own key handler then sends them.
fn terminal_bindings(cx: &mut App) {
    use terminal_view::{CloseTerminalTab, Copy, NewTerminalTab, Paste, SelectAll};
    const CONTEXT: Option<&str> = Some("Terminal");
    cx.bind_keys([
        KeyBinding::new("alt-f12", ToggleTerminal, None),
        KeyBinding::new("ctrl-`", ToggleTerminal, None),
        KeyBinding::new("tab", NoAction, CONTEXT),
        KeyBinding::new("shift-tab", NoAction, CONTEXT),
        KeyBinding::new("escape", NoAction, CONTEXT),
        KeyBinding::new("ctrl-tab", NoAction, CONTEXT),
        KeyBinding::new("f6", NoAction, CONTEXT),
        KeyBinding::new("shift-f6", NoAction, CONTEXT),
    ]);
    #[cfg(target_os = "macos")]
    cx.bind_keys([
        KeyBinding::new("cmd-c", Copy, CONTEXT),
        KeyBinding::new("cmd-v", Paste, CONTEXT),
        KeyBinding::new("cmd-a", SelectAll, CONTEXT),
        KeyBinding::new("cmd-w", CloseTerminalTab, CONTEXT),
        KeyBinding::new("cmd-t", NewTerminalTab, CONTEXT),
    ]);
    #[cfg(not(target_os = "macos"))]
    {
        cx.bind_keys([
            KeyBinding::new("ctrl-shift-c", Copy, CONTEXT),
            KeyBinding::new("ctrl-shift-v", Paste, CONTEXT),
            KeyBinding::new("ctrl-shift-a", SelectAll, CONTEXT),
            KeyBinding::new("ctrl-shift-w", CloseTerminalTab, CONTEXT),
            KeyBinding::new("ctrl-shift-t", NewTerminalTab, CONTEXT),
        ]);
        cx.bind_keys(
            [
                "ctrl-s",
                "ctrl-w",
                "ctrl-p",
                "ctrl-q",
                "ctrl-k",
                "ctrl-t",
                "ctrl-shift-k",
                "ctrl-,",
                "ctrl-a",
                "ctrl-e",
                "ctrl-c",
                "ctrl-v",
                "ctrl-z",
                "ctrl-y",
                "ctrl-x",
                "ctrl-d",
                "ctrl-u",
                "ctrl-l",
                "ctrl-r",
                "ctrl-f",
                "ctrl-b",
                "ctrl-n",
                "ctrl-h",
            ]
            .map(|key| KeyBinding::new(key, NoAction, CONTEXT)),
        );
    }
}

/// Keys of the in-app browser panel (macOS only): zoom and find-on-page, as in a regular browser.
/// Scoped the same way as `terminal_bindings`, so they only fire while a browser tab has focus.
#[cfg(target_os = "macos")]
fn browser_bindings(cx: &mut App) {
    use browser_panel::{FindOnPage, ShowDevTools, ZoomIn, ZoomOut, ZoomReset};
    const CONTEXT: Option<&str> = Some("Browser");
    cx.bind_keys([
        // the last binding is the one menus show: plain Cmd+= rather than Cmd+Shift+=
        KeyBinding::new("cmd-shift-=", ZoomIn, CONTEXT),
        KeyBinding::new("cmd-=", ZoomIn, CONTEXT),
        KeyBinding::new("cmd--", ZoomOut, CONTEXT),
        KeyBinding::new("cmd-0", ZoomReset, CONTEXT),
        KeyBinding::new("cmd-f", FindOnPage, CONTEXT),
        KeyBinding::new("cmd-alt-i", ShowDevTools, CONTEXT),
    ]);
}

fn main() {
    // Started by an agent's CLI as Tandom's MCP server: pass its messages to the running app.
    if std::env::args_os().nth(1).is_some_and(|arg| arg == tandom_core::app_tools::BRIDGE_ARG) {
        std::process::exit(tandom_core::app_tools::run_bridge());
    }
    // Before anything reads the state: settings saved under the old name are moved over.
    tandom_core::api::AppState::move_old_folder();
    tandom_core::api::restore_claude_models();
    // The log file and the crash report (`diagnostics.rs` shows it at the next start).
    tandom_core::log::init(&tandom_core::log::default_dir());
    gpui_kit::application().with_assets(assets::AppAssets).run(move |cx: &mut App| {
        // Must come first: registers the component library (theme, inputs, dialogs, ...).
        gpui_kit::init(cx);
        theme::apply(cx);
        languages::register();
        vue::register();

        // Cmd on macOS, Ctrl elsewhere. ("secondary-s" is NOT accepted by KeyBinding::new: it panics.)
        // The bindings have no key context, so they work whatever has focus; the handlers
        // below are app-wide for the same reason.
        #[cfg(target_os = "macos")]
        const MOD: &str = "cmd";
        #[cfg(not(target_os = "macos"))]
        const MOD: &str = "ctrl";
        let key = |k: &str| -> &'static str { Box::leak(format!("{MOD}-{k}").into_boxed_str()) };
        cx.bind_keys([
            KeyBinding::new(key("s"), Save, None),
            KeyBinding::new(key("w"), CloseTab, None),
            KeyBinding::new(key("shift-t"), ReopenClosedTab, None),
            // Search: double Shift as PhpStorm's "Search Everywhere" (gpui turns a lone Shift
            // press-and-release into a "shift" keystroke; the two must land within a second), plus
            // Cmd+Shift+O as its "Go to file". Cmd+P is left free (the user has it bound elsewhere)
            // and Cmd+Shift+F is the editor's Replace.
            KeyBinding::new("shift shift", FocusSearch, None),
            KeyBinding::new(key("shift-o"), FocusSearch, None),
            // The name at the cursor of an editor, as in PhpStorm.
            KeyBinding::new(key("b"), GoToSymbol, None),
            KeyBinding::new("alt-f7", FindUsages, None),
            KeyBinding::new("ctrl-tab", NextTab, None),
            KeyBinding::new("f6", NextArea, None),
            KeyBinding::new("shift-f6", PreviousArea, None),
            KeyBinding::new(key("q"), Quit, None),
            // Git for the repo of the active file, as in the git menu.
            KeyBinding::new(key("k"), GitCommit, None),
            KeyBinding::new(key("shift-k"), GitPush, None),
            KeyBinding::new(key("t"), GitPull, None),
            KeyBinding::new(key(","), OpenSettings, None),
            KeyBinding::new(key("n"), NewFile, None),
            // Zoom of the whole interface. In the browser panel the same keys zoom the page.
            KeyBinding::new(key("="), ZoomInterfaceIn, None),
            KeyBinding::new(key("shift-="), ZoomInterfaceIn, None),
            KeyBinding::new(key("-"), ZoomInterfaceOut, None),
            KeyBinding::new(key("0"), ZoomInterfaceReset, None),
        ]);
        // The in-app browser is macOS only.
        #[cfg(target_os = "macos")]
        cx.bind_keys([KeyBinding::new("cmd-shift-b", NewBrowserTab, None)]);
        // The library binds Ctrl+K in text inputs to "delete to the end of the line" (an Emacs
        // habit) on every system. Off macOS that is our Commit key, and a binding with a context
        // beats one without, so Commit is bound in that context too.
        #[cfg(not(target_os = "macos"))]
        cx.bind_keys([KeyBinding::new("ctrl-k", GitCommit, Some("Input"))]);
        terminal_bindings(cx);
        access::bind_keys(cx);
        #[cfg(target_os = "macos")]
        browser_bindings(cx);
        // In a picture the zoom keys zoom the picture, and the "reset" one fits it.
        {
            use image_view::{ZoomIn, ZoomOut, ZoomToFit, KEY_CONTEXT};
            cx.bind_keys([
                KeyBinding::new(key("shift-="), ZoomIn, Some(KEY_CONTEXT)),
                KeyBinding::new(key("="), ZoomIn, Some(KEY_CONTEXT)),
                KeyBinding::new(key("-"), ZoomOut, Some(KEY_CONTEXT)),
                KeyBinding::new(key("0"), ZoomToFit, Some(KEY_CONTEXT)),
            ]);
        }
        cx.on_action(|_: &ToggleTerminal, cx| with_shell(cx, |shell, window, cx| shell.toggle_terminal(window, cx)));
        // Tests inject Claude panel events through a file (see `Shell::debug_inject`).
        if std::env::var_os("WS_DEBUG_INJECT").is_some() {
            cx.bind_keys([KeyBinding::new("ctrl-alt-shift-f9", DebugInject, None)]);
            cx.on_action(|_: &DebugInject, cx| with_shell(cx, |shell, window, cx| shell.debug_inject(window, cx)));
        }
        cx.on_action(|_: &GitCommit, cx| with_shell(cx, |shell, window, cx| shell.commit_shortcut(window, cx)));
        cx.on_action(|_: &GitPush, cx| with_shell(cx, |shell, window, cx| shell.push_shortcut(window, cx)));
        cx.on_action(|_: &GitPull, cx| with_shell(cx, |shell, window, cx| shell.pull_shortcut(window, cx)));
        cx.on_action(|_: &OpenFolder, cx| with_shell(cx, |shell, window, cx| shell.open_folder(window, cx)));
        cx.on_action(|_: &CloneRepository, cx| with_shell(cx, |shell, window, cx| shell.open_clone_repo(window, cx)));
        cx.on_action(|_: &OpenSettings, cx| with_shell(cx, |shell, window, cx| shell.open_settings(window, cx)));
        cx.on_action(|_: &CheckForUpdates, cx| updater::check_now(cx));
        cx.on_action(|_: &Save, cx| with_shell(cx, |shell, window, cx| shell.save_file(window, cx)));
        cx.on_action(|_: &CloseTab, cx| with_shell(cx, |shell, window, cx| shell.close_tab(window, cx)));
        cx.on_action(|_: &ReopenClosedTab, cx| with_shell(cx, |shell, window, cx| shell.reopen_closed_tab(window, cx)));
        cx.on_action(|_: &NextTab, cx| with_shell(cx, |shell, window, cx| shell.next_tab(window, cx)));
        cx.on_action(|_: &NextArea, cx| with_shell(cx, |shell, window, cx| shell.next_area(false, window, cx)));
        cx.on_action(|_: &PreviousArea, cx| with_shell(cx, |shell, window, cx| shell.next_area(true, window, cx)));
        cx.on_action(|_: &FocusSearch, cx| with_shell(cx, |shell, window, cx| shell.focus_search(window, cx)));
        cx.on_action(|_: &GoToSymbol, cx| with_shell(cx, |shell, window, cx| shell.look_up_symbol(false, window, cx)));
        cx.on_action(|_: &FindUsages, cx| with_shell(cx, |shell, window, cx| shell.look_up_symbol(true, window, cx)));
        cx.on_action(|_: &NewFile, cx| with_shell(cx, |shell, window, cx| shell.new_file(window, cx)));
        cx.on_action(|_: &NewBrowserTab, cx| with_shell(cx, |shell, window, cx| shell.new_browser_tab(window, cx)));
        cx.on_action(|_: &ZoomInterfaceIn, cx| with_shell(cx, |shell, window, cx| shell.zoom_ui(Some(true), window, cx)));
        cx.on_action(|_: &ZoomInterfaceOut, cx| with_shell(cx, |shell, window, cx| shell.zoom_ui(Some(false), window, cx)));
        cx.on_action(|_: &ZoomInterfaceReset, cx| with_shell(cx, |shell, window, cx| shell.zoom_ui(None, window, cx)));
        // Quitting drops unsaved editor tabs, so the shell asks first. Without a window there is
        // nothing to lose.
        cx.on_action(|_: &Quit, cx| {
            if cx.windows().is_empty() {
                cx.quit();
            } else {
                with_shell(cx, |shell, window, cx| shell.request_quit(window, cx));
            }
        });
        // The macOS menu bar (ignored on other systems). The Edit menu's standard items carry the
        // native Cut/Copy/Paste/Select-All key equivalents, which AppKit sends down the responder
        // chain: that is what makes Cmd+C/V/X/A work in the in-app browser's WKWebView (and in OS
        // panels), where GPUI's own key handling does not reach. In a GPUI text input or the
        // terminal those keys are caught by their own bindings before the menu is consulted, so the
        // menu is only a fallback there. The actions bound here give the items their shortcuts and
        // handle a menu click while a GPUI input (not a native view) has focus.
        use gpui_kit::component::input::{
            Copy as EditCopy, Cut as EditCut, Paste as EditPaste, Redo as EditRedo,
            SelectAll as EditSelectAll, Undo as EditUndo,
        };
        cx.set_menus(vec![
            gpui_kit::Menu {
                name: "Tandom".into(),
                disabled: false,
                items: vec![
                    MenuItem::action("Check for Updates…", CheckForUpdates),
                    MenuItem::action("Settings…", OpenSettings),
                    MenuItem::separator(),
                    MenuItem::action("Quit Tandom", Quit),
                ],
            },
            gpui_kit::Menu {
                name: "File".into(),
                disabled: false,
                items: vec![
                    MenuItem::action("New File…", NewFile),
                    #[cfg(target_os = "macos")]
                    MenuItem::action("New Browser Tab", NewBrowserTab),
                    MenuItem::separator(),
                    MenuItem::action("Open Folder…", OpenFolder),
                    MenuItem::action("Clone Repository…", CloneRepository),
                    MenuItem::separator(),
                    MenuItem::action("Save", Save),
                    MenuItem::action("Close Tab", CloseTab),
                    MenuItem::separator(),
                    MenuItem::action("Search Files and Text", FocusSearch),
                    MenuItem::action("Go to Definition", GoToSymbol),
                    MenuItem::action("Find Usages", FindUsages),
                    MenuItem::action("Next Tab", NextTab),
                    MenuItem::separator(),
                    MenuItem::action("Terminal", ToggleTerminal),
                ],
            },
            gpui_kit::Menu {
                name: "Edit".into(),
                disabled: false,
                items: vec![
                    MenuItem::os_action("Undo", EditUndo, OsAction::Undo),
                    MenuItem::os_action("Redo", EditRedo, OsAction::Redo),
                    MenuItem::separator(),
                    MenuItem::os_action("Cut", EditCut, OsAction::Cut),
                    MenuItem::os_action("Copy", EditCopy, OsAction::Copy),
                    MenuItem::os_action("Paste", EditPaste, OsAction::Paste),
                    MenuItem::os_action("Select All", EditSelectAll, OsAction::SelectAll),
                ],
            },
            gpui_kit::Menu {
                name: "View".into(),
                disabled: false,
                items: vec![
                    MenuItem::action("Zoom In", ZoomInterfaceIn),
                    MenuItem::action("Zoom Out", ZoomInterfaceOut),
                    MenuItem::action("Actual Size", ZoomInterfaceReset),
                ],
            },
            gpui_kit::Menu {
                name: "Git".into(),
                disabled: false,
                items: vec![
                    MenuItem::action("Commit…", GitCommit),
                    MenuItem::action("Push…", GitPush),
                    MenuItem::action("Update Project…", GitPull),
                ],
            },
        ]);
        // Without this the process keeps running after the last window closes (macOS habit).
        cx.on_window_closed(|cx, _window_id| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        // On macOS our title bar replaces the system one (the traffic lights stay); elsewhere
        // the system title bar is kept above it.
        let titlebar = TitlebarOptions {
            title: Some("Tandom".into()),
            appears_transparent: cfg!(target_os = "macos"),
            traffic_light_position: Some(point(px(14.), px(13.))),
        };
        // Where the window was last time, when that display is still there and it fits.
        let (display_id, window_bounds) = window_state::initial(cx);
        let options = WindowOptions {
            window_bounds: Some(window_bounds),
            display_id,
            window_min_size: Some(size(px(900.), px(560.))),
            titlebar: Some(titlebar),
            // macOS: our title bar moves and zooms the window itself (`Shell::title_region`), so
            // AppKit must not also treat it as a system title bar (a double click would then be
            // handled twice). Has no effect on other systems.
            app_owns_titlebar_drag: cfg!(target_os = "macos"),
            ..Default::default()
        };
        // gpui_kit::open_window wraps the view in the library's Root, which draws dialogs,
        // notifications and tooltips. Do not use cx.open_window directly.
        gpui_kit::open_window(options, cx, move |window, cx| {
            let shell = cx.new(|cx| Shell::new(window, cx));
            shell.update(cx, |_, cx| window_state::remember(window, cx));
            access::shows_dialogs(window);
            cx.set_global(MainShell(shell.downgrade(), window.window_handle()));
            // The window's close button: the same question as Quit when files are unsaved.
            let closing = shell.downgrade();
            window.on_window_should_close(cx, move |window, cx| {
                closing.update(cx, |shell, cx| shell.may_close(window, cx)).unwrap_or(true)
            });
            shell
        })
        .detach_and_log_err(cx);
        // Off until the saved settings are loaded (`Shell::apply_ui_settings`).
        updater::init(cx);
        #[cfg(target_os = "macos")]
        extensions::init(cx);
        diagnostics::report_last_crash(cx);
        #[cfg(target_os = "macos")]
        stalls::watch();
        // A click on a notification shows the Claude session (or Commit view) it is about.
        let clicks = notifications::init(cx);
        cx.spawn(async move |cx| {
            while let Ok(target) = clicks.recv().await {
                cx.update(|cx| {
                    cx.activate(true);
                    with_shell(cx, move |shell, window, cx| match target.place {
                        notifications::Place::Session(session) => shell.show_claude_session(&target.dir, session, window, cx),
                        notifications::Place::Commit => shell.show_ticket_commit(&target.dir, window, cx),
                    });
                });
            }
        })
        .detach();
        cx.activate(true);
    });
}
