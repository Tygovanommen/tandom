//! A window with only the Claude panel, for building and checking the panel without the shell.
//!
//! ```sh
//! WS_CLAUDE_CLI=scripts/fake-claude.sh WS_DEMO_DIR=/tmp/claude-demo/LOGIN-42 \
//!   GPUI_KIT_DRIVER=socket:/tmp/claude-demo.sock target/debug/claude_demo
//! ```
//!
//! Environment:
//! - `WS_DEMO_DIR`: the ticket folder (default: the current folder). Its sub-folders `backend`
//!   and `frontend`, when they exist, are the repos.
//! - `WS_CLAUDE_CLI`: read by the panel itself: the CLI to run instead of `claude`.
//! - `WS_CODEX_CLI`: the same for `codex` (Codex sessions; pick a Codex model in the picker).
//! - `WS_DEMO_RESTORE`: saved sessions as `id=title;id=title` (shown as restored tabs).
//! - `WS_DEMO_RESOLVED`: the model id the restored sessions remember for "Default".
//! - `WS_DEMO_REDUCE_MOTION=1`: turns animations off (`cx.set_reduce_motion(true)`), as the setting does.
//! - `WS_DEMO_ATTACH`: paths separated by `:` for the "attach" test button.
//! - `WS_DEMO_ACCENT`: the accent colour as RRGGBB (default e2a53a).
//! - `WS_DEMO_API_KEY_CONNECTION=1`: start with "API key from environment" chosen.
//!
//! Every event the panel emits is printed on stderr as a line starting with `EVENT`. The strip
//! under the panel has test buttons that stand in for the shell and the operating system.

#[path = "../access.rs"]
#[allow(dead_code)]
mod access;
#[path = "../assets.rs"]
#[allow(dead_code)]
mod assets;
#[path = "../claude_contract.rs"]
#[allow(dead_code)]
mod claude_contract;
#[path = "../collapse.rs"]
#[allow(dead_code)]
mod collapse;
// The panel's API for the shell (and its re-exports) is mostly unused here.
#[path = "../claude_panel.rs"]
#[allow(dead_code, unused_imports)]
mod claude_panel;
#[cfg(target_os = "macos")]
#[path = "../dictation.rs"]
#[allow(dead_code)]
mod dictation;
#[path = "../image_view.rs"]
#[allow(dead_code)]
mod image_view;
#[path = "../mermaid.rs"]
#[allow(dead_code)]
mod mermaid;
#[path = "../file_menu.rs"]
#[allow(dead_code)]
mod file_menu;
#[path = "../file_icons.rs"]
#[allow(dead_code)]
mod file_icons;
#[path = "../theme.rs"]
mod theme;
#[path = "../ui.rs"]
#[allow(dead_code)]
mod ui;
#[path = "../toast.rs"]
#[allow(dead_code)]
mod toast;

use std::path::PathBuf;

use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex, v_flex, Sizable as _,
};
use gpui_kit::*;
use tandom_core::api::{ClaudeConnection, ClaudeSettings, SessionInfo};

use claude_contract::{ClaudePanelEvent, PanelContext};
use claude_panel::ClaudePanel;
use crate::theme::px;

struct Demo {
    panel: Entity<ClaudePanel>,
    settings: ClaudeSettings,
    attach: Vec<PathBuf>,
    last_event: SharedString,
    _events: Subscription,
}

impl Demo {
    fn new(context: PanelContext, attach: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = context.settings.clone();
        let panel = cx.new(|cx| ClaudePanel::new(context, window, cx));
        let events = cx.subscribe(&panel, |this, _, event: &ClaudePanelEvent, cx| {
            // What the shell would do: save sessions and settings, refresh files.
            let line = match event {
                ClaudePanelEvent::SessionsChanged { sessions, active } => {
                    let list: Vec<String> = sessions
                        .iter()
                        .map(|s| {
                            format!(
                                "[provider={:?} id={:?} title={:?} model={:?} resolved={:?} effort={:?} permissions={:?}]",
                                s.provider, s.id, s.title, s.model, s.resolved_model, s.effort, s.permission_mode
                            )
                        })
                        .collect();
                    format!("SessionsChanged active={active:?} {}", list.join(" "))
                }
                ClaudePanelEvent::AlwaysAllow { rules, .. } => format!("AlwaysAllow {rules:?}"),
                #[cfg(target_os = "macos")]
                ClaudePanelEvent::Microphone(name) => format!("Microphone {name:?}"),
                #[cfg(target_os = "macos")]
                ClaudePanelEvent::DictationSettings => "DictationSettings".into(),
                ClaudePanelEvent::FilesTouched => "FilesTouched".to_string(),
                ClaudePanelEvent::TurnFinished { session, session_title, provider, ok, stopped, seconds, attention, tasks_running } => {
                    format!(
                        "TurnFinished session={session} provider={provider:?} ok={ok} stopped={stopped} seconds={seconds} attention={attention:?} tasks_running={tasks_running} title={session_title:?}"
                    )
                }
                ClaudePanelEvent::NeedsPermission { session, session_title, provider, summary } => {
                    format!("NeedsPermission session={session} provider={provider:?} summary={summary:?} title={session_title:?}")
                }
                ClaudePanelEvent::AsksQuestion { session, session_title, provider, question } => {
                    format!("AsksQuestion session={session} provider={provider:?} question={question:?} title={session_title:?}")
                }
                ClaudePanelEvent::OpenServer(url) => format!("OpenServer {url}"),
                ClaudePanelEvent::OpenLink(url) => format!("OpenLink {url}"),
                ClaudePanelEvent::Hide => "Hide".to_string(),
                ClaudePanelEvent::Enlarge => "enlarge".to_string(),
                ClaudePanelEvent::ShowChange(path) => format!("ShowChange {}", path.display()),
                ClaudePanelEvent::ShowCommit => "ShowCommit".to_string(),
                ClaudePanelEvent::SaveFiles => "SaveFiles".to_string(),
                ClaudePanelEvent::RunInTerminal { title, command } => format!("RunInTerminal title={title:?} {command}"),
                ClaudePanelEvent::OpenFile { path, line } => format!("OpenFile {} line={line:?}", path.display()),
            };
            eprintln!("EVENT {line}");
            this.last_event = line.chars().take(48).collect::<String>().into();
            cx.notify();
        });
        Demo { panel, settings, attach, last_event: "no event yet".into(), _events: events }
    }
}

impl Render for Demo {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.panel.read(cx).is_running();
        // what the shell's background tasks dropdown would list
        let agents = self.panel.read(cx).agent_tasks().iter().filter(|task| task.ended.is_none()).count();
        v_flex()
            .size_full()
            .bg(theme::background())
            .text_color(theme::text())
            .p(px(6.))
            .gap(px(6.))
            .child(div().flex_1().min_h_0().rounded(px(8.)).overflow_hidden().child(self.panel.clone()))
            .child(
                h_flex()
                    .flex_none()
                    .gap_1()
                    .text_size(px(11.))
                    .text_color(theme::muted())
                    .child(Button::new("demo-attach").xsmall().ghost().label("attach").on_click(cx.listener(|this, _, _, cx| {
                        let paths = this.attach.clone();
                        this.panel.update(cx, |panel, cx| panel.attach_paths(paths, cx));
                    })))
                    .child(Button::new("demo-copy-path").xsmall().ghost().label("copy path").on_click(cx.listener(
                        |this, _, _, cx| {
                            let text = this.attach.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>().join("\n");
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                        },
                    )))
                    .child(Button::new("demo-copy-image").xsmall().ghost().label("copy image").on_click(cx.listener(
                        |this, _, _, cx| {
                            // the first PNG of WS_DEMO_ATTACH, as an image on the clipboard
                            let png = this.attach.iter().find(|path| path.extension().is_some_and(|e| e == "png"));
                            if let Some(bytes) = png.and_then(|path| std::fs::read(path).ok()) {
                                cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(ImageFormat::Png, bytes)));
                            }
                        },
                    )))
                    .child(Button::new("demo-set-settings").xsmall().ghost().label("set_settings").on_click(cx.listener(
                        |this, _, _, cx| {
                            // the shell passing on a change made in another panel
                            this.settings.default_model = Some("haiku".into());
                            let settings = this.settings.clone();
                            this.panel.update(cx, |panel, cx| panel.set_settings(settings, cx));
                        },
                    )))
                    .child(div().flex_1().min_w_0().truncate().child(format!(
                        "{}{} · {}",
                        if running { "running" } else { "idle" },
                        if agents > 0 { format!(" ({agents} agents)") } else { String::new() },
                        self.last_event
                    ))),
            )
    }
}

fn main() {
    #[cfg(target_os = "macos")]
    if let Some(code) = dictation::as_process(std::env::args_os().skip(1)) {
        std::process::exit(code);
    }
    let dir = std::env::var_os("WS_DEMO_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    let repo_names: Vec<String> =
        ["backend", "frontend"].iter().filter(|name| dir.join(name).is_dir()).map(|name| name.to_string()).collect();
    let sessions: Vec<SessionInfo> = std::env::var("WS_DEMO_RESTORE")
        .unwrap_or_default()
        .split(';')
        .filter_map(|entry| entry.split_once('='))
        .map(|(id, title)| SessionInfo {
            id: Some(id.to_string()),
            title: title.to_string(),
            // what a session saved by an earlier run remembers about "Default"
            resolved_model: std::env::var("WS_DEMO_RESOLVED").ok().filter(|model| !model.is_empty()),
            ..Default::default()
        })
        .collect();
    let accent = std::env::var("WS_DEMO_ACCENT").ok().and_then(|hex| u32::from_str_radix(&hex, 16).ok()).map_or(theme::AMBER, theme::Tone::same);
    let attach: Vec<PathBuf> =
        std::env::var_os("WS_DEMO_ATTACH").map(|paths| std::env::split_paths(&paths).collect()).unwrap_or_default();
    let mut settings = ClaudeSettings::default();
    if std::env::var_os("WS_DEMO_API_KEY_CONNECTION").is_some() {
        settings.connection = ClaudeConnection::ApiKeyEnv;
    }
    let context = PanelContext {
        add_dirs: repo_names.iter().map(|name| dir.join(name)).collect(),
        repo_names,
        ticket_name: "demo".to_string(),
        ticket_dir: dir,
        accent,
        active_session: (!sessions.is_empty()).then_some(0),
        sessions,
        settings,
        project_instructions: String::new(),
        workspace_key: String::new(),
        chat: false,
        projects_dir: Default::default(),
    };

    gpui_kit::application().with_assets(assets::AppAssets).run(move |cx: &mut App| {
        gpui_kit::init(cx);
        theme::apply(cx);
        access::bind_keys(cx);
        if std::env::var_os("WS_DEMO_REDUCE_MOTION").is_some() {
            cx.set_reduce_motion(true);
        }
        cx.on_window_closed(|cx, _window_id| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(392.), px(760.)), cx))),
            titlebar: Some(TitlebarOptions { title: Some("Claude demo".into()), ..Default::default() }),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, move |window, cx| {
            access::shows_dialogs(window);
            cx.new(|cx| Demo::new(context, attach, window, cx))
        })
            .detach_and_log_err(cx);
        cx.activate(true);
    });
}
