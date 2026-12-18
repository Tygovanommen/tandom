//! Animation helpers of the Claude panel. All of them are driven by GPUI's animation element or
//! by gpui-kit's value transitions, which ask for frames only while something moves: an idle
//! panel draws nothing.
//!
//! Reduced motion: GPUI's own flag (`App::reduce_motion`, set with `cx.set_reduce_motion(..)`)
//! is honoured by the library, and so is the [`ReduceMotion`] global, which the shell may set
//! (`cx.set_global(ReduceMotion(true))`) because `PanelContext` has no field for it. With either
//! set, every element is drawn in its final state at once.

use gpui_kit::base::motion::{transition, Interpolate, Transition};
use gpui_kit::*;

use super::tokens::{ENTER_TIME, FOLD_TIME, HOVER_TIME, PULSE_TIME};
use crate::theme::px;

/// Set by the shell to turn the panel's animations off: `cx.set_global(ReduceMotion(true))`.
/// Absent means `false`. Read on every render, so a change shows with the next redraw
/// (`cx.refresh_windows()` after setting it applies it at once).
#[allow(dead_code)] // constructed by the shell, not by the panel
pub struct ReduceMotion(pub bool);

impl Global for ReduceMotion {}

/// Whether animations are off, by GPUI's flag or by the shell's global.
pub fn reduced(cx: &App) -> bool {
    cx.reduce_motion() || cx.try_global::<ReduceMotion>().is_some_and(|reduce| reduce.0)
}

fn ease_out(t: f32) -> f32 {
    1. - (1. - t).powi(3)
}

fn name(key: &str, part: &str) -> ElementId {
    ElementId::Name(format!("{key}:{part}").into())
}

/// `colour` with no opacity: the resting state of a ghost button that hovers to `colour`.
pub fn clear(colour: Hsla) -> Hsla {
    Hsla { a: 0., ..colour }
}

const HOVERED: u8 = 1;
const PRESSED: u8 = 2;

/// Gives `element` a background that eases between `rest`, `hover` and `pressed` as the mouse
/// moves over it and presses it. `key` must be unique in the panel. Also eases when `rest`
/// itself changes (a tab that becomes the selected one).
pub fn interactive(
    element: Stateful<Div>,
    key: &str,
    rest: Hsla,
    hover: Hsla,
    pressed: Hsla,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let state = window.use_keyed_state(name(key, "pointer"), cx, |_, _| 0u8);
    let bits = *state.read(cx);
    let target = if bits & PRESSED != 0 {
        pressed
    } else if bits & HOVERED != 0 {
        hover
    } else {
        rest
    };
    let background = ease_colour(key, "bg", target, window, cx);
    let set = move |state: &Entity<u8>, mask: u8, on: bool, cx: &mut App| {
        state.update(cx, |bits, cx| {
            let next = if on { *bits | mask } else { *bits & !mask };
            if next != *bits {
                *bits = next;
                cx.notify();
            }
        });
    };
    let (on_hover, on_down, on_up) = (state.clone(), state.clone(), state);
    element
        .bg(background)
        .on_hover(move |hovered, _, cx| {
            // leaving also ends a press that is let go of elsewhere
            let mask = if *hovered { HOVERED } else { HOVERED | PRESSED };
            set(&on_hover, mask, *hovered, cx)
        })
        .on_mouse_down(MouseButton::Left, move |_, _, cx| set(&on_down, PRESSED, true, cx))
        .on_mouse_up(MouseButton::Left, move |_, _, cx| set(&on_up, PRESSED, false, cx))
}

/// The colour on its way to `target`: the first value is taken as it is, a later change eases
/// over [`HOVER_TIME`].
pub fn ease_colour(key: &str, part: &str, target: Hsla, window: &mut Window, cx: &mut App) -> Hsla {
    if reduced(cx) {
        return target;
    }
    transition(name(key, part), target, Transition::new(HOVER_TIME).ease(ease_out), window, cx)
}

/// The opacity of a control that shows only while the pointer is over the panel (the hide
/// button), as PhpStorm's tool window buttons: it fades to 1 while `hovered`, back to 0 after.
/// The app's `collapse::reveal` does the same for the other panels.
pub fn reveal(key: &str, hovered: bool, window: &mut Window, cx: &mut App) -> f32 {
    let target = if hovered { 1f32 } else { 0. };
    if reduced(cx) {
        return target;
    }
    transition(name(key, "reveal"), target, Transition::new(HOVER_TIME).ease(ease_out), window, cx)
}

/// `element` at the opacity [`reveal`] gave; fully faded it is hidden (it keeps its space, so
/// nothing moves, and cannot be clicked unseen).
pub fn revealed<E: Styled>(element: E, opacity: f32) -> E {
    if opacity <= 0. { element.invisible() } else { element.opacity(opacity) }
}

/// A length on its way to `target` over [`ENTER_TIME`] (the sliding tab underline).
pub fn ease_length(key: &str, part: &str, target: Pixels, window: &mut Window, cx: &mut App) -> Pixels {
    if reduced(cx) {
        return target;
    }
    transition(name(key, part), target, Transition::new(ENTER_TIME).ease(ease_out), window, cx)
}

/// A value on its way to `target` over [`FOLD_TIME`]: the height of a run of tool calls that
/// folds open or shut, its rows sliding up as calls come in, its chevron turning.
pub fn ease_fold<T: Interpolate + PartialEq + 'static>(key: &str, part: &str, target: T, window: &mut Window, cx: &mut App) -> T {
    if reduced(cx) {
        return target;
    }
    transition(name(key, part), target, Transition::new(FOLD_TIME).ease(ease_out), window, cx)
}

/// Fades `element` in while it rises by `rise`, once, when it first appears.
pub fn enter<E>(element: E, id: impl Into<ElementId>, rise: Pixels, cx: &App) -> AnyElement
where
    E: IntoElement + Styled + 'static,
{
    if reduced(cx) {
        return element.into_any_element();
    }
    let rise = f32::from(rise);
    element
        .with_animation(id, Animation::new(ENTER_TIME).with_easing(ease_out), move |element, t| {
            element.opacity(t).top(crate::theme::raw_px(rise * (1. - t)))
        })
        .into_any_element()
}

/// The surface of a popover, fading and rising in. Its shadow comes in late: GPUI fades each
/// primitive on its own, so a shadow under a half transparent surface would show through it.
pub fn enter_popover<E>(surface: E, id: impl Into<ElementId>, rise: Pixels, cx: &App) -> AnyElement
where
    E: IntoElement + Styled + 'static,
{
    if reduced(cx) {
        return surface.shadow(popover_shadow(1.)).into_any_element();
    }
    let rise = f32::from(rise);
    surface
        .with_animation(id, Animation::new(ENTER_TIME).with_easing(ease_out), move |surface, t| {
            surface.opacity(t).top(crate::theme::raw_px(rise * (1. - t))).shadow(popover_shadow(t * t * t))
        })
        .into_any_element()
}

fn popover_shadow(strength: f32) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: Hsla { h: 0., s: 0., l: 0., a: 0.4 * strength },
        offset: point(px(0.), px(8.)),
        blur_radius: px(24.),
        spread_radius: px(0.),
        inset: false,
    }]
}

/// A dot of the running indicator: its opacity swells and fades, `phase` (0..1) later than a dot
/// with phase 0. Runs only while it is on screen, at most 30 frames a second.
pub fn pulse(dot: Div, id: impl Into<ElementId>, phase: f32, cx: &App) -> AnyElement {
    if reduced(cx) {
        return dot.into_any_element();
    }
    dot.with_animation(id, Animation::new(PULSE_TIME).repeat().with_max_fps(30.), move |dot, t| {
        let at = (t - phase).rem_euclid(1.);
        let wave = 0.5 - 0.5 * (at * std::f32::consts::TAU).cos();
        dot.opacity(0.3 + 0.7 * wave)
    })
    .into_any_element()
}
