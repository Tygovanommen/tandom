//! Design tokens. Every view takes its colours, sizes and fonts from here;
//! no raw hex in views. Colours are a [`Tone`]: one for the dark and one for the light theme.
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
use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};

use gpui_kit::{rgb, App, Hsla, Pixels, Window, WindowAppearance};
use tandom_core::api::{ColourTheme, UiSettings};

/// A colour in the dark and in the light themes, 0xRRGGBB. Which one counts is decided when it is
/// drawn ([`hsla`]), so nothing has to be told when the theme changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tone {
    dark: u32,
    light: u32,
    /// Its place in the [`surfaces`] of a theme, for a colour that each theme has its own of. `dark`
    /// and `light` are then those of [`ColourTheme::Dark`] and [`ColourTheme::Light`].
    surface: Option<usize>,
}

pub const fn tone(dark: u32, light: u32) -> Tone {
    Tone { dark, light, surface: None }
}

const fn surface(place: usize, dark: u32, light: u32) -> Tone {
    Tone { dark, light, surface: Some(place) }
}

impl Tone {
    /// The same colour in every theme.
    pub const fn same(color: u32) -> Tone {
        tone(color, color)
    }
    /// The one of the theme on screen.
    pub fn value(self) -> u32 {
        self.value_in(on_screen())
    }
    /// The one of `theme`.
    pub fn value_in(self, theme: ColourTheme) -> u32 {
        match (self.surface, surfaces(theme)) {
            (Some(place), Some(surfaces)) => surfaces[place],
            _ if theme.is_light() => self.light,
            _ => self.dark,
        }
    }
}

impl From<Tone> for u32 {
    fn from(tone: Tone) -> u32 {
        tone.value()
    }
}

/// The theme on screen, as its place in [`ColourTheme::ALL`]. A static for the same reason as [`ZOOM`].
static THEME: AtomicU8 = AtomicU8::new(0);

/// The theme on screen, never [`ColourTheme::System`].
pub fn on_screen() -> ColourTheme {
    ColourTheme::ALL[THEME.load(Ordering::Relaxed) as usize]
}

/// Whether the theme on screen has dark text on a light background.
pub fn is_light() -> bool {
    on_screen().is_light()
}

const SURFACES: usize = 13;

/// The backgrounds and lines of a theme that differ from Dark or Light, in the order of the constants
/// made with [`surface`]. Texts, code and the colours with a meaning are the same in all dark themes,
/// and in all light ones.
const fn surfaces(theme: ColourTheme) -> Option<[u32; SURFACES]> {
    Some(match theme {
        ColourTheme::Dark | ColourTheme::Light | ColourTheme::System => return None,
        ColourTheme::Midnight => [
            0x0f141f, 0x181e31, 0x232c46, 0x1f283f, 0x293554, 0x2f3d60, 0x232c46, 0x2e3a5c, 0x35436c, 0x121825, 0x192032, 0x35436c, 0x445689,
        ],
        ColourTheme::Black => [
            0x000000, 0x0b0b0c, 0x1c1d1f, 0x17181a, 0x27292c, 0x303236, 0x222326, 0x2e3034, 0x3a3c41, 0x050506, 0x141516, 0x3a3c41, 0x505359,
        ],
        ColourTheme::Aubergine => [
            0x1a111c, 0x281a2b, 0x39263e, 0x332237, 0x442d4a, 0x4f3456, 0x39263e, 0x4b3251, 0x583a5f, 0x1f1521, 0x291b2d, 0x583a5f, 0x6f4a79,
        ],
        ColourTheme::Forest => [
            0x0e1613, 0x15221d, 0x1f302a, 0x1c2b26, 0x253a33, 0x2b433a, 0x1f302a, 0x294037, 0x304b41, 0x111a16, 0x16231e, 0x304b41, 0x3c5f52,
        ],
        ColourTheme::Mocha => [
            0x171311, 0x241d19, 0x352b25, 0x2f2621, 0x3e332c, 0x483c33, 0x352b25, 0x443831, 0x514339, 0x1b1714, 0x251e1a, 0x514339, 0x665549,
        ],
        ColourTheme::Sand => [
            0xeee5d5, 0xfcfbf8, 0xf4efe4, 0xf2ecdf, 0xe9dfc9, 0xe5d9c1, 0xe9dfc9, 0xe4d8be, 0xd9c6a2, 0xf7f4ec, 0xe5d9c1, 0xd6c29b, 0xc1a368,
        ],
        ColourTheme::Sage => [
            0xddeae1, 0xfbfcfb, 0xe9f2eb, 0xe5efe8, 0xd3e4d8, 0xcce0d1, 0xd3e4d8, 0xc9decf, 0xb3d0ba, 0xf1f6f2, 0xcce0d1, 0xadccb5, 0x82b28e,
        ],
    })
}

// Colours: dark, light.
pub const GROUND: Tone = surface(0, 0x131416, 0xe8eaee);
pub const PANEL: Tone = surface(1, 0x1e1f22, 0xffffff);
pub const RAISED: Tone = surface(2, 0x2b2d30, 0xf2f3f5);
pub const HOVER: Tone = surface(3, 0x26282c, 0xeef0f3);
/// Selected rows on a panel: neutral, so that the workspace accent stays the only colour with a meaning.
pub const SELECTED: Tone = surface(4, 0x33363b, 0xdfe3ea);
/// The same on a raised surface (menus, popovers, segmented switches).
pub const SELECTED_RAISED: Tone = surface(5, 0x3b3e44, 0xd9dee6);
/// Selected text, in editors, inputs and the terminal.
pub const TEXT_SELECTION: Tone = tone(0x2e436e, 0xbcd6fb);
pub const BORDER: Tone = surface(6, 0x2b2d30, 0xe0e3e8);
pub const BORDER_INPUT: Tone = surface(7, 0x393b40, 0xd9dce2);
pub const BORDER_POPOVER: Tone = surface(8, 0x43454a, 0xc8ccd4);
pub const TEXT: Tone = tone(0xdfe1e5, 0x1f2328);
pub const TEXT_SOFT: Tone = tone(0xb4b8bf, 0x444a55);
pub const MUTED: Tone = tone(0x9da2ab, 0x5f6672);
pub const INPUT_BG: Tone = surface(9, 0x17181a, 0xf7f8fa);
pub const SWITCHER_BG: Tone = surface(10, 0x1f2023, 0xdadee5);
pub const GREEN: Tone = tone(0x57a55a, 0x3d9142);
pub const GREEN_TEXT: Tone = tone(0x73bd79, 0x1f7a34);
pub const AMBER: Tone = tone(0xe2a53a, 0x8f5f00);
pub const AMBER_TEXT: Tone = tone(0xf0b95a, 0x855600);
pub const ON_ACCENT: Tone = tone(0x1a1305, 0xffffff);
pub const RED_TEXT: Tone = tone(0xf08a80, 0xb83228);
pub const RED: Tone = tone(0xd9695f, 0xcf4a3f);
/// A usage limit that is nearly used up, and one that is (almost) gone. Further apart than the
/// amber and red of texts: in the small circles of the title bar they have to differ at a glance.
pub const LIMIT_ORANGE: Tone = tone(0xf28c38, 0xd9690f);
pub const LIMIT_RED: Tone = tone(0xf2554a, 0xd92d20);
pub const WHITE: u32 = 0xffffff;
/// Text on a colour that is light in both themes.
const INK: u32 = 0x1a1305;
pub const SCROLL_THUMB: Tone = surface(11, 0x43454a, 0xc4c8d0);
pub const SCROLL_THUMB_HOVER: Tone = surface(12, 0x55585e, 0xa5aab5);
pub const CODE_PLAIN: Tone = tone(0xbcbec4, 0x1f2328);
pub const LINE_NUMBER: Tone = tone(0x868a92, 0x666d79);

// Kept for code written against the first version of this file.
pub const BACKGROUND: Tone = GROUND;
pub const ACCENT: Tone = AMBER;
pub const ORANGE: Tone = AMBER_TEXT;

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

/// A [`Tone`] as it is in the theme on screen, or a plain 0xRRGGBB (`_u32`).
pub fn hsla(color: impl Into<u32>) -> Hsla {
    rgb(color.into()).into()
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
    hsla(tone(0x4a2a28, 0xfbe3e0))
}

/// What was searched for, marked in a line of text.
pub fn match_bg() -> Hsla {
    hsla(tone(0x54452a, 0xffe2a0))
}

pub fn match_text() -> Hsla {
    hsla(tone(0xffe2ae, 0x5c3d00))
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
    hsla(tone(0x8dbdff, 0x2f6fde))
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
/// The text of the chosen part of a switch: the strongest there is.
pub fn text_strong() -> Hsla {
    hsla(tone(WHITE, 0x000000))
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

pub const BLUE_TEXT: Tone = tone(0x6ea6f0, 0x245fbd);
pub const VIOLET_TEXT: Tone = tone(0xb9a5f5, 0x6b46c1);

/// The lane colours of the Git Log's commit graph, in turn.
pub const GRAPH: [Tone; 8] = [
    tone(0x5c9df5, 0x2f6fde),
    tone(0xe2a53a, 0xb87a00),
    tone(0x73bd79, 0x2e8b45),
    tone(0xc77dbb, 0xa8479a),
    tone(0x2aacb8, 0x0e8290),
    tone(0xf08a80, 0xcf4a3f),
    tone(0xb9a5f5, 0x7a56cf),
    tone(0xcf8e6d, 0xa85a32),
];

/// The colour of graph lane number `n`.
pub fn graph_color(n: usize) -> Hsla {
    hsla(GRAPH[n % GRAPH.len()])
}

/// `color` with its lightness multiplied by `factor` (hover on filled buttons: 1.18). In the light
/// theme it gets that much darker instead: there that is what stands out.
pub fn brighten(color: Hsla, factor: f32) -> Hsla {
    let factor = if is_light() { 1. / factor } else { factor };
    Hsla { l: (color.l * factor).clamp(0., 1.), ..color }
}

/// The colour that marks one workspace: its rail badge, tab underlines and primary buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkspaceAccent {
    /// What the picker calls it, and how a picked one is saved ([`WorkspaceAccent::saved`]).
    pub name: &'static str,
    /// Underlines, rings, primary buttons. 0xRRGGBB.
    pub color: Tone,
    pub badge_bg: Tone,
    pub badge_fg: Tone,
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
    WorkspaceAccent { name: "Amber", color: AMBER, badge_bg: Tone::same(AMBER.dark), badge_fg: Tone::same(INK) },
    accent_of("Violet", tone(0xb9a5f5, 0x6b46c1), tone(0x2a2440, 0xe7e0fb)),
    accent_of("Teal", tone(0x6fd0bd, 0x0b6b63), tone(0x17302d, 0xcfeee8)),
    accent_of("Blue", tone(0x8dbdff, 0x245fbd), tone(0x1f3350, 0xdbe8fd)),
    accent_of("Rose", tone(0xf29bb0, 0xb02c53), tone(0x3d1f29, 0xfbe0e8)),
];

const fn accent_of(name: &'static str, color: Tone, badge_bg: Tone) -> WorkspaceAccent {
    WorkspaceAccent { name, color, badge_bg, badge_fg: color }
}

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
    /// one when it would be hard to see on a panel, or under the text of a button. In the light
    /// theme a darker one.
    pub fn custom(color: u32) -> WorkspaceAccent {
        let badge_fg = if contrast(color, INK) >= contrast(color, WHITE) { INK } else { WHITE };
        let line = |on: u32, towards: u32| {
            let mut line = color;
            let mut part = 0.;
            while contrast(line, on) < 4.5 {
                part += 0.02;
                line = mix(color, towards, part);
            }
            line
        };
        let color_on_panel = tone(line(PANEL.dark, WHITE), line(RAISED.light, 0x000000));
        WorkspaceAccent { name: CUSTOM, color: color_on_panel, badge_bg: Tone::same(color), badge_fg: Tone::same(badge_fg) }
    }
    pub fn is_custom(&self) -> bool {
        self.name == CUSTOM
    }
    /// The colour as it was picked, 0xRRGGBB.
    pub fn picked(&self) -> u32 {
        if self.is_custom() { self.badge_bg.value() } else { self.color.value() }
    }
    /// How it is saved; [`WorkspaceAccent::named`] reads it back.
    pub fn saved(&self) -> String {
        if self.is_custom() { hex(self.badge_bg.value()) } else { self.name.to_string() }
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
const SYNTAX_DARK: &str = "Workspaces Dark";
const SYNTAX_LIGHT: &str = "Workspaces Light";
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
  }, {
    "name": "Workspaces Light",
    "mode": "light",
    "highlight": {
      "syntax": {
        "keyword": {"color": "#0033b3"},
        "boolean": {"color": "#0033b3"},
        "constant": {"color": "#871094"},
        "function": {"color": "#00627a"},
        "constructor": {"color": "#1f2328"},
        "string": {"color": "#067d17"},
        "string.escape": {"color": "#0033b3"},
        "string.regex": {"color": "#067d17"},
        "string.special": {"color": "#067d17"},
        "string.special.symbol": {"color": "#067d17"},
        "number": {"color": "#1750eb"},
        "variable": {"color": "#871094"},
        "variable.special": {"color": "#0033b3"},
        "property": {"color": "#871094"},
        "comment": {"color": "#666d79"},
        "comment.doc": {"color": "#666d79"},
        "type": {"color": "#1f2328"},
        "enum": {"color": "#1f2328"},
        "variant": {"color": "#1f2328"},
        "tag": {"color": "#8a4b00"},
        "tag.doctype": {"color": "#8a4b00"},
        "attribute": {"color": "#1f2328"},
        "operator": {"color": "#1f2328"},
        "punctuation": {"color": "#1f2328"},
        "punctuation.bracket": {"color": "#1f2328"},
        "punctuation.delimiter": {"color": "#1f2328"},
        "punctuation.list_marker": {"color": "#0033b3"},
        "punctuation.special": {"color": "#0033b3"},
        "embedded": {"color": "#1f2328"},
        "label": {"color": "#00627a"},
        "link_text": {"color": "#00627a"},
        "link_uri": {"color": "#00627a", "font_style": "underline"},
        "title": {"color": "#0033b3", "font_weight": 600},
        "emphasis": {"font_style": "italic"},
        "emphasis.strong": {"font_weight": 700},
        "text.literal": {"color": "#067d17"},
        "preproc": {"color": "#0033b3"},
        "primary": {"color": "#1f2328"}
      }
    }
  }]
}"##;

/// Loads the fonts and sets the colours of the dark theme; [`set_colours`] brings the user's own.
/// Call after `gpui_kit::init(cx)`.
pub fn apply(cx: &mut App) {
    // A font that fails to load leaves the system fallback in place.
    let _ = cx.text_system().add_fonts(FONTS.iter().map(|bytes| Cow::Borrowed(*bytes)).collect());
    let _ = ThemeRegistry::global_mut(cx).load_themes_from_str(SYNTAX_THEME);
    paint(mono_font_size(), cx);
}

/// Shows the interface in the theme of `settings`, live. Also to be called when the system's
/// appearance changes, for [`ColourTheme::System`].
pub fn set_colours(settings: &UiSettings, cx: &mut App) {
    let system_light = matches!(cx.window_appearance(), WindowAppearance::Light | WindowAppearance::VibrantLight);
    let theme = settings.theme_for(system_light);
    let place = ColourTheme::ALL.iter().position(|&other| other == theme).unwrap_or(0) as u8;
    if THEME.swap(place, Ordering::Relaxed) != place {
        paint(Theme::global(cx).mono_font_size, cx);
        cx.refresh_windows();
    }
}

/// Switches the library to the theme on screen and overrides its colours with ours.
///
/// Naming trap: in the library `muted` and `accent` are BACKGROUND colours (shadcn naming):
/// `muted` = subdued surface, `accent` = hover surface. Our MUTED is `muted_foreground` and our
/// ACCENT is `primary`.
fn paint(mono_font_size: Pixels, cx: &mut App) {
    let (mode, syntax_name) = if is_light() { (ThemeMode::Light, SYNTAX_LIGHT) } else { (ThemeMode::Dark, SYNTAX_DARK) };
    let syntax = ThemeRegistry::global(cx).themes().get(syntax_name).and_then(|config| config.highlight.clone());

    // Loads the library's default theme (replaces all colours)...
    Theme::change(mode, None, cx);
    // ...so our overrides go in a second step.
    Theme::update(cx, |t| {
        t.radius = radius();
        t.radius_lg = radius_panel();
        t.font_size = font_size();
        t.mono_font_size = mono_font_size;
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

        t.overlay = hsla(0x0c0d0e_u32).opacity(if is_light() { 0.3 } else { 0.55 }); // behind a dialog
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
            highlight.name = syntax_name.into();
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
    use super::*;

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
            assert_eq!(accent.badge_bg, Tone::same(color));
            assert!(contrast(accent.badge_bg.dark, accent.badge_fg.dark) >= 4., "initials on {color:06x}");
            for theme in themes() {
                let line = accent.color.value_in(theme);
                assert!(contrast(line, PANEL.value_in(theme)) >= 4.5, "line of {color:06x} in {theme:?}");
                assert!(contrast(line, ON_ACCENT.value_in(theme)) >= 4.5, "button of {color:06x} in {theme:?}");
            }
        }
        // one that is light enough stays as it is
        assert_eq!(WorkspaceAccent::custom(0xffcc00).color.dark, 0xffcc00);
        assert_eq!(WorkspaceAccent::custom(0x5b21b6).color.light, 0x5b21b6);
    }

    fn themes() -> impl Iterator<Item = ColourTheme> {
        ColourTheme::ALL.into_iter().filter(|theme| *theme != ColourTheme::System)
    }

    #[test]
    fn every_theme_can_be_read() {
        for theme in themes() {
            let check = |text: Tone, on: Tone| {
                let (text, on) = (text.value_in(theme), on.value_in(theme));
                assert!(contrast(text, on) >= 4.5, "{text:06x} on {on:06x} in {theme:?}: {}", contrast(text, on));
            };
            let texts = [TEXT, TEXT_SOFT, MUTED, GREEN_TEXT, AMBER_TEXT, RED_TEXT, BLUE_TEXT, VIOLET_TEXT];
            for text in texts.into_iter().chain(ACCENTS.iter().map(|accent| accent.color)) {
                for on in [PANEL, RAISED, INPUT_BG] {
                    check(text, on);
                }
            }
            check(LINE_NUMBER, PANEL);
            for text in [TEXT, TEXT_SOFT, MUTED] {
                check(text, GROUND);
            }
            for text in [TEXT, TEXT_SOFT] {
                check(text, SELECTED_RAISED);
            }
            for accent in ACCENTS {
                check(accent.badge_fg, accent.badge_bg);
                check(ON_ACCENT, accent.color);
            }
        }
    }

    #[test]
    fn both_syntax_themes_are_there() {
        let themes: serde_json::Value = serde_json::from_str(SYNTAX_THEME).unwrap();
        let names = [SYNTAX_DARK, SYNTAX_LIGHT];
        for (ix, name) in names.iter().enumerate() {
            assert_eq!(themes["themes"][ix]["name"], *name);
        }
        let keys = |ix: usize| themes["themes"][ix]["highlight"]["syntax"].as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        assert_eq!(keys(0), keys(1));
    }
}
