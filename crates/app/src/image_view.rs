//! A picture opened from the file tree or Go to File, shown in a tab of its own instead of an
//! editor: fitted into the tab, or at a zoom with scrolling. A bar on top has the zoom controls,
//! the size and format of the picture and a button to open it in the system's own app.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, ImageInfo};

use crate::theme::{px, raw_px};
use crate::{assets, theme, ui};

/// The zoom steps of the zoom buttons, as a factor of the picture's own pixels.
const ZOOM_STEPS: &[f32] = &[0.1, 0.25, 0.33, 0.5, 0.67, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0, 12.0, 16.0];

pub struct ImageView {
    path: PathBuf,
    /// `None` while the file is being measured.
    info: Option<Result<ImageInfo, SharedString>>,
    /// `None`: fitted into the tab (small pictures at their own size). Else a factor of the
    /// picture's pixels; only offered once the dimensions are known.
    zoom: Option<f32>,
    /// The size the picture can take up when fitted, from the last layout (for the percentage
    /// Fit comes down to).
    area: Rc<Cell<Option<Size<Pixels>>>>,
    focus: FocusHandle,
    _load: Task<()>,
}

impl ImageView {
    pub fn new(path: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let read = path.clone();
        let load = cx.spawn_in(window, async move |this, cx| {
            let info = cx.background_spawn(async move { api::image_info(&read) }).await;
            this.update(cx, |this, cx| {
                this.info = Some(info.map_err(SharedString::from));
                cx.notify();
            })
            .ok();
        });
        Self { path, info: None, zoom: None, area: Rc::default(), focus: cx.focus_handle(), _load: load }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    fn dimensions(&self) -> Option<(usize, usize)> {
        self.info.as_ref()?.as_ref().ok()?.dimensions
    }

    /// The zoom shown in the bar: the set one, or what fitting comes down to (100% before the
    /// first layout). `None` while the dimensions are unknown.
    fn shown_zoom(&self) -> Option<f32> {
        let (w, h) = self.dimensions()?;
        if let Some(zoom) = self.zoom {
            return Some(zoom);
        }
        let Some(area) = self.area.get() else {
            return Some(1.0);
        };
        let fit = (f32::from(area.width) / w as f32).min(f32::from(area.height) / h as f32);
        Some(fit.clamp(0.01, 1.0))
    }

    fn step_zoom(&mut self, bigger: bool, current: f32, cx: &mut Context<Self>) {
        let next = if bigger {
            ZOOM_STEPS.iter().copied().find(|&z| z > current + 0.001).unwrap_or(*ZOOM_STEPS.last().unwrap())
        } else {
            ZOOM_STEPS.iter().rev().copied().find(|&z| z < current - 0.001).unwrap_or(ZOOM_STEPS[0])
        };
        self.zoom = Some(next);
        cx.notify();
    }

    fn set_zoom(&mut self, zoom: Option<f32>, cx: &mut Context<Self>) {
        self.zoom = zoom;
        cx.notify();
    }

    /// "1200 × 800 PNG · 24.5 kB"
    fn summary(&self) -> SharedString {
        let format = self.path.extension().map(|ext| ext.to_string_lossy().to_uppercase()).unwrap_or_default();
        match &self.info {
            None => format.into(),
            Some(Err(_)) => format.into(),
            Some(Ok(info)) => {
                let mut parts = Vec::new();
                if let Some((w, h)) = info.dimensions {
                    parts.push(format!("{w} × {h}"));
                }
                if !format.is_empty() {
                    parts.push(format);
                }
                let mut text = parts.join(" ");
                if !text.is_empty() {
                    text.push_str(" · ");
                }
                text.push_str(&file_size(info.bytes));
                text.into()
            }
        }
    }

    fn render_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let zoom = self.shown_zoom();
        let icon_button = |id: &'static str, icon: &'static str, enabled: bool| {
            ui::clickable(id)
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(22.))
                .rounded(theme::radius_row())
                .map(|b| if enabled { b.cursor_pointer().hover(|s| s.bg(theme::raised())) } else { b.opacity(0.4) })
                .child(ui::glyph(icon, px(13.), theme::text_soft()))
        };
        let segment = |id: &'static str, label: &'static str, active: bool, enabled: bool| {
            ui::clickable(id)
                .flex()
                .flex_none()
                .items_center()
                .h(px(22.))
                .px(px(8.))
                .rounded(theme::radius_row())
                .text_size(theme::font_small())
                .map(|b| {
                    if active {
                        b.bg(theme::raised()).text_color(theme::text())
                    } else if enabled {
                        b.cursor_pointer().text_color(theme::muted()).hover(|s| s.text_color(theme::text()))
                    } else {
                        b.text_color(theme::muted()).opacity(0.4)
                    }
                })
                .child(label)
        };
        let can_zoom = zoom.is_some();
        let open_path = self.path.clone();
        div()
            .h(px(32.))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(4.))
            .px(px(10.))
            .border_b_1()
            .border_color(theme::border())
            .child(icon_button("image-zoom-out", assets::ICON_ZOOM_OUT, can_zoom).when_some(zoom, |b, zoom| {
                b.on_click(cx.listener(move |this, _, _, cx| this.step_zoom(false, zoom, cx)))
            }))
            .child(
                div()
                    .w(px(44.))
                    .flex_none()
                    .text_center()
                    .text_size(theme::font_small())
                    .text_color(theme::text_soft())
                    .child(zoom.map(|z| format!("{:.0}%", z * 100.0)).unwrap_or_default()),
            )
            .child(icon_button("image-zoom-in", assets::ICON_ZOOM_IN, can_zoom).when_some(zoom, |b, zoom| {
                b.on_click(cx.listener(move |this, _, _, cx| this.step_zoom(true, zoom, cx)))
            }))
            .child(div().w(px(1.)).h(px(14.)).mx(px(4.)).bg(theme::border()))
            .child(segment("image-fit", "Fit", self.zoom.is_none(), true).on_click(cx.listener(|this, _, _, cx| this.set_zoom(None, cx))))
            .child(segment("image-actual", "1:1", self.zoom == Some(1.0), can_zoom).when(can_zoom, |b| {
                b.on_click(cx.listener(|this, _, _, cx| this.set_zoom(Some(1.0), cx)))
            }))
            .child(div().flex_1())
            .child(div().text_size(theme::font_small()).text_color(theme::muted()).truncate().child(self.summary()))
            .child(
                ui::clickable("image-open-external")
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(5.))
                    .h(px(22.))
                    .px(px(8.))
                    .ml(px(6.))
                    .rounded(theme::radius_row())
                    .cursor_pointer()
                    .text_size(theme::font_small())
                    .text_color(theme::text_soft())
                    .hover(|s| s.bg(theme::raised()))
                    .child(ui::glyph(assets::ICON_EXTERNAL, px(12.), theme::text_soft()))
                    .child("Open in Default App")
                    .on_click(move |_, _, cx| cx.open_with_system(&open_path)),
            )
    }
}

impl Focusable for ImageView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ImageView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bar = self.render_bar(cx);
        let padding = px(16.);
        // Measures the fitted picture's room; a new size shows a new Fit percentage.
        let (area, view) = (self.area.clone(), cx.entity_id());
        let measure = canvas(
            move |bounds, _, cx| {
                let room = size(bounds.size.width - padding * 2., bounds.size.height - padding * 2.);
                if area.replace(Some(room)) != Some(room) {
                    cx.notify(view);
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();

        let fallback = || {
            div().text_color(theme::muted()).text_size(theme::font_small()).child("This image could not be shown").into_any_element()
        };
        let body = match (&self.info, self.zoom, self.dimensions()) {
            (Some(Err(error)), _, _) => div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .p(px(24.))
                .text_color(theme::muted())
                .text_size(theme::font_small())
                .child(error.clone())
                .into_any_element(),
            (_, Some(zoom), Some((w, h))) => div()
                .id("image-area")
                .flex_1()
                .min_h_0()
                .overflow_scroll()
                .flex()
                .items_start()
                .child(
                    // Never narrower than the picture, so all of it can be scrolled to; centred
                    // while it is smaller than the tab.
                    div()
                        .flex_none()
                        .min_w(relative(1.))
                        .min_h(relative(1.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .p(padding)
                        .child(
                            img(self.path.clone())
                                .flex_none()
                                .w(raw_px(w as f32 * zoom))
                                .h(raw_px(h as f32 * zoom))
                                .with_fallback(fallback),
                        ),
                )
                .into_any_element(),
            _ => div()
                .relative()
                .flex_1()
                .min_h_0()
                .p(padding)
                .flex()
                .items_center()
                .justify_center()
                .child(img(self.path.clone()).size_full().object_fit(ObjectFit::ScaleDown).with_fallback(fallback))
                .child(measure)
                .into_any_element(),
        };
        div()
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .child(bar)
            .child(body)
    }
}

/// "812 B", "24.5 kB", "3.2 MB" (powers of 1000, as Finder shows them).
fn file_size(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{:.1} kB", bytes as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", bytes as f64 / 1e6),
        _ => format!("{:.1} GB", bytes as f64 / 1e9),
    }
}

#[cfg(test)]
mod tests {
    use super::file_size;

    #[test]
    fn file_sizes_read_like_finder() {
        assert_eq!(file_size(812), "812 B");
        assert_eq!(file_size(24_500), "24.5 kB");
        assert_eq!(file_size(3_210_000), "3.2 MB");
    }
}
