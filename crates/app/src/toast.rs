//! A countdown on the notifications in the window (gpui-kit's `Notification`): every one closes by
//! itself after a while, and a thin bar along its bottom runs out until then, so it is clear when
//! it goes. The bar stops while the mouse is over the notification, which then stays open.
//!
//! gpui-kit's own autohide (5 s, without a bar) is switched off: its clock is private to the
//! notification list, so a bar could not follow it. [`Countdown::closes_after`] counts down itself
//! instead: the notification's `content` draws the bar, and a timer started on its first drawing
//! takes the time off, redraws it and dismisses the notification at zero. As gpui-kit's autohide,
//! it keeps counting while the window is in the background.
//!
//! Whether the mouse is over the card: the library gives the card no hover event, so the bar
//! measures where it is drawn (the bottom of the card's text) and takes the card's column from the
//! notification settings: the mouse is over it when it is in that column, above the card's bottom.
//! Cards above it in the stack count too; they would pause it anyway when the stack opens.
//!
//! A job that is still going has no countdown: [`working`] shows a spinner and stays until the
//! notification with the result takes its place.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::component::notification::Notification;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, Sizable as _};
use gpui_kit::*;

use crate::theme;

/// How long a plain notification stays.
pub(crate) const SHORT: Duration = Duration::from_secs(6);
/// How long one stays that has a button or an error to read.
pub(crate) const LONG: Duration = Duration::from_secs(12);

/// How often the countdown moves the bar (about 30 times a second).
const TICK: Duration = Duration::from_millis(33);
/// The bar's height.
const BAR_HEIGHT: f32 = 3.;

pub(crate) trait Countdown {
    /// Closes the notification after `show_for` (longer while the mouse is over it), with a bar
    /// that runs out until then. Replaces gpui-kit's autohide, also the "never" of a notification
    /// with a button.
    fn closes_after(self, show_for: Duration) -> Notification;
}

impl Countdown for Notification {
    fn closes_after(self, show_for: Duration) -> Notification {
        let clock = Rc::new(RefCell::new(Clock { left: show_for, started: false, paused: false, bottom: None }));
        self.autohide(false).content(move |_, window, cx| {
            if !std::mem::replace(&mut clock.borrow_mut().started, true) {
                start(clock.clone(), window, cx);
            }
            let (fraction, paused) = {
                let clock = clock.borrow();
                (clock.left.as_secs_f32() / show_for.as_secs_f32().max(f32::EPSILON), clock.paused)
            };
            let measured = clock.clone();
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
                .child(
                    canvas(move |bounds, _, _| measured.borrow_mut().bottom = Some(bounds.bottom()), |_, _, _, _| {})
                        .absolute()
                        .size_full(),
                )
                .into_any_element()
        })
    }
}

/// A notification for a job that is going on: a spinner where the icon is otherwise, no countdown.
/// It does not close by itself, so give it an [`Notification::id`] and always follow it with a
/// notification with the same id that tells how the job ended.
pub(crate) fn working(text: impl Into<SharedString>) -> Notification {
    let text = text.into();
    // The spinner is in the content: the library's own icon can not turn.
    Notification::new().autohide(false).content(move |_, _, _| {
        div()
            .flex()
            .items_center()
            .gap_3()
            .text_sm()
            .child(div().flex_none().child(Spinner::new().with_size(theme::px(16.)).color(theme::accent())))
            .child(div().flex_1().min_w_0().child(text.clone()))
            .into_any_element()
    })
}

/// Counts `clock` down until it runs out, then dismisses the notification. Ends by itself when
/// the notification is gone.
fn start(clock: Rc<RefCell<Clock>>, window: &mut Window, cx: &mut Context<Notification>) {
    cx.spawn_in(window, async move |note, cx| {
        let mut last = Instant::now();
        loop {
            cx.background_executor().timer(TICK).await;
            let running = note.update_in(cx, |note, window, cx| {
                let now = Instant::now();
                let mut clock = clock.borrow_mut();
                let hovered = clock.is_hovered(window, cx);
                let was_paused = std::mem::replace(&mut clock.paused, hovered);
                if !clock.paused {
                    clock.left = clock.left.saturating_sub(now - last);
                }
                last = now;
                if clock.left.is_zero() {
                    note.dismiss(window, cx);
                    return false;
                }
                // a paused bar stands still: draw it again only when it turns grey
                if !clock.paused || !was_paused {
                    cx.notify();
                }
                true
            });
            if !matches!(running, Ok(true)) {
                break;
            }
        }
    })
    .detach();
}

/// One notification's countdown.
struct Clock {
    left: Duration,
    /// Whether the timer runs.
    started: bool,
    /// The mouse is over the card: the time stands still.
    paused: bool,
    /// The bottom of the bar in the window, once drawn.
    bottom: Option<Pixels>,
}

impl Clock {
    /// Whether the mouse is over the card (or one above it in the stack).
    fn is_hovered(&self, window: &Window, cx: &App) -> bool {
        let Some(bottom) = self.bottom else {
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
        // The card's padding under its text (gpui-kit's `py_3p5`), and a little room.
        let below = window.rem_size() * 0.875 + px(4.);
        mouse.x >= left && mouse.x <= right && mouse.y <= bottom + below
    }
}
