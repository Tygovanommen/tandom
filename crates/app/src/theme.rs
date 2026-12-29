//! Design tokens. Every view takes its colours, sizes and fonts from here;
//! no raw hex in views.
//!
//! Two ways to use them:
//! - `theme::apply(cx)` (called once in `main`) pushes the colours into the gpui-kit `Theme`
//!   global, so library components (buttons, inputs, dialogs, scrollbars, editor) follow.
//! - Our own `div()`s use the helpers directly: `.bg(theme::panel())`, `.text_color(theme::muted())`.

// A token set: not every view uses every token.
#![allow(dead_code)]

use std::borrow::Cow;
use std::sync::Arc;

use gpui_kit::component::scroll::ScrollbarMode;
use gpui_kit::component::{Theme, ThemeMode, ThemeRegistry};
use std::sync::atomic::{AtomicU32, Ordering};

use gpui_kit::{rgb, App, Hsla, Pixels, Window};

// Colours (dark). 0xRRGGBB.
pub const GROUND: u32 = 0x131416;
pub const PANEL: u32 = 0x1e1f22;
pub const RAISED: u32 = 0x2b2d30;
pub const HOVER: u32 = 0x26282c;
/// Selected rows on a panel: neutral, so that the workspace accent stays the only colour with a meaning.
pub const SELECTED: u32 = 0x33363b;
/// The same on a raised surface (menus, popovers, segmented switches).
pub const SELECTED_RAISED: u32 = 0x3b3e44;
/// Selected text, in editors, inputs and the terminal.
pub const TEXT_SELECTION: u32 = 0x2e436e;
pub const BORDER: u32 = 0x2b2d30;
pub const BORDER_INPUT: u32 = 0x393b40;
pub const BORDER_POPOVER: u32 = 0x43454a;
pub const TEXT: u32 = 0xdfe1e5;
pub const TEXT_SOFT: u32 = 0xb4b8bf;
pub const MUTED: u32 = 0x9da2ab;
pub const INPUT_BG: u32 = 0x17181a;
pub const SWITCHER_BG: u32 = 0x1f2023;
pub const GREEN: u32 = 0x57a55a;
pub const GREEN_TEXT: u32 = 0x73bd79;
pub const AMBER: u32 = 0xe2a53a;
pub const AMBER_TEXT: u32 = 0xf0b95a;
pub const ON_ACCENT: u32 = 0x1a1305;
pub const RED_TEXT: u32 = 0xf08a80;
pub const RED: u32 = 0xd9695f;
/// A usage limit that is nearly used up, and one that is (almost) gone. Further apart than the
/// amber and red of texts: in the small circles of the title bar they have to differ at a glance.
pub const LIMIT_ORANGE: u32 = 0xf28c38;
pub const LIMIT_RED: u32 = 0xf2554a;
pub const WHITE: u32 = 0xffffff;
pub const SCROLL_THUMB: u32 = 0x43454a;
pub const SCROLL_THUMB_HOVER: u32 = 0x55585e;
pub const CODE_PLAIN: u32 = 0xbcbec4;
pub const LINE_NUMBER: u32 = 0x868a92;

// Kept for code written against the first version of this file.
pub const BACKGROUND: u32 = GROUND;
pub const ACCENT: u32 = AMBER;
pub const ORANGE: u32 = AMBER_TEXT;

// Sizes. Functions, not constants: they follow the interface zoom (see [`px`]).
pub fn radius() -> Pixels { px(6.) }
pub fn radius_panel() -> Pixels { px(8.) }
pub fn radius_row() -> Pixels { px(5.) }
pub fn gap() -> Pixels { px(6.) }
pub fn font_size() -> Pixels { px(13.) }
pub fn font_small() -> Pixels { px(12.) }
pub fn font_tiny() -> Pixels { px(11.) }
pub fn mono_font_size() -> Pixels { px(13.) }
pub fn title_bar_height() -> Pixels { px(40.) }
pub fn tab_bar_height() -> Pixels { px(40.) }
pub fn tab_height() -> Pixels { px(26.) }
pub fn row_height() -> Pixels { px(26.) }
/// Rows of the file tree and the search results (round 2: tighter than list rows elsewhere).
pub fn tree_row_height() -> Pixels { px(25.) }
pub fn tree_indent() -> Pixels { px(16.) }
/// The least room a branch name needs next to a repo name; with less it is not shown.
pub fn branch_min_width() -> Pixels { px(44.) }
pub fn icon_size() -> Pixels { px(16.) }
/// The glyph of an icon button in a bar, and the button around it.
pub fn tool_icon() -> Pixels { px(15.) }
pub fn tool_size() -> Pixels { px(28.) }
pub fn chevron_size() -> Pixels { px(10.) }
pub fn rail_width() -> Pixels { px(34.) }
pub fn rail_badge() -> Pixels { px(24.) }
pub fn rail_gap() -> Pixels { px(10.) }
pub fn bar_height() -> Pixels { title_bar_height() }
/// Room for the traffic lights on macOS.
#[cfg(target_os = "macos")]
pub fn title_bar_left() -> Pixels { px(94.) }
#[cfg(not(target_os = "macos"))]
pub fn title_bar_left() -> Pixels { px(10.) }

/// The interface zoom as a factor (1.0 = 100%), as f32 bits. Read while rendering, from any view,
/// so it is a plain static rather than a GPUI global; set with [`set_ui_zoom`].
static ZOOM: AtomicU32 = AtomicU32::new(0x3f80_0000); // 1.0

/// The interface zoom as a factor (1.0 = 100%).
pub fn zoom() -> f32 {
    f32::from_bits(ZOOM.load(Ordering::Relaxed))
}

/// `value` logical pixels at the interface zoom. Every view of the app sizes with this `px`
/// (`use crate::theme::px;` shadows GPUI's), so the whole interface grows and shrinks together.
/// Values that are already zoomed (measured bounds, scroll offsets) or that must not zoom (window
/// positions) go through [`raw_px`].
pub fn px(value: f32) -> Pixels {
    gpui_kit::px(value * zoom())
}

/// GPUI's own `px`: not zoomed.
pub fn raw_px(value: f32) -> Pixels {
    gpui_kit::px(value)
}

/// The rem size of the library components (buttons, inputs, menus, dialogs size in rems).
/// GPUI keeps it per window, so each window's root view calls this when it renders.
pub fn apply_rem_size(window: &mut Window) {
    let rem = px(16.);
    if window.rem_size() != rem {
        window.set_rem_size(rem);
    }
}

/// Sets the interface zoom (in percent) and the code editor's font size, live.
pub fn set_ui_zoom(percent: f32, editor_font_size: f32, cx: &mut App) {
    let factor = percent / 100.;
    let changed = (factor - zoom()).abs() > f32::EPSILON;
    if changed {
        ZOOM.store(factor.to_bits(), Ordering::Relaxed);
        Theme::update(cx, |t| {
            t.radius = radius();
            t.radius_lg = radius_panel();
            t.font_size = font_size();
        });
    }
    set_editor_font_size(editor_font_size, cx);
    if changed {
        cx.refresh_windows();
    }
}

pub const UI_FONT: &str = "Inter";
pub const MONO_FONT: &str = "JetBrains Mono";

pub fn hsla(hex: u32) -> Hsla {
    rgb(hex).into()
}

pub fn ground() -> Hsla {
    hsla(GROUND)
}
pub fn background() -> Hsla {
    hsla(GROUND)
}
pub fn panel() -> Hsla {
    hsla(PANEL)
}
pub fn raised() -> Hsla {
    hsla(RAISED)
}
pub fn hover() -> Hsla {
    hsla(HOVER)
}
pub fn selected() -> Hsla {
    hsla(SELECTED)
}
/// A button that deletes something.
pub fn danger_bg() -> Hsla {
    hsla(0x4a2a28)
}

/// What was searched for, marked in a line of text.
pub fn match_bg() -> Hsla {
    hsla(0x54452a)
}

pub fn match_text() -> Hsla {
    hsla(0xffe2ae)
}

pub fn selected_raised() -> Hsla {
    hsla(SELECTED_RAISED)
}
pub fn text_selection() -> Hsla {
    hsla(TEXT_SELECTION)
}
pub fn border() -> Hsla {
    hsla(BORDER)
}
pub fn border_input() -> Hsla {
    hsla(BORDER_INPUT)
}
pub fn border_popover() -> Hsla {
    hsla(BORDER_POPOVER)
}
/// The ring around the control the keyboard is on.
pub fn focus_ring() -> Hsla {
    hsla(0x8dbdff)
}
pub fn text() -> Hsla {
    hsla(TEXT)
}
// With "Increase contrast" in the system's settings the two quieter kinds of text move up.
pub fn text_soft() -> Hsla {
    hsla(if crate::access::more_contrast() { TEXT } else { TEXT_SOFT })
}
pub fn muted() -> Hsla {
    hsla(if crate::access::more_contrast() { TEXT_SOFT } else { MUTED })
}
pub fn input_bg() -> Hsla {
    hsla(INPUT_BG)
}
pub fn switcher_bg() -> Hsla {
    hsla(SWITCHER_BG)
}
/// The default accent (amber). Views that belong to a workspace use its [`WorkspaceAccent`].
pub fn accent() -> Hsla {
    hsla(AMBER)
}
pub fn on_accent() -> Hsla {
    hsla(ON_ACCENT)
}
/// The green of a "clean" dot.
pub fn green() -> Hsla {
    hsla(GREEN)
}
/// Green text: added and untracked files.
pub fn green_text() -> Hsla {
    hsla(GREEN_TEXT)
}
/// Amber text: modified files, "N changed".
pub fn orange() -> Hsla {
    hsla(AMBER_TEXT)
}
pub fn amber_text() -> Hsla {
    hsla(AMBER_TEXT)
}
pub fn red_text() -> Hsla {
    hsla(RED_TEXT)
}
pub fn limit_orange() -> Hsla {
    hsla(LIMIT_ORANGE)
}
pub fn limit_red() -> Hsla {
    hsla(LIMIT_RED)
}
pub fn white() -> Hsla {
    hsla(WHITE)
}
pub fn red() -> Hsla {
    hsla(RED)
}
/// Blue text: modified files in a commit (as PhpStorm's changes lists).
pub fn blue_text() -> Hsla {
    hsla(BLUE_TEXT)
}
/// Violet text: remote branches in the Git Log.
pub fn violet_text() -> Hsla {
    hsla(VIOLET_TEXT)
}

pub const BLUE_TEXT: u32 = 0x6ea6f0;
pub const VIOLET_TEXT: u32 = 0xb9a5f5;

/// The lane colours of the Git Log's commit graph, in turn.
pub const GRAPH: [u32; 8] = [0x5c9df5, 0xe2a53a, 0x73bd79, 0xc77dbb, 0x2aacb8, 0xf08a80, 0xb9a5f5, 0xcf8e6d];

/// The colour of graph lane number `n`.
pub fn graph_color(n: usize) -> Hsla {
    hsla(GRAPH[n % GRAPH.len()])
}

/// `color` with its lightness multiplied by `factor` (hover on filled buttons: 1.18).
pub fn brighten(color: Hsla, factor: f32) -> Hsla {
    Hsla { l: (color.l * factor).clamp(0., 1.), ..color }
}

/// The colour that marks one workspace: its rail badge, tab underlines and primary buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkspaceAccent {
    /// What the picker calls it, and how a picked one is saved ([`WorkspaceAccent::saved`]).
    pub name: &'static str,
    /// Underlines, rings, primary buttons. 0xRRGGBB.
    pub color: u32,
    pub badge_bg: u32,
    pub badge_fg: u32,
}

/// The name of every [`WorkspaceAccent::custom`].
const CUSTOM: &str = "Custom";

/// `color` as "#rrggbb".
pub fn hex(color: u32) -> String {
    format!("#{color:06x}")
}

/// Reads "#rrggbb", also without the "#".
pub fn parse_hex(text: &str) -> Option<u32> {
    let text = text.trim();
    let digits = text.strip_prefix('#').unwrap_or(text);
    let valid = digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit());
    valid.then(|| u32::from_str_radix(digits, 16).ok()).flatten()
}

fn channels(color: u32) -> [f32; 3] {
    [16, 8, 0].map(|shift| ((color >> shift) & 0xff) as f32 / 255.)
}

/// `color` with `part` (0 to 1) of `other` in it.
fn mix(color: u32, other: u32, part: f32) -> u32 {
    let (from, to) = (channels(color), channels(other));
    (0..3).fold(0, |mixed, ix| mixed << 8 | ((from[ix] + (to[ix] - from[ix]) * part.min(1.)) * 255.).round() as u32)
}

/// How well two colours can be told apart, from 1 to 21 (the contrast ratio of WCAG).
fn contrast(a: u32, b: u32) -> f32 {
    let luminance = |color: u32| {
        let [r, g, b] = channels(color).map(|c| if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// The colours a workspace can have without making one.
pub const ACCENTS: &[WorkspaceAccent] = &[
    WorkspaceAccent { name: "Amber", color: AMBER, badge_bg: AMBER, badge_fg: ON_ACCENT },
    WorkspaceAccent { name: "Violet", color: 0xb9a5f5, badge_bg: 0x2a2440, badge_fg: 0xb9a5f5 },
    WorkspaceAccent { name: "Teal", color: 0x6fd0bd, badge_bg: 0x17302d, badge_fg: 0x6fd0bd },
    WorkspaceAccent { name: "Blue", color: 0x8dbdff, badge_bg: 0x1f3350, badge_fg: 0x8dbdff },
    WorkspaceAccent { name: "Rose", color: 0xf29bb0, badge_bg: 0x3d1f29, badge_fg: 0xf29bb0 },
];

impl WorkspaceAccent {
    /// The accent of the workspace at `index` in the rail; the palette repeats.
    pub fn for_index(index: usize) -> WorkspaceAccent {
        ACCENTS[index % ACCENTS.len()]
    }
    /// The accent that was saved as `name`: one of [`ACCENTS`], or a hex code for a colour of the
    /// user's own. `None` for one that does not exist.
    pub fn named(name: &str) -> Option<WorkspaceAccent> {
        ACCENTS.iter().copied().find(|accent| accent.name == name).or_else(|| parse_hex(name).map(WorkspaceAccent::custom))
    }
    /// A colour of the user's own. The badge has exactly that colour; lines and buttons a lighter
    /// one when it would be hard to see on a panel, or under the dark text of a button.
    pub fn custom(color: u32) -> WorkspaceAccent {
        let badge_fg = if contrast(color, ON_ACCENT) >= contrast(color, WHITE) { ON_ACCENT } else { WHITE };
        let mut line = color;
        let mut white = 0.;
        while contrast(line, PANEL) < 4.5 {
            white += 0.02;
            line = mix(color, 0xffffff, white);
        }
        WorkspaceAccent { name: CUSTOM, color: line, badge_bg: color, badge_fg }
    }
    pub fn is_custom(&self) -> bool {
        self.name == CUSTOM
    }
    /// The colour as it was picked, 0xRRGGBB.
    pub fn picked(&self) -> u32 {
        if self.is_custom() { self.badge_bg } else { self.color }
    }
    /// How it is saved; [`WorkspaceAccent::named`] reads it back.
    pub fn saved(&self) -> String {
        if self.is_custom() { hex(self.badge_bg) } else { self.name.to_string() }
    }
    pub fn color(&self) -> Hsla {
        hsla(self.color)
    }
    pub fn badge_bg(&self) -> Hsla {
        hsla(self.badge_bg)
    }
    pub fn badge_fg(&self) -> Hsla {
        hsla(self.badge_fg)
    }
}

impl Default for WorkspaceAccent {
    fn default() -> Self {
        ACCENTS[0]
    }
}

/// Inter and JetBrains Mono, bundled so the app looks the same on every machine
/// (licences next to the files in `assets/fonts/`).
const FONTS: &[&[u8]] = &[
    include_bytes!("../assets/fonts/Inter-Regular.otf"),
    include_bytes!("../assets/fonts/Inter-Medium.otf"),
    include_bytes!("../assets/fonts/Inter-SemiBold.otf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Italic.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Bold.ttf"),
];

/// Editor syntax colours. `ThemeStyle` can only be built from JSON, so the colours are
/// registered as a (colourless) library theme and its highlight part is taken from there.
const SYNTAX_THEME_NAME: &str = "Workspaces Dark";
const SYNTAX_THEME: &str = r##"{
  "name": "Workspaces",
  "themes": [{
    "name": "Workspaces Dark",
    "mode": "dark",
    "highlight": {
      "syntax": {
        "keyword": {"color": "#cf8e6d"},
        "boolean": {"color": "#cf8e6d"},
        "constant": {"color": "#c77dbb"},
        "function": {"color": "#56a8f5"},
        "constructor": {"color": "#bcbec4"},
        "string": {"color": "#6aab73"},
        "string.escape": {"color": "#cf8e6d"},
        "string.regex": {"color": "#6aab73"},
        "string.special": {"color": "#6aab73"},
        "string.special.symbol": {"color": "#6aab73"},
        "number": {"color": "#2aacb8"},
        "variable": {"color": "#c77dbb"},
        "variable.special": {"color": "#cf8e6d"},
        "property": {"color": "#c77dbb"},
        "comment": {"color": "#8b9098"},
        "comment.doc": {"color": "#8b9098"},
        "type": {"color": "#bcbec4"},
        "enum": {"color": "#bcbec4"},
        "variant": {"color": "#bcbec4"},
        "tag": {"color": "#d5b778"},
        "tag.doctype": {"color": "#d5b778"},
        "attribute": {"color": "#bcbec4"},
        "operator": {"color": "#bcbec4"},
        "punctuation": {"color": "#bcbec4"},
        "punctuation.bracket": {"color": "#bcbec4"},
        "punctuation.delimiter": {"color": "#bcbec4"},
        "punctuation.list_marker": {"color": "#cf8e6d"},
        "punctuation.special": {"color": "#cf8e6d"},
        "embedded": {"color": "#bcbec4"},
        "label": {"color": "#56a8f5"},
        "link_text": {"color": "#56a8f5"},
        "link_uri": {"color": "#56a8f5", "font_style": "underline"},
        "title": {"color": "#cf8e6d", "font_weight": 600},
        "emphasis": {"font_style": "italic"},
        "emphasis.strong": {"font_weight": 700},
        "text.literal": {"color": "#6aab73"},
        "preproc": {"color": "#cf8e6d"},
        "primary": {"color": "#bcbec4"}
      }
    }
  }]
}"##;

/// Switches the library to dark mode and overrides its colours with ours.
/// Call after `gpui_kit::init(cx)`.
///
/// Naming trap: in the library `muted` and `accent` are BACKGROUND colours (shadcn naming):
/// `muted` = subdued surface, `accent` = hover surface. Our MUTED is `muted_foreground` and our
/// ACCENT is `primary`.
pub fn apply(cx: &mut App) {
    // A font that fails to load leaves the system fallback in place.
    let _ = cx.text_system().add_fonts(FONTS.iter().map(|bytes| Cow::Borrowed(*bytes)).collect());

    let registry = ThemeRegistry::global_mut(cx);
    let _ = registry.load_themes_from_str(SYNTAX_THEME);
    let syntax = registry.themes().get(SYNTAX_THEME_NAME).and_then(|config| config.highlight.clone());

    // Loads the library's default dark theme (replaces all colours)...
    Theme::change(ThemeMode::Dark, None, cx);
    // ...so our overrides go in a second step.
    Theme::update(cx, |t| {
        t.radius = radius();
        t.radius_lg = radius_panel();
        t.font_size = font_size();
        t.mono_font_size = mono_font_size();
        t.font_family = UI_FONT.into();
        t.mono_font_family = MONO_FONT.into();
        t.scrollbar_mode = ScrollbarMode::Always;

        t.background = panel();
        t.foreground = text();
        t.border = border();
        t.input = border_input(); // border colour of inputs
        t.ring = accent(); // focus ring
        t.caret = text();
        t.selection = text_selection();
        t.muted = raised();
        t.muted_foreground = muted();
        t.accent = hover(); // hover background of ghost buttons, menu items
        t.accent_foreground = text();

        t.primary = accent();
        t.primary_hover = accent().opacity(0.9);
        t.primary_active = accent().opacity(0.8);
        t.primary_foreground = on_accent();
        t.secondary = raised();
        t.secondary_hover = border_input();
        t.secondary_active = border_input();
        t.secondary_foreground = muted(); // the close button of a dialog
        t.link = accent();
        // Buttons have their own colour slots; they do not follow primary/secondary.
        t.button = hsla(BORDER_INPUT);
        t.button_hover = border_popover();
        t.button_active = border_popover();
        t.button_foreground = text();
        t.button_primary = accent();
        t.button_primary_hover = accent().opacity(0.9);
        t.button_primary_active = accent().opacity(0.8);
        t.button_primary_foreground = on_accent();
        t.button_secondary = hsla(BORDER_INPUT);
        t.button_secondary_hover = border_popover();
        t.button_secondary_active = border_popover();
        t.button_secondary_foreground = text();
        t.success = green();
        t.warning = amber_text();

        t.overlay = hsla(0x0c0d0e).opacity(0.55); // behind a dialog
        t.popover = raised(); // dialogs, menus, tooltips
        t.popover_foreground = text();

        t.sidebar = panel();
        t.sidebar_foreground = text();
        t.sidebar_border = border();
        t.sidebar_accent = selected();
        t.sidebar_accent_foreground = text();
        t.sidebar_primary = accent();
        t.title_bar = ground();
        t.title_bar_border = ground();
        t.status_bar = ground();
        t.status_bar_border = ground();

        t.colors.list = panel(); // `t.list` alone is the list settings struct
        t.list_hover = hover();
        t.list_active = selected();
        t.list_active_border = selected();

        t.tab_bar = panel();
        t.tab = panel();
        t.tab_foreground = text_soft();
        t.tab_active = raised();
        t.tab_active_foreground = text();

        t.scrollbar = Hsla::transparent_black();
        t.scrollbar_thumb = hsla(SCROLL_THUMB);
        t.scrollbar_thumb_hover = hsla(SCROLL_THUMB_HOVER);

        // The code editor takes its background, line numbers and syntax colours from here.
        let mut highlight = (*t.highlight_theme).clone();
        if let Some(style) = syntax {
            highlight.name = SYNTAX_THEME_NAME.into();
            highlight.style = style;
        }
        highlight.style.editor_background = Some(panel());
        highlight.style.editor_foreground = Some(hsla(CODE_PLAIN));
        highlight.style.editor_line_number = Some(hsla(LINE_NUMBER));
        highlight.style.editor_active_line_number = Some(text_soft());
        highlight.style.editor_active_line = Some(hover());
        t.highlight_theme = Arc::new(highlight);
    });
}

/// Sets the font size of the code editors (before zoom), live: every editor reads it from the
/// library theme.
pub fn set_editor_font_size(size: f32, cx: &mut App) {
    if Theme::global(cx).mono_font_size != px(size) {
        Theme::update(cx, |t| t.mono_font_size = px(size));
        cx.refresh_windows();
    }
}

/// The accent of the workspace that is on screen, set by the shell when it switches.
struct ActiveAccent(WorkspaceAccent);

impl gpui_kit::Global for ActiveAccent {}

pub fn set_active_accent(accent: WorkspaceAccent, cx: &mut App) {
    cx.set_global(ActiveAccent(accent));
}

/// The accent of the workspace on screen; amber before any workspace is shown.
pub fn active_accent(cx: &App) -> WorkspaceAccent {
    cx.try_global::<ActiveAccent>().map(|a| a.0).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::{contrast, parse_hex, WorkspaceAccent, ACCENTS, ON_ACCENT, PANEL};

    #[test]
    fn a_saved_accent_is_read_back() {
        for accent in ACCENTS.iter().copied().chain([WorkspaceAccent::custom(0x0a1b2c)]) {
            assert_eq!(WorkspaceAccent::named(&accent.saved()), Some(accent));
        }
        assert_eq!(WorkspaceAccent::custom(0x0a1b2c).saved(), "#0a1b2c");
        assert_eq!(WorkspaceAccent::named("Mauve"), None);
    }

    #[test]
    fn only_whole_hex_codes_are_colours() {
        assert_eq!(parse_hex(" #E2a53A "), Some(0xe2a53a));
        assert_eq!(parse_hex("e2a53a"), Some(0xe2a53a));
        for text in ["", "#", "#e2a", "#e2a53", "#e2a53a0", "#+2a53a", "ééé"] {
            assert_eq!(parse_hex(text), None, "{text}");
        }
    }

    #[test]
    fn every_custom_colour_can_be_read() {
        for color in [0x000000, 0xffffff, 0x000080, 0xff0000, 0x808080, 0x1e1f22, 0xffff00, 0x5b21b6] {
            let accent = WorkspaceAccent::custom(color);
            assert_eq!(accent.badge_bg, color);
            assert!(contrast(accent.badge_bg, accent.badge_fg) >= 4., "initials on {color:06x}");
            assert!(contrast(accent.color, PANEL) >= 4.5, "line of {color:06x}");
            assert!(contrast(accent.color, ON_ACCENT) >= 4.5, "button of {color:06x}");
        }
        // one that is light enough stays as it is
        assert_eq!(WorkspaceAccent::custom(0xffcc00).color, 0xffcc00);
    }
}
