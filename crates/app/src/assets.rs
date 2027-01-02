//! Embedded assets. The library's own icons (`IconName::*`, Lucide) come from
//! `gpui_kit::assets::Assets`; ours are SVG files under `crates/app/assets/`, embedded at
//! compile time.
//!
//! - `assets/icons/`: single-colour UI glyphs, painted as a mask in the text colour:
//!   `svg().path(assets::ICON_SEARCH).size(px(13.)).text_color(theme::muted())`.
//! - `assets/file-icons/`: file-type icons from the Symbols set (MIT, see the LICENSE and NOTICE
//!   files there), drawn in their own colours with `img(path)`. Mapped in `file_icons.rs`.
//! - `assets/extensions/`: the extensions' own icons (from their releases; the marks belong
//!   to their makers), drawn with `img(extension.icon)`.
//! - Folders, the settings gear and a few more glyphs are Lucide icons that gpui-kit bundles
//!   (`icons/folder.svg`, ...); they are served by the fallback to the library's assets.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

macro_rules! embed {
    ($dir:literal, [$($name:literal),* $(,)?]) => {
        &[$((
            concat!($dir, "/", $name, ".svg"),
            include_bytes!(concat!("../assets/", $dir, "/", $name, ".svg")) as &[u8],
        )),*]
    };
}

/// Add a name per SVG file. These must use `currentColor`-style strokes/fills.
const ICONS: &[(&str, &[u8])] = embed!(
    "icons",
    ["git-branch", "branch", "chevron-down", "chevron-right", "search", "close", "more", "check", "grid", "box"]
);

/// The shapes of `ui::Status`, drawn for Tandom.
const STATUS_ICONS: &[(&str, &[u8])] =
    embed!("icons", ["status-working", "status-needs", "status-done", "status-failed", "status-idle"]);

/// The mode switch in the title bar, the buttons of the message box and a page of Settings (Lucide, as below).
const COMPOSER_ICONS: &[(&str, &[u8])] = embed!("icons", ["message-square", "message-square-question", "robot", "maximize-2", "minimize-2", "code", "paperclip", "shield", "keyboard", "mic", "undo-2"]);

/// Lucide icons of the git workflow that gpui-kit's default bundle (`default-icons.txt`) leaves
/// out: its `Assets` only serves the listed ~100 icons, so these are copied into
/// `assets/icons/` (Lucide, ISC licence) and embedded here.
const GIT_ICONS: &[(&str, &[u8])] = embed!(
    "icons",
    [
        "arrow-down-left",
        "arrow-up-right",
        "git-commit-horizontal",
        "file-diff",
        "list-checks",
        "square-dashed-mouse-pointer",
        "text-cursor-input",
        "video",
        "columns-2",
        "rows-2",
        "fold-vertical",
        "tag",
        "arrow-down-to-line",
        "github",
        "gitlab",
        "bitbucket",
        "lock",
        "link",
        "git",
        "sparkles",
        "pencil",
        "clock",
        "git-pull-request",
    ]
);

/// The marks of the coding agents the Claude panel runs (Claude Code, Codex, Copilot, …), single
/// colour, from `@lobehub/icons-static-svg` 1.107.0 (MIT; the marks belong to their makers). Only the path data was kept.
const PROVIDER_ICONS: &[(&str, &[u8])] = embed!("icons", ["claude", "tandom", "openai", "copilot", "deepseek", "kimi", "antigravity"]);

/// More of gpui-kit's own Lucide set (ISC licence) that its default bundle leaves out, needed by
/// the in-app browser: zoom, downloads, clearing the cache.
const BROWSER_ICONS: &[(&str, &[u8])] = embed!("icons", ["zoom-in", "zoom-out", "download", "trash", "puzzle"]);

/// "Add to Claude" in a browser tab and the terminal (Lucide, as above).
const CLAUDE_ICONS: &[(&str, &[u8])] = embed!("icons", ["message-square-plus"]);

/// The icons of `tandom_core::extensions::CATALOG`, and of Jira.
const EXTENSION_ICONS: &[(&str, &[u8])] = &[
    ("extensions/bitwarden.png", include_bytes!("../assets/extensions/bitwarden.png")),
    ("extensions/1password.png", include_bytes!("../assets/extensions/1password.png")),
    ("extensions/proton-pass.png", include_bytes!("../assets/extensions/proton-pass.png")),
    ("extensions/jira.svg", include_bytes!("../assets/extensions/jira.svg")),
];

/// The Symbols files that `file_icons.rs` maps to.
const FILE_ICONS: &[(&str, &[u8])] = embed!(
    "file-icons",
    [
        "brackets-purple", "brackets-sky", "brackets-yellow", "bun", "code-orange", "compressed", "csv", "database",
        "docker", "document", "editorconfig", "eslint", "font", "gear", "git", "go", "ignore", "image", "js", "js-test",
        "laravel", "license", "lock", "markdown", "node", "nuxt", "pdf", "php", "pnpm", "prettier", "python", "react",
        "react-ts", "readme", "rust", "sass", "shell", "svg", "tailwind", "text", "ts", "ts-test", "ts-types",
        "tsconfig", "twig", "vite", "vitest", "vue", "xml", "yaml", "yarn",
    ]
);

/// The fonts for text in SVGs (`mermaid.rs`). GPUI's SVG renderer does not see the fonts of the
/// interface; besides those of the system it loads two files by these paths, so they give Inter.
const SVG_FONTS: &[(&str, &[u8])] = &[
    ("fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf", include_bytes!("../assets/fonts/Inter-Regular.otf")),
    ("fonts/lilex/Lilex-Regular.ttf", include_bytes!("../assets/fonts/Inter-SemiBold.otf")),
];

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = ICONS
            .iter()
            .chain(GIT_ICONS)
            .chain(PROVIDER_ICONS)
            .chain(BROWSER_ICONS)
            .chain(CLAUDE_ICONS)
            .chain(STATUS_ICONS)
            .chain(COMPOSER_ICONS)
            .chain(FILE_ICONS)
            .chain(EXTENSION_ICONS)
            .chain(SVG_FONTS)
            .find(|(p, _)| *p == path)
        {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut all = gpui_kit::assets::Assets.list(path)?;
        all.extend(
            ICONS
                .iter()
                .chain(GIT_ICONS)
                .chain(PROVIDER_ICONS)
                .chain(BROWSER_ICONS)
            .chain(CLAUDE_ICONS)
            .chain(STATUS_ICONS)
            .chain(COMPOSER_ICONS)
                .chain(FILE_ICONS)
                .chain(EXTENSION_ICONS)
                .filter(|(p, _)| p.starts_with(path))
                .map(|(p, _)| SharedString::from(*p)),
        );
        Ok(all)
    }
}

/// The asset path of the file icon called `name` ("php", "folder-open"); the generic file
/// icon when there is no such icon.
pub fn file_icon_path(name: &str) -> &'static str {
    FILE_ICONS
        .iter()
        .map(|(path, _)| *path)
        .find(|path| path.strip_prefix("file-icons/").and_then(|p| p.strip_suffix(".svg")) == Some(name))
        .unwrap_or("file-icons/document.svg")
}

pub const ICON_GIT_BRANCH: &str = "icons/git-branch.svg";
pub const ICON_BRANCH: &str = "icons/branch.svg";
pub const ICON_CHEVRON_DOWN: &str = "icons/chevron-down.svg";
pub const ICON_CHEVRON_RIGHT: &str = "icons/chevron-right.svg";
pub const ICON_SEARCH: &str = "icons/search.svg";
/// Lucide "settings": a proper gear (from the library's assets).
pub const ICON_GEAR: &str = "icons/settings.svg";
pub const ICON_CLOSE: &str = "icons/close.svg";
/// Lucide outline folders (from the library's assets).
pub const ICON_FOLDER: &str = "icons/folder.svg";
pub const ICON_FOLDER_OPEN: &str = "icons/folder-open.svg";
pub const ICON_GRID: &str = "icons/grid.svg";
/// A type definition in the search popup's Classes results (Lucide "box").
pub const ICON_CLASS: &str = "icons/box.svg";
pub const ICON_MORE: &str = "icons/more.svg";
pub const ICON_CHECK: &str = "icons/check.svg";
// Bundled with gpui-kit's default Lucide set, not embedded here: served by the fallback in `load`.
pub const ICON_PANEL_LEFT_CLOSE: &str = "icons/panel-left-close.svg";
pub const ICON_PANEL_RIGHT_OPEN: &str = "icons/panel-right-open.svg";
pub const ICON_PANEL_RIGHT_CLOSE: &str = "icons/panel-right-close.svg";
#[cfg(target_os = "macos")] // only the browser panel uses it
pub const ICON_ARROW_LEFT: &str = "icons/arrow-left.svg";
#[cfg(target_os = "macos")] // only the browser panel uses it
pub const ICON_ARROW_RIGHT: &str = "icons/arrow-right.svg";
#[cfg(target_os = "macos")] // only the browser panel uses it
pub const ICON_REFRESH: &str = "icons/refresh-cw.svg";
#[cfg(target_os = "macos")] // only the browser panel uses it
pub const ICON_GLOBE: &str = "icons/globe.svg";
pub const ICON_ZOOM_IN: &str = "icons/zoom-in.svg";
pub const ICON_ZOOM_OUT: &str = "icons/zoom-out.svg";
#[cfg(target_os = "macos")] // only the browser panel uses it
pub const ICON_DOWNLOAD: &str = "icons/download.svg";
pub const ICON_TRASH: &str = "icons/trash.svg";
pub const ICON_PUZZLE: &str = "icons/puzzle.svg";
#[cfg(target_os = "macos")] // only the browser panel uses it
pub const ICON_ALERT_TRIANGLE: &str = "icons/triangle-alert.svg";
#[cfg(target_os = "macos")] // only the browser panel uses it
pub const ICON_CHEVRON_UP: &str = "icons/chevron-up.svg";
// More of gpui-kit's Lucide set, served by the fallback in `load`.
pub const ICON_PLUS: &str = "icons/plus.svg";
pub const ICON_TERMINAL: &str = "icons/square-terminal.svg";
pub const ICON_PLAY: &str = "icons/play.svg";
/// Lucide "list-checks", embedded in `GIT_ICONS`: the Checks tab.
pub const ICON_CHECKS: &str = "icons/list-checks.svg";
pub const ICON_DIFF: &str = "icons/file-diff.svg";
/// PhpStorm's "Update project" is a blue arrow pointing down-left; push points up-right.
pub const ICON_PULL: &str = "icons/arrow-down-left.svg";
pub const ICON_PUSH: &str = "icons/arrow-up-right.svg";
pub const ICON_ROLLBACK: &str = "icons/undo-2.svg";
// The git workflow (embedded in `GIT_ICONS`, or in gpui-kit's default bundle).
pub const ICON_ARROW_UP: &str = "icons/arrow-up.svg";
pub const ICON_ARROW_DOWN: &str = "icons/arrow-down.svg";
pub const ICON_EXTERNAL: &str = "icons/external-link.svg";
pub const ICON_SPLIT: &str = "icons/columns-2.svg";
pub const ICON_UNIFIED: &str = "icons/rows-2.svg";
/// The current branch in the branches popup (PhpStorm's tag-shaped icon).
pub const ICON_COMMIT: &str = "icons/git-commit-horizontal.svg";
pub const ICON_TAG: &str = "icons/tag.svg";
/// Fetch, next to the search field of the branches popup.
pub const ICON_FETCH: &str = "icons/arrow-down-to-line.svg";
/// The git logo, single colour: Clone repository.
pub const ICON_GIT: &str = "icons/git.svg";
/// Lucide "pencil" (embedded in `GIT_ICONS`): Edit workspace.
pub const ICON_PENCIL: &str = "icons/pencil.svg";
/// The Clone repository dialog: its sources, and private repos.
pub const ICON_GITHUB: &str = "icons/github.svg";
pub const ICON_GITLAB: &str = "icons/gitlab.svg";
pub const ICON_BITBUCKET: &str = "icons/bitbucket.svg";
/// Jira's mark, from `@atlaskit/logo` 23.4.1 (Apache 2.0); draw it with `img`.
pub const LOGO_JIRA: &str = "extensions/jira.svg";
pub const ICON_PULL_REQUEST: &str = "icons/git-pull-request.svg";
pub const ICON_LINK: &str = "icons/link.svg";
pub const ICON_LOCK: &str = "icons/lock.svg";
/// Favourite branches (gpui-kit's bundled Lucide stars).
pub const ICON_STAR: &str = "icons/star.svg";
pub const ICON_STAR_FILL: &str = "icons/star-fill.svg";
pub const ICON_FOLD: &str = "icons/fold-vertical.svg";
pub const ICON_RELOAD: &str = "icons/refresh-cw.svg";
pub const ICON_HISTORY: &str = "icons/clock.svg";
pub const ICON_MINUS: &str = "icons/minus.svg";
pub const ICON_COPY: &str = "icons/copy.svg";
/// "Generate commit message" (Lucide sparkles, as PhpStorm's AI actions).
pub const ICON_CHAT: &str = "icons/message-square.svg";
/// To Chats: questions without a project.
pub const ICON_ASK: &str = "icons/message-square-question.svg";
/// To agentic mode; [`ICON_CODE`] goes back to the editor.
pub const ICON_ROBOT: &str = "icons/robot.svg";
pub const ICON_ENLARGE: &str = "icons/maximize-2.svg";
pub const ICON_REDUCE: &str = "icons/minimize-2.svg";
pub const ICON_CODE: &str = "icons/code.svg";
pub const ICON_PAPERCLIP: &str = "icons/paperclip.svg";
/// Lucide "mic": dictate.
pub const ICON_MIC: &str = "icons/mic.svg";
/// Lucide "undo-2": back to what was dictated.
#[cfg(target_os = "macos")] // only dictation uses it
#[cfg(target_os = "macos")]
pub const ICON_UNDO: &str = "icons/undo-2.svg";
pub const ICON_SHIELD: &str = "icons/shield.svg";
pub const STATUS_WORKING: &str = "icons/status-working.svg";
pub const STATUS_NEEDS: &str = "icons/status-needs.svg";
pub const STATUS_DONE: &str = "icons/status-done.svg";
pub const STATUS_FAILED: &str = "icons/status-failed.svg";
pub const STATUS_IDLE: &str = "icons/status-idle.svg";
pub const ICON_SPARKLES: &str = "icons/sparkles.svg";
/// "Add to Claude": hand what a browser tab or the terminal shows to the Claude input.
pub const ICON_ADD_TO_CLAUDE: &str = "icons/message-square-plus.svg";
/// Lucide "square-dashed-mouse-pointer", embedded in `GIT_ICONS`: point at an element of a page.
#[cfg(target_os = "macos")] // only the browser panel uses it
pub const ICON_PICK: &str = "icons/square-dashed-mouse-pointer.svg";
/// Lucide "text-cursor-input", embedded in `GIT_ICONS`: fill in the form on a page.
#[cfg(target_os = "macos")] // only the browser panel uses it
pub const ICON_FILL: &str = "icons/text-cursor-input.svg";
/// Lucide "video": record the page of a browser tab.
#[cfg(target_os = "macos")] // only the browser panel uses it
pub const ICON_VIDEO: &str = "icons/video.svg";
/// Claude's mark, for Claude sessions (the panel draws it in Claude's orange).
pub const ICON_CLAUDE: &str = "icons/claude.svg";
/// Tandom's own icon, in colour (for `img`, not `glyph`).
pub const ICON_TANDOM: &str = "icons/tandom.svg";
/// OpenAI's mark, for Codex sessions.
pub const ICON_OPENAI: &str = "icons/openai.svg";
/// The marks of the other agents.
pub const ICON_COPILOT: &str = "icons/copilot.svg";
pub const ICON_DEEPSEEK: &str = "icons/deepseek.svg";
pub const ICON_KIMI: &str = "icons/kimi.svg";
pub const ICON_ANTIGRAVITY: &str = "icons/antigravity.svg";
