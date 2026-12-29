//! A countdown on the notifications in the window (gpui-kit's `Notification`): every one closes by
//! itself after a while, and a thin bar along its bottom runs out until then, so it is clear when
//! it goes. The bar stops while the mouse is over the notification, which then stays open, and while
//! the window is in the background, where nobody would see it.
//!
//! gpui-kit's own autohide (5 s, without a bar) is switched off: its clock is private to the
//! notification list, so a bar could not follow it. [`Countdown::closes_after`] counts down itself
//! instead: the notification's `content` draws the bar, and a timer started on its first drawing
//! takes the time off, redraws it and dismisses the notification at zero.
//!
//! Whether the mouse is over the card: the library gives the card no hover event, so the bar
//! measures where it is drawn (the bottom of the card's text) and takes the card's column from the
//! notification settings: the mouse is over it when it is in that column, above the card's bottom.
//! Cards above it in the stack count too; they would pause it anyway when the stack opens.
//!
//! A job that is still going has no countdown: [`working`] shows a spinner and stays until the
//! notification with the result takes its place. Neither has one that waits for the user
//! ([`Countdown::stays`]: there is an update).
//!
//! The shell's cards (`shell/cards.rs`) are in the same corner. They go below the notifications:
//! each of these measures where it ends, and [`shown_until`] gives the lowest.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use gpui_kit::component::notification::Notification;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, Sizable as _};
use gpui_kit::*;

use crate::theme;

/// How long a plain notification stays.
pub(crate) const SHORT: Duration = Duration::from_secs(8);
/// How long one stays that has a button or an error to read.
pub(crate) const LONG: Duration = Duration::from_secs(12);

/// How often the countdown moves the bar (about 30 times a second).
const TICK: Duration = Duration::from_millis(33);
/// How often a countdown that stands still looks whether it goes on.
const PAUSED_TICK: Duration = Duration::from_millis(150);
/// The bar's height.
const BAR_HEIGHT: f32 = 3.;

pub(crate) trait Countdown {
    /// Closes the notification after `show_for` (longer while the mouse is over it or the window is
    /// in the background), with a bar that runs out until then. Replaces gpui-kit's autohide, also the "never" of a notification
    /// with a button.
    fn closes_after(self, show_for: Duration) -> Notification;
    /// Keeps the notification until the user closes it. Its button has to dismiss it.
    fn stays(self) -> Notification;
}

/// Where a notification ends in the window: the bottom of its text, once drawn.
type Bottom = Rc<Cell<Option<Pixels>>>;

thread_local! {
    /// Of the notifications there are. One that is gone drops its own.
    static BOTTOMS: RefCell<Vec<Weak<Cell<Option<Pixels>>>>> = const { RefCell::new(Vec::new()) };
}

/// The bottom of the lowest notification in the window; `None` without any.
pub(crate) fn shown_until(window: &Window) -> Option<Pixels> {
    let lowest = BOTTOMS.with_borrow_mut(|all| {
        all.retain(|bottom| bottom.strong_count() > 0);
        all.iter().filter_map(|bottom| bottom.upgrade()?.get()).reduce(Pixels::max)
    });
    lowest.map(|bottom| bottom + card_padding(window))
}

/// The card's padding under its text (gpui-kit's `py_3p5`).
fn card_padding(window: &Window) -> Pixels {
    window.rem_size() * 0.875
}

/// `note` with its end measured for [`shown_until`], and forgotten when it closes.
fn measured(note: Notification) -> (Notification, Bottom) {
    let bottom = Bottom::default();
    BOTTOMS.with_borrow_mut(|all| all.push(Rc::downgrade(&bottom)));
    let closed = bottom.clone();
    let note = note.on_close(move |window, _| {
        closed.set(None);
        window.refresh();
    });
    (note, bottom)
}

/// Fills its (relative) parent, the last thing in a notification, and keeps its bottom.
fn measure(bottom: Bottom) -> impl IntoElement {
    canvas(
        move |bounds, _, cx| {
            // the cards below were placed before this was known: draw them again
            if bottom.replace(Some(bounds.bottom())) != Some(bounds.bottom()) {
                cx.refresh_windows();
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
}

impl Countdown for Notification {
    fn closes_after(self, show_for: Duration) -> Notification {
        let (note, bottom) = measured(self);
        let clock = Rc::new(RefCell::new(Clock { left: show_for, started: false, paused: false, bottom: bottom.clone() }));
        note.autohide(false).content(move |_, window, cx| {
            if !std::mem::replace(&mut clock.borrow_mut().started, true) {
                start(clock.clone(), window, cx);
            }
            let (fraction, paused) = {
                let clock = clock.borrow();
                (clock.left.as_secs_f32() / show_for.as_secs_f32().max(f32::EPSILON), clock.paused)
            };
            div()
                .relative()
                .w_full()
                .h(theme::px(BAR_HEIGHT))
                .mt(theme::px(8.))
                .rounded_full()
                .bg(theme::border_input())
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .h_full()
                        .w(relative(fraction))
                        .rounded_full()
                        .bg(if paused { theme::muted() } else { theme::accent() }),
                )
                .child(measure(bottom.clone()))
                .into_any_element()
        })
    }

    fn stays(self) -> Notification {
        let (note, bottom) = measured(self);
        note.autohide(false).content(move |_, _, _| div().relative().w_full().child(measure(bottom.clone())).into_any_element())
    }
}

/// A notification for a job that is going on: a spinner where the icon is otherwise, no countdown.
/// It does not close by itself, so give it an [`Notification::id`] and always follow it with a
/// notification with the same id that tells how the job ended.
pub(crate) fn working(text: impl Into<SharedString>) -> Notification {
    let text = text.into();
    // The spinner is in the content: the library's own icon can not turn.
    let (note, bottom) = measured(Notification::new());
    note.autohide(false).content(move |_, _, _| {
        div()
            .relative()
            .flex()
            .items_center()
            .gap_3()
            .text_sm()
            .child(div().flex_none().child(Spinner::new().with_size(theme::px(16.)).color(theme::accent())))
            .child(div().flex_1().min_w_0().child(text.clone()))
            .child(measure(bottom.clone()))
            .into_any_element()
    })
}

/// Counts `clock` down until it runs out, then dismisses the notification. Ends by itself when
/// the notification is gone.
fn start(clock: Rc<RefCell<Clock>>, window: &mut Window, cx: &mut Context<Notification>) {
    cx.spawn_in(window, async move |note, cx| {
        let mut last = Instant::now();
        let mut paused = false;
        loop {
            cx.background_executor().timer(if paused { PAUSED_TICK } else { TICK }).await;
            let still = note.update_in(cx, |note, window, cx| {
                let now = Instant::now();
                let mut clock = clock.borrow_mut();
                let pause = !window.is_window_active() || clock.is_hovered(window, cx);
                let was_paused = std::mem::replace(&mut clock.paused, pause);
                if !clock.paused {
                    clock.left = clock.left.saturating_sub(now - last);
                }
                last = now;
                if clock.left.is_zero() {
                    note.dismiss(window, cx);
                    return None;
                }
                // a paused bar stands still: draw it again only when it turns grey
                if !clock.paused || !was_paused {
                    cx.notify();
                }
                Some(clock.paused)
            });
            let Ok(Some(now_paused)) = still else {
                break;
            };
            paused = now_paused;
        }
    })
    .detach();
}

/// One notification's countdown.
struct Clock {
    left: Duration,
    /// Whether the timer runs.
    started: bool,
    /// The mouse is over the card, or the window in the background: the time stands still.
    paused: bool,
    /// The bottom of the bar.
    bottom: Bottom,
}

impl Clock {
    /// Whether the mouse is over the card (or one above it in the stack).
    fn is_hovered(&self, window: &Window, cx: &App) -> bool {
        let Some(bottom) = self.bottom.get() else {
            return false;
        };
        // The last position is kept when the mouse leaves the window.
        if !window.is_window_hovered() {
            return false;
        }
        let settings = &cx.theme().notification;
        let mouse = window.mouse_position();
        let right = window.viewport_size().width - settings.margins.right;
        let left = right - settings.width;
        // and a little room
        let below = card_padding(window) + px(4.);
        mouse.x >= left && mouse.x <= right && mouse.y <= bottom + below
    }
}
