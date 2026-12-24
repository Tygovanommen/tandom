//! The usage limits of the Claude account: two circles inside each other in the title bar, the 5
//! hours around the week. Resting the mouse on them shows a card with every limit; a click keeps
//! the card open.

use std::time::Duration;

use gpui_kit::*;

use super::{Menu, Shell};
use crate::claude_panel::{self, logic};
use crate::theme::px;
use crate::{theme, ui};

/// How long the mouse rests on the circles before the card shows, so that it does not flash by
/// when the mouse only crosses the title bar.
const CARD_DELAY: Duration = Duration::from_millis(250);

impl Shell {
    fn set_limits_hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.limits_wait = hovered.then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(CARD_DELAY).await;
                this.update(cx, |this, cx| {
                    this.limits_hover = true;
                    cx.notify();
                })
                .ok();
            })
        });
        if !hovered && self.limits_hover {
            self.limits_hover = false;
            cx.notify();
        }
    }

    /// Two empty circles until a session reported the limits; nothing without a worktree.
    pub(super) fn render_limits(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        self.active_view()?;
        let known = claude_panel::usage_limits(cx);
        let heard_at = known.as_ref().map(|(_, at)| *at);
        let limits = known.map(|(limits, _)| limits).unwrap_or_default();
        let open = self.menu == Some(Menu::Limits);
        let rest = if open { theme::switcher_bg() } else { theme::switcher_bg().opacity(0.) };
        let view = cx.entity();
        let button = ui::fade("usage-limits", rest, theme::switcher_bg())
            .aria_label("Usage limits")
            .aria_expanded(open)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(theme::tool_size())
            .rounded(theme::radius())
            .cursor_pointer()
            .child(claude_panel::limit_rings(&limits, px(18.)))
            .on_hover_change(move |hovered, _, cx| view.update(cx, |this, cx| this.set_limits_hover(hovered, cx)))
            .on_click(cx.listener(|this, _, window, cx| {
                // A second click closes the card, also while the mouse is still there.
                this.limits_wait = None;
                this.limits_hover = false;
                this.toggle_menu(Menu::Limits, window, cx);
            }));
        let card = (open || (self.limits_hover && self.menu.is_none())).then(|| {
            let updated = match heard_at {
                Some(at) => format!("Updated {}", logic::ago(claude_panel::now_unix(), at)),
                None => "Claude reports its limits with its first answer.".to_string(),
            };
            // Only an open card takes the mouse.
            let surface = if open { ui::popup().on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_menu(cx))) } else { ui::popup_surface() };
            let surface = surface
                .id("usage-limits-card")
                .test_support()
                .w(px(310.))
                .child(div().px(px(8.)).pt(px(4.)).pb(px(4.)).font_weight(FontWeight::SEMIBOLD).child("Claude usage limits"))
                .children(claude_panel::limit_rows(&limits))
                .child(div().px(px(8.)).pt(px(2.)).pb(px(4.)).text_size(theme::font_tiny()).text_color(theme::muted()).child(updated));
            // The same id for both, so that a click on the circles does not play the entrance again.
            deferred(div().absolute().top(px(32.)).right_0().child(ui::pop_in("usage-limits-pop", div().child(surface)))).with_priority(1)
        });
        Some(div().relative().flex_none().child(button).children(card))
    }
}
