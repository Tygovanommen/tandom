//! The versions of a picture in a diff: next to each other, or above each other in the unified
//! layout, each in the view an image tab has. Zooming or moving one does the same to the other.
//! A new or deleted picture is shown alone.

use std::path::Path;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::component::diff::DiffMode;
use gpui_kit::*;
use tandom_core::api::{self, Version};

use super::{DiffSource, DiffView};
use crate::image_view::ImageView;
use crate::theme::{self, px};

/// Both versions as `load` read them; `None` for one that does not exist.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Loaded {
    pub old: Option<Vec<u8>>,
    pub new: Option<Vec<u8>>,
}

pub(super) struct Pictures {
    loaded: Loaded,
    old: Option<Entity<ImageView>>,
    new: Option<Entity<ImageView>>,
    _follow: Vec<Subscription>,
}

/// Whether the versions are shown as pictures. An SVG is text too: `as_text` shows that.
pub(super) fn is_picture(source: &DiffSource, as_text: bool) -> bool {
    // The content of a link is where it points.
    let link = || source.right == Version::WorkTree && std::fs::symlink_metadata(source.abs_path()).is_ok_and(|meta| meta.is_symlink());
    !as_text && api::is_image(Path::new(&source.path)) && !link()
}

/// Whether a picture can be read as text as well.
pub(super) fn has_text(path: &str) -> bool {
    Path::new(path).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
}

/// Reads both versions; together they are at most [`api::MAX_IMAGE_DIFF_BYTES`].
pub(super) fn load(source: &DiffSource) -> Result<Loaded, String> {
    let dir = &source.repo.dir;
    let old = api::git_file_bytes(dir, source.old_path(), &source.left, api::MAX_IMAGE_DIFF_BYTES).map_err(|e| e.message)?;
    let room = api::MAX_IMAGE_DIFF_BYTES - old.as_ref().map_or(0, |bytes| bytes.len() as u64);
    let new = api::git_file_bytes(dir, &source.path, &source.right, room).map_err(|e| e.message)?;
    if old.is_none() && new.is_none() {
        return Err(format!("{} exists in neither version.", source.path));
    }
    Ok(Loaded { old, new })
}

impl Pictures {
    /// The views of `loaded`. The ones of `before` stay when nothing changed; else the new ones
    /// take over where it was zoomed to.
    pub fn new(loaded: Loaded, source: &DiffSource, before: Option<Pictures>, cx: &mut Context<DiffView>) -> Self {
        let before = match before {
            Some(before) if before.loaded == loaded => return before,
            before => before,
        };
        let look = before.as_ref().and_then(|b| b.new.as_ref().or(b.old.as_ref())).and_then(|view| view.read(cx).look());
        let mut view = |path: &str, bytes: &Option<Vec<u8>>| {
            let (path, bytes) = (source.repo.dir.join(path), bytes.clone()?);
            let view = cx.new(|cx| ImageView::of_bytes(path, bytes, cx));
            if let Some(look) = look {
                view.update(cx, |view, cx| view.follow(look, cx));
            }
            Some(view)
        };
        let old = view(source.old_path(), &loaded.old);
        let new = view(&source.path, &loaded.new);
        let mut follow = Vec::new();
        if let (Some(old), Some(new)) = (&old, &new) {
            for (from, to) in [(old, new), (new, old)] {
                let to = to.clone();
                follow.push(cx.observe(from, move |_, from, cx| {
                    if let Some(look) = from.read(cx).look() {
                        to.update(cx, |to, cx| to.follow(look, cx));
                    }
                }));
            }
        }
        Pictures { loaded, old, new, _follow: follow }
    }

    pub fn has_both(&self) -> bool {
        self.old.is_some() && self.new.is_some()
    }

    /// What happened to the picture, for the toolbar.
    pub fn summary(&self) -> &'static str {
        match (&self.loaded.old, &self.loaded.new) {
            (None, _) => "New picture",
            (_, None) => "Deleted picture",
            (old, new) if old == new => "No differences",
            _ => "Changed picture",
        }
    }

    pub fn render(&self, source: &DiffSource, mode: DiffMode) -> AnyElement {
        let stacked = mode == DiffMode::Unified;
        let pane = |id: &'static str, version: &Version, view: &Entity<ImageView>| {
            div()
                .id(id)
                .flex_1()
                .min_w_0()
                .min_h_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .h(px(24.))
                        .px(px(12.))
                        .border_b_1()
                        .border_color(theme::border())
                        .text_size(theme::font_tiny())
                        .text_color(theme::muted())
                        .child(div().min_w_0().truncate().child(DiffSource::label(version))),
                )
                .child(div().flex_1().min_h_0().child(view.clone()))
        };
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .when(stacked, |body| body.flex_col())
            .children(self.old.as_ref().map(|view| pane("diff-picture-old", &source.left, view)))
            .when(self.has_both(), |body| {
                body.child(div().flex_none().bg(theme::border()).map(|line| if stacked { line.h(px(1.)).w_full() } else { line.w(px(1.)).h_full() }))
            })
            .children(self.new.as_ref().map(|view| pane("diff-picture-new", &source.right, view)))
            .into_any_element()
    }
}
