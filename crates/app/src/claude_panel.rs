//! PLACEHOLDER for the Claude panel. The real panel is built by the "ui-claude" agent against
//! `claude_contract.rs` and replaces this file at merge. Nothing of the shell lives here.

use gpui_kit::*;
use ws_core::api::ClaudeSettings;

use crate::claude_contract::{ClaudePanelEvent, PanelContext};
use crate::theme;

pub struct ClaudePanel {
    context: PanelContext,
}

impl ClaudePanel {
    pub fn new(context: PanelContext, _window: &mut Window, _cx: &mut Context<Self>) -> Self {
        ClaudePanel { context }
    }

    pub fn set_settings(&mut self, settings: ClaudeSettings, cx: &mut Context<Self>) {
        self.context.settings = settings;
        cx.notify();
    }

    pub fn is_running(&self) -> bool {
        false
    }
}

impl EventEmitter<ClaudePanelEvent> for ClaudePanel {}

impl Render for ClaudePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let folder = self.context.ticket_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .h(theme::TAB_BAR_HEIGHT)
                    .flex()
                    .flex_none()
                    .items_center()
                    .px(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Claude"),
            )
            .child(
                div()
                    .id("claude-placeholder")
                    .test_support()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(4.))
                    .text_color(theme::muted())
                    // Test hook: a click stands in for "Claude finished a turn that used tools".
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ClaudePanelEvent::FilesTouched)))
                    .child("Claude panel")
                    .child(div().text_size(theme::FONT_SMALL).child(format!("{folder} · {}", self.context.repo_names.join(", ")))),
            )
    }
}
