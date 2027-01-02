//! A picture opened from the file tree or Go to File, shown in a tab of its own instead of an
//! editor (and in a dialog for a picture the Claude panel shows: a tool row, an attachment): fitted into its area, or
//! at a zoom. A bar on top has the zoom controls, the size and format of the picture and a button
//! to open it in the system's own app.
//!
//! As in Preview: pinch, or Cmd (Ctrl) with the scroll wheel, zooms around the pointer; scrolling
//! or dragging moves a zoomed picture around; a double click toggles between fitted and actual
//! size at the clicked spot; Cmd+= / Cmd+- zoom and Cmd+0 fits.
//!
//! A diff shows the versions of a picture with this view too (`diff_view/pictures.rs`), from
//! their bytes, as an old version is not a file on disk.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::SystemTime;

use gpui_kit::component::WindowExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, ImageInfo};

use crate::access;
use crate::theme::{px, raw_px};
use crate::{assets, theme, ui};

actions!(image_view, [ZoomIn, ZoomOut, ZoomToFit]);

/// The key context of the view, for the zoom keys (see `main.rs`).
pub const KEY_CONTEXT: &str = "ImageView";

/// The zoom steps of the zoom buttons, as a factor of the picture's own pixels.
const ZOOM_STEPS: &[f32] = &[0.1, 0.25, 0.33, 0.5, 0.67, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0, 12.0, 16.0];
/// The range a pinch or Cmd+scroll can zoom in.
const MIN_ZOOM: f32 = 0.02;
const MAX_ZOOM: f32 = 32.0;
/// The room kept around a fitted picture.
const PADDING: f32 = 16.;
/// The picture's element id. An `img` without one keeps no state, so a GIF stays on its first frame.
const PICTURE_ID: &str = "image-picture";

/// What a view shows: the zoom (`None`: fitted) and which point of the picture is in the middle,
/// as a fraction of its size. Two versions of a picture follow each other with it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    zoom: Option<f32>,
    center: Point<f32>,
}

impl Look {
    /// Equal but for rounding.
    fn is_near(&self, other: &Look) -> bool {
        let near = |a: f32, b: f32| (a - b).abs() < 0.0001;
        match (self.zoom, other.zoom) {
            (None, None) => true,
            (Some(a), Some(b)) => near(a, b) && near(self.center.x, other.center.x) && near(self.center.y, other.center.y),
            _ => false,
        }
    }
}

pub struct ImageView {
    /// The file shown; for a picture in memory (`data`) only its name counts.
    path: PathBuf,
    /// The picture itself when it is not read from `path`.
    data: Option<Arc<Image>>,
    /// The file when it was last read.
    stamp: Option<(SystemTime, u64)>,
    /// `None` while the file is being measured.
    info: Option<Result<ImageInfo, SharedString>>,
    /// `None`: fitted into the area (small pictures at their own size). Else a factor of the
    /// picture's pixels; only offered once the dimensions are known.
    zoom: Option<f32>,
    /// The point of the picture (in its own pixels) at the middle of the area while zoomed.
    center: Point<f32>,
    /// Where the picture's area is in the window, from the last layout.
    area: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Where the pointer was at the last step of a drag that moves the picture.
    drag: Option<Point<Pixels>>,
    focus: FocusHandle,
    _load: Task<()>,
}

impl ImageView {
    pub fn new(path: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let load = Self::measure(path.clone(), window, cx);
        Self::with(path, None, None, load, cx)
    }

    fn measure(path: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            let info = cx.background_spawn(async move { api::image_info(&path) }).await;
            this.update(cx, |this, cx| {
                this.info = Some(info.map_err(SharedString::from));
                cx.notify();
            })
            .ok();
        })
    }

    /// Shows the file as it is now when it changed on disk.
    pub fn reload_if_stale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let stamp = stamp_of(&self.path);
        if self.data.is_some() || stamp.is_none() || stamp == self.stamp {
            return;
        }
        self.stamp = stamp;
        // the drawn picture is kept by its path
        self.source().remove_asset(cx);
        self._load = Self::measure(self.path.clone(), window, cx);
        cx.notify();
    }

    /// A picture held in memory: a version of the file `path` from git.
    pub fn of_bytes(path: PathBuf, bytes: Vec<u8>, cx: &mut Context<Self>) -> Self {
        let info = api::image_info_from_bytes(&bytes);
        let Some(format) = sniff_image_format(&bytes) else {
            return Self::with(path, None, Some(Err("This image could not be shown".into())), Task::ready(()), cx);
        };
        let image = Arc::new(Image::from_bytes(format, bytes));
        // drawn pictures stay in memory until they are let go
        image.claim_asset(cx);
        let drawn = image.clone();
        cx.on_release(move |_, cx| drawn.release_asset(cx)).detach();
        Self::with(path, Some(image), Some(Ok(info)), Task::ready(()), cx)
    }

    fn with(path: PathBuf, data: Option<Arc<Image>>, info: Option<Result<ImageInfo, SharedString>>, load: Task<()>, cx: &mut Context<Self>) -> Self {
        Self {
            stamp: if data.is_none() { stamp_of(&path) } else { None },
            path,
            data,
            info,
            zoom: None,
            center: Point::default(),
            area: Rc::default(),
            drag: None,
            focus: cx.focus_handle(),
            _load: load,
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    /// What is drawn.
    fn source(&self) -> ImageSource {
        match &self.data {
            Some(image) => image.clone().into(),
            None => self.path.clone().into(),
        }
    }

    /// See [`Look`]. `None` while the dimensions are unknown.
    pub fn look(&self) -> Option<Look> {
        let (w, h) = self.dimensions()?;
        let center = self.shown_center();
        Some(Look { zoom: self.zoom, center: point(center.x / w as f32, center.y / h as f32) })
    }

    /// Shows the same part at the same zoom as another view.
    pub fn follow(&mut self, look: Look, cx: &mut Context<Self>) {
        let (Some((w, h)), Some(own)) = (self.dimensions(), self.look()) else {
            return;
        };
        if own.is_near(&look) {
            return;
        }
        self.zoom = look.zoom;
        self.center = point(look.center.x * w as f32, look.center.y * h as f32);
        cx.notify();
    }

    fn dimensions(&self) -> Option<(usize, usize)> {
        self.info.as_ref()?.as_ref().ok()?.dimensions
    }

    /// The zoom a fitted picture comes down to: as big as the area allows, but never above its
    /// own size. `None` before the first layout or while the dimensions are unknown.
    fn fit_zoom(&self) -> Option<f32> {
        let (w, h) = self.dimensions()?;
        let area = self.area.get()?;
        let room = (f32::from(area.size.width) - 2. * PADDING, f32::from(area.size.height) - 2. * PADDING);
        Some((room.0 / w as f32).min(room.1 / h as f32).clamp(0.01, 1.0))
    }

    /// The zoom shown in the bar: the set one, or what fitting comes down to (100% before the
    /// first layout). `None` while the dimensions are unknown.
    fn shown_zoom(&self) -> Option<f32> {
        self.dimensions()?;
        Some(self.zoom.or_else(|| self.fit_zoom()).unwrap_or(1.0))
    }

    /// The point of the picture at the middle of the area: its own middle while fitted.
    fn shown_center(&self) -> Point<f32> {
        match (self.zoom, self.dimensions()) {
            (None, Some((w, h))) => point(w as f32 / 2., h as f32 / 2.),
            _ => self.center,
        }
    }

    /// Whether the zoomed picture is bigger than its area, so there is something to move to.
    fn can_pan(&self) -> bool {
        let (Some(zoom), Some((w, h)), Some(area)) = (self.zoom, self.dimensions(), self.area.get()) else {
            return false;
        };
        w as f32 * zoom > f32::from(area.size.width) || h as f32 * zoom > f32::from(area.size.height)
    }

    /// Keeps the zoomed picture over its area: a side smaller than the area is centred, a bigger
    /// one can not be moved past its edges.
    fn clamp_center(&mut self) {
        let (Some(zoom), Some((w, h)), Some(area)) = (self.zoom, self.dimensions(), self.area.get()) else {
            return;
        };
        let axis = |c: f32, len: f32, view: f32| {
            let half = view / (2. * zoom);
            if len <= 2. * half { len / 2. } else { c.clamp(half, len - half) }
        };
        self.center = point(
            axis(self.center.x, w as f32, f32::from(area.size.width)),
            axis(self.center.y, h as f32, f32::from(area.size.height)),
        );
    }

    /// Sets the zoom (`None`: fitted), keeping the picture's point under `anchor` (a window
    /// position; the middle of the area when `None`) where it is.
    fn zoom_to(&mut self, zoom: Option<f32>, anchor: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        let (Some(old), Some(area)) = (self.shown_zoom(), self.area.get()) else {
            self.zoom = zoom;
            cx.notify();
            return;
        };
        let old_center = self.shown_center();
        self.zoom = zoom.map(|zoom| zoom.clamp(MIN_ZOOM, MAX_ZOOM));
        if let Some(new) = self.zoom {
            let mid = area.center();
            let anchor = anchor.unwrap_or(mid);
            let off = point(f32::from(anchor.x - mid.x), f32::from(anchor.y - mid.y));
            self.center = point(
                old_center.x + off.x / old - off.x / new,
                old_center.y + off.y / old - off.y / new,
            );
            self.clamp_center();
        }
        self.drag = None;
        cx.notify();
    }

    /// Zooms by `factor` around `anchor` for a pinch or Cmd+scroll. These never make the picture
    /// smaller than fitted: getting there fits it again.
    fn zoom_by(&mut self, factor: f32, anchor: Point<Pixels>, cx: &mut Context<Self>) {
        let (Some(old), Some(fit)) = (self.shown_zoom(), self.fit_zoom()) else {
            return;
        };
        let new = old * factor;
        if new <= fit {
            if self.zoom.is_some_and(|zoom| zoom > fit) || factor > 1. {
                self.zoom_to(None, None, cx);
            }
            return;
        }
        self.zoom_to(Some(new), Some(anchor), cx);
    }

    /// Moves a zoomed picture by `delta` (window pixels; positive moves it right and down).
    fn pan(&mut self, delta: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(zoom) = self.zoom else {
            return;
        };
        let before = self.center;
        self.center = point(self.center.x - f32::from(delta.x) / zoom, self.center.y - f32::from(delta.y) / zoom);
        self.clamp_center();
        if self.center != before {
            cx.notify();
        }
    }

    fn step_zoom(&mut self, bigger: bool, cx: &mut Context<Self>) {
        let Some(current) = self.shown_zoom() else {
            return;
        };
        let next = if bigger {
            ZOOM_STEPS.iter().copied().find(|&z| z > current + 0.001).unwrap_or(*ZOOM_STEPS.last().unwrap())
        } else {
            ZOOM_STEPS.iter().rev().copied().find(|&z| z < current - 0.001).unwrap_or(ZOOM_STEPS[0])
        };
        self.zoom_to(Some(next), None, cx);
    }

    fn set_zoom(&mut self, zoom: Option<f32>, cx: &mut Context<Self>) {
        self.zoom_to(zoom, None, cx);
    }

    /// A double click: actual size (twice that for a picture that already fits at its own size)
    /// at the clicked spot, or back to fitted.
    fn toggle_zoom(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(fit) = self.fit_zoom() else {
            return;
        };
        if self.zoom.is_some() {
            self.zoom_to(None, None, cx);
        } else {
            self.zoom_to(Some(if fit < 0.999 { 1.0 } else { 2.0 }), Some(at), cx);
        }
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
                .aria_label(if icon == assets::ICON_ZOOM_IN { "Zoom in" } else { "Zoom out" })
                .unusable(!enabled)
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
                .role(Role::RadioButton)
                .aria_toggled(active.into())
                .unusable(!enabled)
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
            .child(icon_button("image-zoom-out", assets::ICON_ZOOM_OUT, can_zoom).when(can_zoom, |b| {
                b.on_click(cx.listener(|this, _, _, cx| this.step_zoom(false, cx)))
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
            .child(icon_button("image-zoom-in", assets::ICON_ZOOM_IN, can_zoom).when(can_zoom, |b| {
                b.on_click(cx.listener(|this, _, _, cx| this.step_zoom(true, cx)))
            }))
            .child(div().w(px(1.)).h(px(14.)).mx(px(4.)).bg(theme::border()))
            .child(segment("image-fit", "Fit", self.zoom.is_none(), true).on_click(cx.listener(|this, _, _, cx| this.set_zoom(None, cx))))
            .child(segment("image-actual", "1:1", self.zoom == Some(1.0), can_zoom).when(can_zoom, |b| {
                b.on_click(cx.listener(|this, _, _, cx| this.set_zoom(Some(1.0), cx)))
            }))
            .child(div().flex_1())
            .child(div().min_w_0().text_size(theme::font_small()).text_color(theme::muted()).truncate().child(access::text("image-summary", self.summary())))
            // an old version is not a file another app can open
            .when(self.data.is_none(), |bar| bar.child(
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
            ))
    }
}

/// When a file was last changed and how long it is.
fn stamp_of(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// Shows a picture in a dialog over the window. Escape, the close button or a click beside it
/// closes it.
pub fn open_dialog(path: PathBuf, name: SharedString, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| ImageView::new(path, window, cx));
    view.read(cx).focus_handle().focus(window, cx);
    let viewport = window.viewport_size();
    let width = (viewport.width * 0.8).min(px(1200.)).max(px(320.));
    let height = (viewport.height * 0.72).max(px(240.));
    window.open_dialog(cx, move |dialog, _, _| {
        ui::dialog(dialog)
            .title(name.clone())
            .w(width)
            .overlay_closable(true)
            .child(div().id("image-preview").test_support().h(height).min_h_0().child(view.clone()))
    });
}

impl Focusable for ImageView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ImageView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The area may have changed size since the picture was last moved.
        self.clamp_center();
        let bar = self.render_bar(cx);
        // Measures the picture's area; a new size shows a new Fit percentage. While a drag moves
        // the picture it follows the pointer outside the area as well, until the button is let go.
        let (area, view, weak, dragging) = (self.area.clone(), cx.entity_id(), cx.entity().downgrade(), self.drag.is_some());
        let measure = canvas(
            move |bounds, _, cx| {
                if area.replace(Some(bounds)) != Some(bounds) {
                    cx.notify(view);
                }
            },
            move |_, _, window, _| {
                if !dragging {
                    return;
                }
                let moved = weak.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    moved
                        .update(cx, |this, cx| {
                            let Some(last) = this.drag else {
                                return;
                            };
                            if event.pressed_button != Some(MouseButton::Left) {
                                this.drag = None;
                                cx.notify();
                                return;
                            }
                            this.drag = Some(event.position);
                            this.pan(event.position - last, cx);
                        })
                        .ok();
                });
                let released = weak.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                        released
                            .update(cx, |this, cx| {
                                if this.drag.take().is_some() {
                                    cx.notify();
                                }
                            })
                            .ok();
                    }
                });
            },
        )
        .absolute()
        .inset_0();

        let fallback = || {
            div().text_color(theme::muted()).text_size(theme::font_small()).child("This image could not be shown").into_any_element()
        };
        let padding = px(PADDING);
        let picture = match (&self.info, self.dimensions(), self.area.get(), self.shown_zoom()) {
            (Some(Err(error)), _, _, _) => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p(px(24.))
                .text_color(theme::muted())
                .text_size(theme::font_small())
                .child(error.clone())
                .into_any_element(),
            // Placed by hand, so zooming and moving are the same at every size.
            (_, Some((w, h)), Some(area), Some(zoom)) => {
                let center = self.shown_center();
                let left = f32::from(area.size.width) / 2. - center.x * zoom;
                let top = f32::from(area.size.height) / 2. - center.y * zoom;
                img(self.source())
                    .id(PICTURE_ID)
                    .absolute()
                    .left(raw_px(left))
                    .top(raw_px(top))
                    .w(raw_px(w as f32 * zoom))
                    .h(raw_px(h as f32 * zoom))
                    .with_fallback(fallback)
                    .into_any_element()
            }
            // Before the first layout or while the file is being measured.
            _ => div()
                .size_full()
                .p(padding)
                .flex()
                .items_center()
                .justify_center()
                .child(img(self.source()).id(PICTURE_ID).size_full().object_fit(ObjectFit::ScaleDown).with_fallback(fallback))
                .into_any_element(),
        };
        let can_pan = self.can_pan();
        let body = div()
            .id("image-area")
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .when(can_pan, |b| b.cursor(if self.drag.is_some() { CursorStyle::ClosedHand } else { CursorStyle::OpenHand }))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
                let delta = event.delta.pixel_delta(window.line_height());
                if event.modifiers.platform || event.modifiers.control {
                    // About 10% per notch of a wheel, smoothly on a trackpad.
                    let step = f32::from(if delta.y.abs() >= delta.x.abs() { delta.y } else { delta.x });
                    this.zoom_by((step * 0.005).clamp(-0.5, 0.5).exp(), event.position, cx);
                } else {
                    this.pan(delta, cx);
                }
            }))
            .on_pinch(cx.listener(|this, event: &PinchEvent, _, cx| this.zoom_by((1. + event.delta).max(0.1), event.position, cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    if event.click_count == 2 {
                        this.toggle_zoom(event.position, cx);
                    } else if this.can_pan() {
                        this.drag = Some(event.position);
                        cx.notify();
                    }
                }),
            )
            .child(picture)
            .child(measure);
        div()
            .track_focus(&self.focus)
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.step_zoom(true, cx)))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.step_zoom(false, cx)))
            .on_action(cx.listener(|this, _: &ZoomToFit, _, cx| this.set_zoom(None, cx)))
            .size_full()
            .flex()
            .flex_col()
            .child(bar)
            .child(body)
    }
}

/// The image format of `bytes` by their first bytes, as a file's extension and a
/// server's content type for an icon are often wrong or missing.
pub fn sniff_image_format(bytes: &[u8]) -> Option<ImageFormat> {
    let format = match bytes {
        [0x89, b'P', b'N', b'G', ..] => ImageFormat::Png,
        [0xFF, 0xD8, 0xFF, ..] => ImageFormat::Jpeg,
        [b'G', b'I', b'F', b'8', ..] => ImageFormat::Gif,
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => ImageFormat::Webp,
        [0, 0, 1, 0, ..] => ImageFormat::Ico,
        [b'I', b'I', 42, 0, ..] | [b'M', b'M', 0, 42, ..] => ImageFormat::Tiff,
        [b'B', b'M', ..] => ImageFormat::Bmp,
        _ => {
            let head = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]).to_ascii_lowercase();
            let head = head.trim_start_matches('\u{feff}').trim_start();
            if (head.starts_with("<svg") || head.starts_with("<?xml") || head.starts_with("<!--")) && head.contains("<svg") {
                ImageFormat::Svg
            } else {
                return None;
            }
        }
    };
    Some(format)
}

/// "812 B", "24.5 kB", "3.2 MB" (powers of 1000, as Finder shows them).
pub fn file_size(bytes: u64) -> String {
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
