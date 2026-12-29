//! The usage limits of the agent of the shown session: two circles inside each other in the title
//! bar, the 5 hours around the week, orange from 75% and red from 90%. Resting the mouse on them shows a card with every limit; a click keeps
//! the card open.

use std::time::Duration;

use gpui_kit::*;

use super::{Menu, Shell};
use tandom_core::agent::Provider;
use tandom_core::limits::{source, LimitSource};

use crate::claude_panel::{self, logic};
use crate::theme::px;
use crate::{notifications, theme, ui};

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

    /// Warns once when a usage limit of an agent is almost reached, whichever session is shown. The
    /// card stays until closed, and also waits in the window after the desktop notification, as
    /// "Claude finished" may take that one's place.
    pub(super) fn warn_about_limits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // What was warned about before is in the saved state.
        if !self.loaded {
            return;
        }
        let now = claude_panel::now_unix();
        let before = self.state.limits_warned.clone();
        for &provider in Provider::ALL.iter() {
            let known = claude_panel::usage_limits(provider, cx).windows;
            if known.is_empty() {
                continue;
            }
            let limits = logic::limits_to_warn(&known, self.state.limits_warned.entry(provider).or_default(), now);
            let Some((title, body)) = logic::limit_warning(provider.name(), &limits, now) else {
                continue;
            };
            if self.state.ui.notify_in_app {
                self.push_sticky_card(None, title.clone(), &body, None, cx);
            }
            if self.state.ui.notify_native && (!window.is_window_active() || !self.state.ui.notify_in_app) {
                let notice = notifications::Notice {
                    badge: None,
                    title: title.into(),
                    body: body.into(),
                    target: notifications::Target { dir: Default::default(), place: notifications::Place::Window },
                    sticky: true,
                };
                let display = window.display(cx).map(|display| display.id());
                notifications::show(notice, display, cx);
            }
        }
        if self.state.limits_warned != before {
            self.save_state(cx);
        }
    }

    /// Two empty circles until the limits are known; nothing without a worktree.
    pub(super) fn render_limits(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let provider = self.active_view()?.claude.read(cx).active_provider().unwrap_or_default();
        if claude_panel::limits_due(provider, cx) {
            cx.defer(move |cx| claude_panel::ask_limits(provider, cx));
        }
        let known = claude_panel::usage_limits(provider, cx);
        let limits = known.windows;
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
            let name = provider.name();
            let updated = match (source(provider), known.heard_at, known.error) {
                (LimitSource::Never(why), ..) => why.to_string(),
                (_, Some(_), None) if limits.is_empty() => format!("{name} reports no usage limits for this account."),
                (_, Some(at), _) => format!("Updated {}", logic::ago(claude_panel::now_unix(), at)),
                (LimitSource::Sessions, None, _) => format!("{name} reports its limits with its first answer."),
                (_, None, Some(error)) if !known.asking => error,
                (_, None, _) => format!("Asking {name} for its limits…"),
            };
            // Only an open card takes the mouse.
            let surface = if open { ui::popup().on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_menu(cx))) } else { ui::popup_surface() };
            let surface = surface
                .id("usage-limits-card")
                .test_support()
                .w(px(310.))
                .child(div().px(px(8.)).pt(px(4.)).pb(px(4.)).font_weight(FontWeight::SEMIBOLD).child(format!("{name} usage limits")))
                .children(claude_panel::limit_rows(&limits))
                .child(div().px(px(8.)).pt(px(2.)).pb(px(4.)).text_size(theme::font_tiny()).text_color(theme::muted()).child(updated));
            // The same id for both, so that a click on the circles does not play the entrance again.
            deferred(div().absolute().top(px(32.)).right_0().child(ui::pop_in("usage-limits-pop", div().child(surface)))).with_priority(1)
        });
        Some(div().relative().flex_none().child(button).children(card))
    }
}
