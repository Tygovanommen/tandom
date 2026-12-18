//! Animation helpers of the Claude panel. All of them are driven by GPUI's animation element or
//! by gpui-kit's value transitions, which ask for frames only while something moves: an idle
//! panel draws nothing.
//!
//! Reduced motion: with GPUI's own flag (`App::reduce_motion`, set with
//! `cx.set_reduce_motion(..)`) every element is drawn in its final state at once.

use gpui_kit::base::motion::{transition, Interpolate, Transition};
use gpui_kit::*;

use super::tokens::{ENTER_TIME, FOLD_TIME, HOVER_TIME, PULSE_TIME};
use crate::theme::px;

/// Whether animations are off.
pub fn reduced(cx: &App) -> bool {
    cx.reduce_motion()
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

/// The colour on its way to `target`: the first value is taken as it is, a later change eases
/// over [`HOVER_TIME`].
pub fn ease_colour(key: &str, part: &str, target: Hsla, window: &mut Window, cx: &mut App) -> Hsla {
    if reduced(cx) {
        return target;
    }
    transition(name(key, part), target, Transition::new(HOVER_TIME).ease(ease_out), window, cx)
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

/// A round dot of `size` in `colour` whose opacity swells and fades over [`PULSE_TIME`]: the
/// running indicators. It is an SVG the window moves in the scene it already has, at most 30
/// frames a second, so no view renders again while it pulses; every dot shares one clock. With
/// reduced motion it stays lit.
pub fn pulse_dot(size: Pixels, colour: Hsla) -> Svg {
    let beat = TimedTransformation::new(PULSE_TIME)
        .from(Transformation::alpha(1.))
        .to(Transformation::alpha(0.3))
        .alternate()
        .with_easing(Easing::EaseInOut)
        .with_max_fps(30.);
    svg().path(crate::assets::ICON_DOT).size(size).flex_none().text_color(colour).with_timed_transformation(beat)
}
