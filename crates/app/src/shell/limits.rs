//! The usage limits of the Claude account: two circles in the title bar, for the 5 hours and the
//! week, with every limit in the menu under them.

use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Menu, Shell};
use crate::claude_panel::{self, logic};
use crate::theme::px;
use crate::{assets, theme, ui};

impl Shell {
    /// Two empty circles until a session reported the limits; nothing without a worktree.
    pub(super) fn render_limits(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        self.active_view()?;
        let known = claude_panel::usage_limits(cx);
        let heard_at = known.as_ref().map(|(_, at)| *at);
        let limits = known.map(|(limits, _)| limits).unwrap_or_default();
        // The week's circle shows the fullest one: a model can have a weekly limit of its own.
        let used = |prefix: &str| limits.iter().filter(|w| w.kind.starts_with(prefix)).filter_map(|w| w.utilization).reduce(f64::max);
        let rings = [("limit-5h", "5h", used("five_hour")), ("limit-7d", "7d", used("seven_day"))];
        let open = self.menu == Some(Menu::Limits);
        let tip = limits
            .iter()
            .filter_map(|w| Some(format!("{}: {} used", logic::limit_label(&w.kind), logic::percent(w.utilization?))))
            .collect::<Vec<_>>()
            .join("\n");
        let tip = if tip.is_empty() { "Claude limits: known after Claude's first answer".to_string() } else { tip };
        let rest = if open { theme::switcher_bg() } else { theme::switcher_bg().opacity(0.) };
        let button = ui::fade("usage-limits", rest, theme::switcher_bg())
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .h(px(28.))
            .px(px(8.))
            .rounded(theme::radius())
            .cursor_pointer()
            .text_size(theme::font_small())
            .text_color(theme::muted())
            .when(!open, |b| b.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)))
            .child(ui::glyph(assets::ICON_CLAUDE, px(13.), theme::hsla(claude_panel::CLAUDE_MARK)))
            .children(rings.into_iter().map(|(id, label, used)| {
                div().flex().flex_none().items_center().gap(px(5.)).child(ui::gauge(id, used.unwrap_or(0.), px(16.))).child(label)
            }))
            .on_click(cx.listener(|this, _, window, cx| this.toggle_menu(Menu::Limits, window, cx)));
        let menu = open.then(|| {
            let title = div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(8.))
                .pt(px(4.))
                .pb(px(8.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(ui::glyph(assets::ICON_CLAUDE, px(14.), theme::hsla(claude_panel::CLAUDE_MARK)))
                .child("Claude");
            let updated = match heard_at {
                Some(at) => format!("Updated {}", logic::ago(claude_panel::now_unix(), at)),
                None => "Claude reports its limits with its first answer.".to_string(),
            };
            let surface = ui::popup()
                .w(px(290.))
                .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_menu(cx)))
                .child(title)
                .children(claude_panel::limit_rows(&limits))
                .child(div().px(px(8.)).pb(px(4.)).text_size(theme::font_tiny()).text_color(theme::muted()).child(updated));
            deferred(div().absolute().top(px(32.)).right_0().child(surface)).with_priority(1)
        });
        Some(div().relative().flex_none().child(button).children(menu))
    }
}
