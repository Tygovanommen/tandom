//! Design tokens (docs/UI_BRIEF.md). Every view takes its colours, sizes and fonts from here;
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
use gpui_kit::{px, rgb, App, Hsla, Pixels};

// Colours (dark). 0xRRGGBB.
pub const GROUND: u32 = 0x131416;
pub const PANEL: u32 = 0x1e1f22;
pub const RAISED: u32 = 0x2b2d30;
pub const HOVER: u32 = 0x26282c;
pub const SELECTED: u32 = 0x2e436e;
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
pub const WHITE: u32 = 0xffffff;
pub const SCROLL_THUMB: u32 = 0x43454a;
pub const SCROLL_THUMB_HOVER: u32 = 0x55585e;
pub const CODE_PLAIN: u32 = 0xbcbec4;
pub const LINE_NUMBER: u32 = 0x6f737a;

// Kept for code written against the first version of this file.
pub const BACKGROUND: u32 = GROUND;
pub const ACCENT: u32 = AMBER;
pub const ORANGE: u32 = AMBER_TEXT;

// Sizes.
pub const RADIUS: Pixels = px(6.);
pub const RADIUS_PANEL: Pixels = px(8.);
pub const RADIUS_ROW: Pixels = px(5.);
pub const GAP: Pixels = px(6.);
pub const FONT_SIZE: Pixels = px(13.);
pub const FONT_SMALL: Pixels = px(12.);
pub const FONT_TINY: Pixels = px(11.);
pub const MONO_FONT_SIZE: Pixels = px(13.);
pub const TITLE_BAR_HEIGHT: Pixels = px(40.);
pub const STATUS_BAR_HEIGHT: Pixels = px(26.);
pub const TAB_BAR_HEIGHT: Pixels = px(36.);
pub const TAB_HEIGHT: Pixels = px(26.);
pub const ROW_HEIGHT: Pixels = px(26.);
/// Rows of the file tree and the search results (round 2: tighter than list rows elsewhere).
pub const TREE_ROW_HEIGHT: Pixels = px(24.);
pub const TREE_INDENT: Pixels = px(16.);
/// The least room a branch name needs next to a repo name; with less it is not shown.
pub const BRANCH_MIN_WIDTH: Pixels = px(44.);
pub const ICON_SIZE: Pixels = px(16.);
pub const CHEVRON_SIZE: Pixels = px(10.);
pub const RAIL_WIDTH: Pixels = px(40.);
pub const RAIL_BADGE: Pixels = px(28.);
pub const RAIL_GAP: Pixels = px(7.);
pub const BAR_HEIGHT: Pixels = TITLE_BAR_HEIGHT;
/// Room for the traffic lights on macOS.
#[cfg(target_os = "macos")]
pub const TITLE_BAR_LEFT: Pixels = px(84.);
#[cfg(not(target_os = "macos"))]
pub const TITLE_BAR_LEFT: Pixels = px(10.);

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
pub fn border() -> Hsla {
    hsla(BORDER)
}
pub fn border_input() -> Hsla {
    hsla(BORDER_INPUT)
}
pub fn border_popover() -> Hsla {
    hsla(BORDER_POPOVER)
}
pub fn text() -> Hsla {
    hsla(TEXT)
}
pub fn text_soft() -> Hsla {
    hsla(TEXT_SOFT)
}
pub fn muted() -> Hsla {
    hsla(MUTED)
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
    /// Underlines, rings, primary buttons. 0xRRGGBB.
    pub color: u32,
    pub badge_bg: u32,
    pub badge_fg: u32,
}

const ACCENTS: &[WorkspaceAccent] = &[
    WorkspaceAccent { color: AMBER, badge_bg: AMBER, badge_fg: ON_ACCENT },
    WorkspaceAccent { color: 0xb9a5f5, badge_bg: 0x2a2440, badge_fg: 0xb9a5f5 },
    WorkspaceAccent { color: 0x6fd0bd, badge_bg: 0x17302d, badge_fg: 0x6fd0bd },
    WorkspaceAccent { color: 0x8dbdff, badge_bg: 0x1f3350, badge_fg: 0x8dbdff },
    WorkspaceAccent { color: 0xf29bb0, badge_bg: 0x3d1f29, badge_fg: 0xf29bb0 },
];

impl WorkspaceAccent {
    /// The accent of the workspace at `index` in the rail; the palette repeats.
    pub fn for_index(index: usize) -> WorkspaceAccent {
        ACCENTS[index % ACCENTS.len()]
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
        "constructor": {"color": "#dfe1e5"},
        "string": {"color": "#6aab73"},
        "string.escape": {"color": "#cf8e6d"},
        "string.regex": {"color": "#6aab73"},
        "string.special": {"color": "#6aab73"},
        "string.special.symbol": {"color": "#6aab73"},
        "number": {"color": "#2aacb8"},
        "variable": {"color": "#c77dbb"},
        "variable.special": {"color": "#cf8e6d"},
        "property": {"color": "#c77dbb"},
        "comment": {"color": "#7a7e85"},
        "comment.doc": {"color": "#7a7e85"},
        "type": {"color": "#dfe1e5"},
        "enum": {"color": "#dfe1e5"},
        "variant": {"color": "#dfe1e5"},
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
        t.radius = RADIUS;
        t.radius_lg = RADIUS_PANEL;
        t.font_size = FONT_SIZE;
        t.mono_font_size = MONO_FONT_SIZE;
        t.font_family = UI_FONT.into();
        t.mono_font_family = MONO_FONT.into();
        t.scrollbar_mode = ScrollbarMode::Always;

        t.background = panel();
        t.foreground = text();
        t.border = border();
        t.input = border_input(); // border colour of inputs
        t.ring = accent(); // focus ring
        t.caret = text();
        t.selection = selected();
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
        t.secondary_foreground = text();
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

/// Sets the font size of the code editors, live: every editor reads it from the library theme.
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
