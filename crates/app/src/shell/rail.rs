//! The workspace rail: one coloured badge per workspace, a placeholder for adding one, and the
//! settings gear at the bottom.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::title_bar::workspace_badge;
use super::Shell;
use crate::theme::{self, WorkspaceAccent};
use crate::{assets, ui};

impl Shell {
    pub(super) fn render_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.active_workspace().map(|(ix, _)| ix);
        let badges = self.workspaces.iter().enumerate().map(|(ix, ws)| {
            let accent = WorkspaceAccent::for_index(ix);
            let is_active = active == Some(ix);
            // 38 px slot: the badge plus room for the ring around the active one.
            ui::clickable(ui::eid("rail-workspace", ix))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(38.))
                .rounded(px(11.))
                .cursor_pointer()
                .when(is_active, |slot| slot.border(px(1.5)).border_color(accent.color()))
                .child(workspace_badge(&ws.name, accent).when(!is_active, |b| b.hover(|s| s.opacity(0.85))))
                .on_click(cx.listener(move |this, _, window, cx| this.switch_workspace(ix, window, cx)))
        });
        div()
            .id("rail")
            .w(theme::RAIL_WIDTH)
            .h_full()
            .flex()
            .flex_none()
            .flex_col()
            .items_center()
            .gap(px(2.))
            .pt(px(3.))
            .child(div().id("rail-workspaces").flex().flex_col().items_center().gap(px(2.)).flex_shrink(1.).min_h_0().overflow_y_scroll().children(badges))
            .child(
                // Adding a workspace is not built yet (not in this round).
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(32.))
                    .mt(px(3.))
                    .rounded(px(9.))
                    .border_1()
                    .border_dashed()
                    .border_color(theme::border_popover())
                    .text_color(theme::muted())
                    .text_size(px(16.))
                    .opacity(0.6)
                    .child("+"),
            )
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(32.))
                    .mb(px(6.))
                    .opacity(0.6)
                    .child(ui::glyph(assets::ICON_GEAR, theme::ICON_SIZE, theme::muted())),
            )
    }
}
