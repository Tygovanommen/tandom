//! Where the main window was: its display, position, size and whether it was full screen. Saved
//! in `<config dir>/workspaces-app/window.txt` while the window moves, and used to open the
//! window there again at the next start.
//!
//! The position is relative to the display (that is how GPUI reports and takes it). When that
//! display is gone, the window opens centred on the primary display with the saved size; a size
//! or position that no longer fits the display is shrunk and moved until it does.
//!
//! The format is one value per line, `key<TAB>value`: `display` (the display's UUID), `state`
//! (`windowed` or `fullscreen`) and `bounds` (`x y width height`).

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::*;
use ws_core::api::{self, AppState};

/// The main window's size when nothing is saved.
const DEFAULT_SIZE: Size<Pixels> = Size { width: px(1440.), height: px(900.) };

/// How long the window must be still before its place is written.
const SAVE_AFTER: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, PartialEq)]
pub struct Saved {
    /// The display's UUID: stable across restarts, unlike its id.
    pub display: String,
    pub fullscreen: bool,
    /// For a full screen window, its place before it went full screen.
    pub bounds: Bounds<Pixels>,
}

fn file() -> PathBuf {
    AppState::file().with_file_name("window.txt")
}

fn load() -> Option<Saved> {
    parse(&api::read_text(&file()).ok()?)
}

fn save(saved: &Saved) -> Result<(), String> {
    let path = file();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    api::write_text(&path, &format(saved))
}

pub fn format(saved: &Saved) -> String {
    let b = saved.bounds;
    format!(
        "display\t{}\nstate\t{}\nbounds\t{} {} {} {}\n",
        saved.display,
        if saved.fullscreen { "fullscreen" } else { "windowed" },
        b.origin.x.as_f32(),
        b.origin.y.as_f32(),
        b.size.width.as_f32(),
        b.size.height.as_f32(),
    )
}

pub fn parse(text: &str) -> Option<Saved> {
    let (mut display, mut fullscreen, mut bounds) = (None, false, None);
    for line in text.lines() {
        let Some((key, value)) = line.split_once('\t') else {
            continue;
        };
        match key {
            "display" if !value.is_empty() => display = Some(value.to_string()),
            "state" => fullscreen = value == "fullscreen",
            "bounds" => {
                let numbers: Vec<f32> =
                    value.split(' ').filter_map(|n| n.parse().ok()).filter(|n: &f32| n.is_finite()).collect();
                if let [x, y, w, h] = numbers[..] {
                    if w > 0. && h > 0. {
                        bounds = Some(Bounds::new(point(px(x), px(y)), size(px(w), px(h))));
                    }
                }
            }
            _ => {}
        }
    }
    Some(Saved { display: display?, fullscreen, bounds: bounds? })
}

/// `bounds` made to fit in `area`: shrunk when larger, then moved as little as possible to be
/// fully inside.
pub fn fit(bounds: Bounds<Pixels>, area: Bounds<Pixels>) -> Bounds<Pixels> {
    let size = size(bounds.size.width.min(area.size.width), bounds.size.height.min(area.size.height));
    let clamp = |value: Pixels, start: Pixels, room: Pixels| value.max(start).min(start + room);
    let origin = point(
        clamp(bounds.origin.x, area.origin.x, area.size.width - size.width),
        clamp(bounds.origin.y, area.origin.y, area.size.height - size.height),
    );
    Bounds::new(origin, size)
}

/// `size` (at most the area's size) centred in `area`.
fn centered(size: Size<Pixels>, area: Bounds<Pixels>) -> Bounds<Pixels> {
    let size = Size { width: size.width.min(area.size.width), height: size.height.min(area.size.height) };
    let origin = point(
        area.origin.x + (area.size.width - size.width) / 2.,
        area.origin.y + (area.size.height - size.height) / 2.,
    );
    Bounds::new(origin, size)
}

/// The display and bounds to open the main window with: where it was last time when that still
/// fits, otherwise centred on the primary display.
pub fn initial(cx: &App) -> (Option<DisplayId>, WindowBounds) {
    let saved = load();
    let display = saved.as_ref().and_then(|saved| {
        cx.displays().into_iter().find(|d| d.uuid().is_ok_and(|uuid| uuid.to_string() == saved.display))
    });
    match (saved, display) {
        (Some(saved), Some(display)) => {
            let bounds = fit(saved.bounds, display.visible_bounds());
            let bounds =
                if saved.fullscreen { WindowBounds::Fullscreen(bounds) } else { WindowBounds::Windowed(bounds) };
            (Some(display.id()), bounds)
        }
        (saved, _) => {
            let size = saved.map_or(DEFAULT_SIZE, |saved| saved.bounds.size);
            match cx.primary_display() {
                Some(primary) => (Some(primary.id()), WindowBounds::Windowed(centered(size, primary.visible_bounds()))),
                None => (None, WindowBounds::Windowed(Bounds::centered(None, size, cx))),
            }
        }
    }
}

fn snapshot(window: &Window, cx: &App) -> Option<Saved> {
    let display = window.display(cx)?.uuid().ok()?.to_string();
    let (fullscreen, bounds) = match window.window_bounds() {
        WindowBounds::Fullscreen(bounds) => (true, bounds),
        WindowBounds::Windowed(bounds) | WindowBounds::Maximized(bounds) => (false, bounds),
    };
    (bounds.size.width > px(0.) && bounds.size.height > px(0.)).then_some(Saved { display, fullscreen, bounds })
}

/// Saves the window's place whenever it moves or resizes (once it has been still for a moment),
/// and on quit.
pub fn remember<T: 'static>(window: &mut Window, cx: &mut Context<T>) {
    let latest: Rc<RefCell<Option<Saved>>> = Rc::default();
    let scheduled = Rc::new(Cell::new(false));
    {
        let latest = latest.clone();
        cx.observe_window_bounds(window, move |_, window, cx| {
            let Some(saved) = snapshot(window, cx) else {
                return;
            };
            *latest.borrow_mut() = Some(saved);
            if scheduled.replace(true) {
                return;
            }
            let (latest, scheduled) = (latest.clone(), scheduled.clone());
            cx.spawn(async move |_, cx| {
                cx.background_executor().timer(SAVE_AFTER).await;
                scheduled.set(false);
                let Some(saved) = latest.borrow_mut().take() else {
                    return;
                };
                cx.background_executor().spawn(async move { save(&saved) }).await.ok();
            })
            .detach();
        })
        .detach();
    }
    // A move just before quitting is still waiting for its timer.
    cx.on_app_quit(move |_, _| {
        if let Some(saved) = latest.borrow_mut().take() {
            save(&saved).ok();
        }
        async {}
    })
    .detach();
}

#[cfg(test)]
mod tests {
    // Not `super::*`: GPUI's `test` macro would replace the standard one.
    use super::{centered, fit, format, parse, Saved};
    use gpui_kit::{point, px, size, Bounds, Pixels};

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn round_trip_and_tolerates_junk() {
        let saved = Saved { display: "A1B2-C3".into(), fullscreen: true, bounds: rect(12., 40.5, 1440., 900.) };
        assert_eq!(parse(&format(&saved)), Some(saved.clone()));
        let windowed = Saved { fullscreen: false, ..saved.clone() };
        assert_eq!(parse(&format(&windowed)), Some(windowed));

        assert_eq!(parse(""), None);
        assert_eq!(parse("display\tX\n"), None, "no bounds");
        assert_eq!(parse("bounds\t1 2 3 4\n"), None, "no display");
        assert_eq!(parse("display\tX\nbounds\t1 2 3\n"), None, "too few numbers");
        assert_eq!(parse("display\tX\nbounds\t1 2 0 4\n"), None, "empty size");
        assert_eq!(parse("display\tX\nbounds\t1 2 NaN 4\n"), None);
        let junk = format!("nonsense\n\nwhat\tever\n{}", format(&saved));
        assert_eq!(parse(&junk), Some(saved));
    }

    #[test]
    fn fit_keeps_what_fits_and_fixes_what_does_not() {
        let area = rect(0., 25., 1920., 1055.);
        // Fits: unchanged.
        assert_eq!(fit(rect(100., 100., 1440., 900.), area), rect(100., 100., 1440., 900.));
        // Hangs off the right and bottom: moved back in.
        assert_eq!(fit(rect(1000., 600., 1440., 900.), area), rect(480., 180., 1440., 900.));
        // Above or left of the area: moved in.
        assert_eq!(fit(rect(-50., 0., 800., 600.), area), rect(0., 25., 800., 600.));
        // Larger than the area: shrunk to it.
        assert_eq!(fit(rect(10., 10., 2560., 1400.), area), area);
        // Was on a display further right (another coordinate space): ends up inside.
        assert_eq!(fit(rect(3000., 100., 1440., 900.), area), rect(480., 100., 1440., 900.));
    }

    #[test]
    fn centered_shrinks_to_the_area() {
        let area = rect(0., 25., 1512., 945.);
        assert_eq!(centered(size(px(1440.), px(900.)), area), rect(36., 47.5, 1440., 900.));
        assert_eq!(centered(size(px(2000.), px(1200.)), area), area);
    }
}
