//! Icons. The library's own icons (`IconName::*`, Lucide) come from `gpui_kit::assets::Assets`;
//! ours are SVG files in `crates/app/assets/icons/`, embedded at compile time and used with
//! `Icon::default().path("icons/<name>.svg")`.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

/// Add a line per SVG file. SVGs must use `currentColor`-style strokes/fills: GPUI paints them as
/// a mask in the element's text colour.
const ICONS: &[(&str, &[u8])] = &[("icons/git-branch.svg", include_bytes!("../assets/icons/git-branch.svg"))];

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = ICONS.iter().find(|(p, _)| *p == path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut all = gpui_kit::assets::Assets.list(path)?;
        all.extend(ICONS.iter().filter(|(p, _)| p.starts_with(path)).map(|(p, _)| SharedString::from(*p)));
        Ok(all)
    }
}

pub const ICON_GIT_BRANCH: &str = "icons/git-branch.svg";
