//! Tandom's own desktop notification, as the Claude Code GUI plugin for PhpStorm does it: a small
//! card in a window of its own at the top right of the screen (where macOS shows its own), above
//! every other app and on every Space, that does not take the focus. It says which Claude session finished or needs the
//! user, or that Claude wrote a commit message, while Tandom is in the background; clicking it
//! brings Tandom to the front with that ticket and session (or its Commit view).
//!
//! The operating system's notifications are not used: macOS only shows them for a signed app
//! bundle the user allowed, so they stayed away for `cargo run`, and even when allowed they did
//! not reliably appear.
//!
//! One notification at a time: a newer one replaces it. It closes after [`SHOW_FOR`] (not while
//! the mouse is over it), when clicked or closed, and when Tandom's window comes to the front.
//! One that needs the user (Claude is stuck, an error) stays until then.

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::px;
use crate::theme::{self, WorkspaceAccent};
use crate::{assets, ui};

/// What a notification is about: where a click on it goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The ticket folder; empty for [`Place::Window`].
    pub dir: PathBuf,
    pub place: Place,
}

/// The part of the ticket a notification shows when clicked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// A Claude session: its key in the ticket's Claude panel.
    Session(u64),
    /// The Commit view, whose message Claude wrote.
    Commit,
    /// Just Tandom's window: it is about no ticket (a usage limit is almost reached).
    Window,
}

/// What a notification shows.
#[derive(Debug, Clone)]
pub struct Notice {
    /// The workspace: its name and colour, for the badge.
    pub badge: Option<(SharedString, WorkspaceAccent)>,
    pub title: SharedString,
    /// "workspace · ticket · session", with the reason Claude stopped when there is one.
    pub body: SharedString,
    pub target: Target,
    /// Stays until clicked or closed (Claude needs the user, an error).
    pub sticky: bool,
}

/// How long a notification that is not sticky stays (the plugin's 10 s).
const SHOW_FOR: Duration = Duration::from_secs(10);
/// The window's size at 100% zoom: the card plus room for its shadow.
const WIDTH: Pixels = gpui_kit::px(380.);
const HEIGHT: Pixels = gpui_kit::px(84.);
/// The distance to the edges of the screen's usable area (below the menu bar). Not zoomed.
const MARGIN: Pixels = gpui_kit::px(10.);

/// The notification on screen and where clicks go.
struct Notifier {
    clicks: async_channel::Sender<Target>,
    window: Option<AnyWindowHandle>,
    /// Counts notifications, so that the timer of a replaced one does not close its successor.
    serial: u64,
}

impl Global for Notifier {}

/// Sets up the notifier. Call once at start. Clicked notifications arrive on the returned
/// receiver.
pub fn init(cx: &mut App) -> async_channel::Receiver<Target> {
    let (clicks, receiver) = async_channel::unbounded();
    cx.set_global(Notifier { clicks, window: None, serial: 0 });
    receiver
}

/// Shows `notice` at the top right of `display` (the one Tandom's window is on), in place of
/// the notification on screen. Opens the window on a later turn of the loop.
pub fn show(notice: Notice, display: Option<DisplayId>, cx: &mut App) {
    cx.defer(move |cx| {
        close(cx);
        let Some(notifier) = cx.try_global::<Notifier>() else {
            return;
        };
        let serial = notifier.serial + 1;
        let clicks = notifier.clicks.clone();
        cx.global_mut::<Notifier>().serial = serial;
        let sticky = notice.sticky;
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds(display, cx))),
            display_id: display,
            titlebar: None,
            focus: false,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };
        // Not `gpui_kit::open_window`: under the UI test driver that gives every window the
        // driver's size (`GPUI_KIT_DRIVER_SIZE`), which made this a window as big as the app.
        let built = std::rc::Rc::new(std::cell::RefCell::new(None));
        let opened = cx.open_window(options, {
            let built = built.clone();
            move |window, cx| {
                // A window without a title bar still gets the traffic lights on macOS.
                #[cfg(target_os = "macos")]
                window.set_native_titlebar_visibility(false);
                let toast = cx.new(|_| Toast { notice, clicks, hovered: false });
                *built.borrow_mut() = Some(toast.clone());
                cx.new(|cx| gpui_kit::base::Root::new(toast, window, cx))
            }
        });
        cx.spawn(async move |cx| {
            let Ok(handle) = opened.await else {
                return;
            };
            let handle: AnyWindowHandle = handle.into();
            let Some(toast) = built.borrow_mut().take() else {
                return;
            };
            let current = cx.update(|cx| {
                let notifier = cx.global_mut::<Notifier>();
                // Replaced before it opened.
                if notifier.serial != serial {
                    return false;
                }
                notifier.window = Some(handle);
                true
            });
            if !current {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
                return;
            }
            if sticky {
                return;
            }
            // Wait, and longer while the mouse is over it.
            loop {
                cx.background_executor().timer(SHOW_FOR).await;
                let hovered = cx.update(|cx| toast.read(cx).hovered);
                if !hovered {
                    break;
                }
            }
            cx.update(|cx| {
                if cx.try_global::<Notifier>().is_some_and(|n| n.serial == serial) {
                    close(cx);
                }
            });
        })
        .detach();
    });
}

/// How long a closed notification's window lives on, hidden, before it is destroyed. See [`close`].
const REMOVE_AFTER: Duration = Duration::from_secs(2);

/// Closes the notification on screen, if any.
///
/// macOS: the window is hidden at once but destroyed only [`REMOVE_AFTER`] later. A click on the
/// notification makes its panel the key window and then activates Tandom; AppKit's Touch Bar
/// finder observes the key window (KVO) and drops that observation on a later display cycle.
/// When the panel was already deallocated by then, removing the observer throws and AppKit
/// aborts the app (`-[_NSTouchBarFinderObservation invalidate]`, seen on a MacBook Pro with a
/// Touch Bar). Kept alive until activation has settled, the observation is dropped normally.
pub fn close(cx: &mut App) {
    let Some(window) = cx.try_global::<Notifier>().and_then(|n| n.window) else {
        return;
    };
    cx.global_mut::<Notifier>().window = None;
    #[cfg(target_os = "macos")]
    {
        let _ = window.update(cx, |_, window, _| hide_native(window));
        cx.spawn(async move |cx| {
            cx.background_executor().timer(REMOVE_AFTER).await;
            let _ = window.update(cx, |_, window, _| window.remove_window());
        })
        .detach();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = window.update(cx, |_, window, _| window.remove_window());
}

/// Takes `window` off the screen without closing it (`orderOut:`).
#[cfg(target_os = "macos")]
fn hide_native(window: &Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return;
    };
    // SAFETY: GPUI's macOS window hands out its live content `NSView`; this runs on the main
    // thread inside a window update, while the window exists.
    let view: &objc2_app_kit::NSView = unsafe { handle.ns_view.cast().as_ref() };
    if let Some(ns_window) = view.window() {
        ns_window.orderOut(None);
    }
}

/// The top right corner of the usable area of `display` (or the primary display).
fn bounds(display: Option<DisplayId>, cx: &App) -> Bounds<Pixels> {
    let size = size(WIDTH * theme::zoom(), HEIGHT * theme::zoom());
    let Some(display) = display.and_then(|id| cx.find_display(id)).or_else(|| cx.primary_display()) else {
        return Bounds { origin: point(px(0.), px(0.)), size };
    };
    corner(display.visible_bounds(), size)
}

/// Where a window of `size` goes in the top right corner of `area`, [`MARGIN`] from its edges.
fn corner(area: Bounds<Pixels>, size: Size<Pixels>) -> Bounds<Pixels> {
    let origin = point(
        area.origin.x + area.size.width - size.width - MARGIN,
        area.origin.y + MARGIN,
    );
    Bounds { origin, size }
}

/// The notification's window content.
struct Toast {
    notice: Notice,
    clicks: async_channel::Sender<Target>,
    hovered: bool,
}

impl Render for Toast {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        theme::apply_rem_size(window);
        let notice = &self.notice;
        let card = ui::popup_surface()
            .id("desktop-notification")
            .flex_row()
            .items_start()
            .gap(px(10.))
            .size_full()
            .px(px(14.))
            .py(px(12.))
            .cursor_pointer()
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.hovered = *hovered;
                cx.notify();
            }))
            .on_click(cx.listener(|this, _, _, cx| {
                let _ = this.clicks.try_send(this.notice.target.clone());
                cx.defer(close);
            }))
            .when_some(notice.badge.clone(), |s, (name, accent)| s.child(crate::shell::small_badge(&name, accent)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().font_weight(FontWeight::SEMIBOLD).truncate().child(notice.title.clone()))
                    .child(
                        div().text_size(theme::font_small()).text_color(theme::text_soft()).line_clamp(2).text_ellipsis().child(notice.body.clone()),
                    ),
            )
            .child(
                ui::fade_row("desktop-notification-close", theme::border_input()).aria_label("Dismiss")
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(18.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .child(ui::glyph(assets::ICON_CLOSE, px(10.), theme::muted()))
                    .on_click(|_, _, cx| {
                        cx.stop_propagation();
                        // (not while this window is being updated)
                        cx.defer(close);
                    }),
            );
        // The window is transparent: the card's rounded corners and border are the edge.
        div().size_full().child(card)
    }
}

#[cfg(test)]
mod tests {
    use super::{corner, HEIGHT, WIDTH};
    use gpui_kit::{point, px, size, Bounds};

    #[test]
    fn sits_in_the_top_right_corner_of_the_usable_area() {
        // A 1440×900 screen with the menu bar (25) on top and the Dock (70) below.
        let area = Bounds { origin: point(px(0.), px(25.)), size: size(px(1440.), px(805.)) };
        let placed = corner(area, size(WIDTH, HEIGHT));
        assert_eq!(placed.origin, point(px(1440. - 380. - 10.), px(25. + 10.)));
        assert_eq!(placed.size, size(WIDTH, HEIGHT));
    }
}
