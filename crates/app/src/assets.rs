//! Embedded assets. The library's own icons (`IconName::*`, Lucide) come from
//! `gpui_kit::assets::Assets`; ours are SVG files under `crates/app/assets/`, embedded at
//! compile time.
//!
//! - `assets/icons/`: single-colour UI glyphs, painted as a mask in the text colour:
//!   `svg().path(assets::ICON_SEARCH).size(px(13.)).text_color(theme::muted())`.
//! - `assets/file-icons/`: file-type icons from Material Icon Theme (MIT, see the LICENSE file
//!   there), drawn in their own colours with `img(path)`. Mapped in `file_icons.rs`.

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
    ["git-branch", "branch", "chevron-down", "chevron-right", "search", "gear", "close", "folder", "more", "check"]
);

/// The Material Icon Theme files that `file_icons.rs` maps to.
const FILE_ICONS: &[(&str, &[u8])] = embed!(
    "file-icons",
    [
        "console", "css", "database", "docker", "document", "eslint", "file", "folder", "folder-open", "font", "git",
        "html", "image", "javascript", "json", "laravel", "less", "license", "lock", "log", "markdown", "nodejs", "nuxt",
        "pdf", "php", "phpunit", "pnpm", "prettier", "react", "react_ts", "readme", "sass", "settings", "svg",
        "tailwindcss", "test-js", "test-ts", "toml", "tsconfig", "tune", "twig", "typescript", "typescript-def", "vite",
        "vue", "xml", "yaml", "yarn", "zip",
    ]
);

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = ICONS.iter().chain(FILE_ICONS).find(|(p, _)| *p == path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut all = gpui_kit::assets::Assets.list(path)?;
        all.extend(
            ICONS.iter().chain(FILE_ICONS).filter(|(p, _)| p.starts_with(path)).map(|(p, _)| SharedString::from(*p)),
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
        .unwrap_or("file-icons/file.svg")
}

#[allow(dead_code)] // used by the Claude panel
pub const ICON_GIT_BRANCH: &str = "icons/git-branch.svg";
pub const ICON_BRANCH: &str = "icons/branch.svg";
pub const ICON_CHEVRON_DOWN: &str = "icons/chevron-down.svg";
pub const ICON_CHEVRON_RIGHT: &str = "icons/chevron-right.svg";
pub const ICON_SEARCH: &str = "icons/search.svg";
pub const ICON_GEAR: &str = "icons/gear.svg";
pub const ICON_CLOSE: &str = "icons/close.svg";
pub const ICON_FOLDER: &str = "icons/folder.svg";
pub const ICON_MORE: &str = "icons/more.svg";
pub const ICON_CHECK: &str = "icons/check.svg";
// Bundled with gpui-kit's default Lucide set, not embedded here: served by the fallback in `load`.
pub const ICON_PANEL_LEFT_OPEN: &str = "icons/panel-left-open.svg";
pub const ICON_PANEL_LEFT_CLOSE: &str = "icons/panel-left-close.svg";
pub const ICON_PANEL_RIGHT_OPEN: &str = "icons/panel-right-open.svg";
pub const ICON_PANEL_RIGHT_CLOSE: &str = "icons/panel-right-close.svg";
pub const ICON_ARROW_LEFT: &str = "icons/arrow-left.svg";
pub const ICON_ARROW_RIGHT: &str = "icons/arrow-right.svg";
pub const ICON_REFRESH: &str = "icons/refresh-cw.svg";
pub const ICON_GLOBE: &str = "icons/globe.svg";
