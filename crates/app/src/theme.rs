//! Design tokens. Every view takes its colours, sizes and fonts from here.
//!
//! Two ways to use them:
//! - `theme::apply(cx)` (called once in `main`) pushes the colours into the gpui-kit `Theme`
//!   global, so library components (buttons, inputs, tabs, tree rows, dialogs, editor) follow.
//! - Our own `div()`s use the helpers directly: `.bg(theme::panel())`, `.text_color(theme::muted())`.

use std::sync::Arc;

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{px, rgb, App, Hsla, Pixels};

// Colours (dark). 0xRRGGBB.
pub const BACKGROUND: u32 = 0x14161a;
pub const PANEL: u32 = 0x1e2127;
pub const RAISED: u32 = 0x262a32;
pub const SELECTED: u32 = 0x2b3140;
pub const BORDER: u32 = 0x2c313a;
pub const TEXT: u32 = 0xe7e9ee;
pub const MUTED: u32 = 0x9aa3b2;
pub const ACCENT: u32 = 0x7aa7ff;
pub const GREEN: u32 = 0x5fd38d;
pub const ORANGE: u32 = 0xf0a45d;

// Sizes.
pub const RADIUS: Pixels = px(6.);
pub const FONT_SIZE: Pixels = px(14.);
pub const MONO_FONT_SIZE: Pixels = px(13.);
pub const BAR_HEIGHT: Pixels = px(40.);

fn hsla(hex: u32) -> Hsla {
    rgb(hex).into()
}

pub fn background() -> Hsla {
    hsla(BACKGROUND)
}
pub fn panel() -> Hsla {
    hsla(PANEL)
}
pub fn raised() -> Hsla {
    hsla(RAISED)
}
pub fn selected() -> Hsla {
    hsla(SELECTED)
}
pub fn border() -> Hsla {
    hsla(BORDER)
}
pub fn text() -> Hsla {
    hsla(TEXT)
}
pub fn muted() -> Hsla {
    hsla(MUTED)
}
pub fn accent() -> Hsla {
    hsla(ACCENT)
}
pub fn green() -> Hsla {
    hsla(GREEN)
}
pub fn orange() -> Hsla {
    hsla(ORANGE)
}

/// Switches the library to dark mode and overrides its colours with ours.
/// Call after `gpui_kit::init(cx)`.
///
/// Naming trap: in the library `muted` and `accent` are BACKGROUND colours (shadcn naming):
/// `muted` = subdued surface, `accent` = hover surface. Our MUTED is `muted_foreground` and our
/// ACCENT is `primary`.
pub fn apply(cx: &mut App) {
    // Loads the library's default dark theme (replaces all colours)...
    Theme::change(ThemeMode::Dark, None, cx);
    // ...so our overrides go in a second step.
    Theme::update(cx, |t| {
        t.radius = RADIUS;
        t.font_size = FONT_SIZE;
        t.mono_font_size = MONO_FONT_SIZE;

        t.background = background();
        t.foreground = text();
        t.border = border();
        t.input = border(); // border colour of inputs
        t.ring = accent(); // focus ring
        t.caret = accent();
        t.selection = accent().opacity(0.3);
        t.muted = raised();
        t.muted_foreground = muted();
        t.accent = selected(); // hover background of ghost buttons, menu items
        t.accent_foreground = text();

        t.primary = accent();
        t.primary_hover = accent().opacity(0.9);
        t.primary_active = accent().opacity(0.8);
        t.primary_foreground = background();
        t.secondary = raised();
        t.secondary_hover = selected();
        t.secondary_active = selected();
        t.secondary_foreground = text();
        t.link = accent();
        // Buttons have their own colour slots; they do not follow primary/secondary.
        t.button = raised();
        t.button_hover = selected();
        t.button_active = selected();
        t.button_foreground = text();
        t.button_primary = accent();
        t.button_primary_hover = accent().opacity(0.9);
        t.button_primary_active = accent().opacity(0.8);
        t.button_primary_foreground = background();
        t.button_secondary = raised();
        t.button_secondary_hover = selected();
        t.button_secondary_active = selected();
        t.button_secondary_foreground = text();
        t.success = green();
        t.warning = orange();

        t.popover = raised(); // dialogs, menus, tooltips
        t.popover_foreground = text();

        t.sidebar = panel();
        t.sidebar_foreground = text();
        t.sidebar_border = border();
        t.sidebar_accent = selected();
        t.sidebar_accent_foreground = text();
        t.sidebar_primary = accent();
        t.title_bar = panel();
        t.title_bar_border = border();
        t.status_bar = panel();
        t.status_bar_border = border();

        t.colors.list = panel(); // `t.list` alone is the list settings struct
        t.list_hover = raised();
        t.list_active = selected();
        t.list_active_border = accent();

        t.tab_bar = panel();
        t.tab = panel();
        t.tab_foreground = muted();
        t.tab_active = background();
        t.tab_active_foreground = text();

        t.scrollbar = Hsla::transparent_black();
        t.scrollbar_thumb = muted().opacity(0.35);
        t.scrollbar_thumb_hover = muted().opacity(0.6);

        // The code editor takes its background, line numbers and syntax colours from here.
        let mut highlight = (*t.highlight_theme).clone();
        highlight.style.editor_background = Some(background());
        highlight.style.editor_foreground = Some(text());
        highlight.style.editor_line_number = Some(muted().opacity(0.6));
        highlight.style.editor_active_line_number = Some(text());
        highlight.style.editor_active_line = Some(panel());
        t.highlight_theme = Arc::new(highlight);
    });
}
