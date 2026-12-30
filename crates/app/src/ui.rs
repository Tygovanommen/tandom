//! Small building blocks shared by the views: glyphs, popups, menu rows, buttons, check boxes
//! and scrollbars, all drawn from the tokens in `theme.rs`.

use std::f32::consts::TAU;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::base::motion::{transition, Transition};
use gpui_kit::component::dialog::Dialog;
use gpui_kit::component::menu::DropdownMenu;
use gpui_kit::component::plot::shape::{Arc, ArcData};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarHandle};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::text::TextViewStyle;
use gpui_kit::component::{Selectable, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::access::Explained as _;
use crate::access::Control;
use crate::theme::px;
use crate::{access, assets, theme};

/// An element with an id that can be clicked, hovered and styled. With the `driver` feature it
/// is also visible to the test driver (`click id:<id>`), without changing layout.
pub trait Clickable: IntoElement + Styled + ParentElement + InteractiveElement + StatefulInteractiveElement {}
impl<T: IntoElement + Styled + ParentElement + InteractiveElement + StatefulInteractiveElement> Clickable for T {}

/// A `div` with an id, registered with the test driver. With an `on_click` it is a control for
/// the keyboard and screen readers too (`access.rs`); give one without text an `aria_label`.
pub fn clickable(id: impl Into<ElementId>) -> Press {
    let id = id.into();
    Press { base: div().id(id.clone()), id, control: Control::default() }
}

/// [`clickable`] for a `base` that is laid out already (`h_flex()`).
pub fn press(id: impl Into<ElementId>, base: Div) -> Press {
    let id = id.into();
    Press { base: base.id(id.clone()), id, control: Control::default() }
}

/// See [`clickable`].
#[derive(IntoElement)]
pub struct Press {
    id: ElementId,
    base: Stateful<Div>,
    control: Control,
}

impl RenderOnce for Press {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        self.control.dress(self.base, &self.id, window, cx).test_support()
    }
}

/// Makes a wrapper around a `Stateful<Div>` (`base`) with a [`Control`] (`control`) build like a
/// `div`, noting on the way what a screen reader has to know.
macro_rules! control {
    ($name:ident) => {
        impl Styled for $name {
            fn style(&mut self) -> &mut StyleRefinement {
                self.base.style()
            }
        }

        impl ParentElement for $name {
            fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
                let control = &mut self.control;
                self.base.extend(elements.into_iter().map(|mut element| {
                    control.read(&mut element);
                    element
                }));
            }
        }

        impl InteractiveElement for $name {
            fn interactivity(&mut self) -> &mut Interactivity {
                self.base.interactivity()
            }
        }

        impl StatefulInteractiveElement for $name {
            fn role(mut self, role: Role) -> Self {
                self.control.role = Some(role);
                self.base = self.base.role(role);
                self
            }

            fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
                let label = label.into();
                self.control.name = Some(label.clone());
                self.base = self.base.aria_label(label);
                self
            }

            fn aria_description(mut self, about: impl Into<SharedString>) -> Self {
                self.control.about = Some(about.into()).filter(|about: &SharedString| !about.is_empty());
                self
            }

            fn on_click(mut self, listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
                self.control.clicks = true;
                self.base = self.base.on_click(listener);
                self
            }
        }

        // Not every kind of control needs each of these.
        #[allow(dead_code)]
        impl $name {
            /// Dimmed and without an `on_click`: said by a screen reader, skipped by Tab.
            pub fn unusable(mut self, unusable: bool) -> Self {
                self.control.disabled = unusable;
                self
            }

            /// What is given to a [`MenuTrigger`].
            pub fn opens_popover(mut self) -> Self {
                self.control.opens_popover = true;
                self
            }

            /// A control in a list that is walked with the arrow keys: not in the Tab order.
            pub fn in_list(mut self) -> Self {
                self.control.in_list = true;
                self
            }

            /// A row of such a list. `current` is the one the keyboard is on, in a list that has
            /// the focus.
            pub fn list_row(self, role: Role, name: impl Into<SharedString>, selected: bool, current: bool) -> Self {
                let row = self.in_list().role(role).aria_label(name).aria_selected(selected);
                if current {
                    row.aria_active_descendant().child(access::menu_target())
                } else {
                    row
                }
            }

            /// A tab of a tab strip.
            pub fn tab(self, name: impl Into<SharedString>, active: bool) -> Self {
                self.role(Role::Tab).aria_label(name).aria_selected(active)
            }
        }
    };
}

control!(Press);
control!(Fade);
control!(Toggle);

/// How long hover and press colours take to change.
pub const HOVER_FADE: Duration = Duration::from_millis(120);
/// How long menus, popovers and cards take to fade and rise in.
pub const POP_IN: Duration = Duration::from_millis(160);

type HoverListener = Rc<dyn Fn(bool, &mut Window, &mut App)>;

/// A clickable box whose background fades between its resting and its hover colour in
/// [`HOVER_FADE`] instead of jumping. It is a `div` with an id for everything else (children,
/// styles, `on_click`); use [`Fade::on_hover_change`] instead of `on_hover`, which the fade uses
/// itself.
///
/// The fade is a value transition of gpui-kit (`base::motion::transition`): frames are only
/// requested while a colour is changing, and with reduced motion it jumps.
#[derive(IntoElement)]
pub struct Fade {
    id: ElementId,
    base: Stateful<Div>,
    rest: Hsla,
    hover: Hsla,
    pressed: Option<Hsla>,
    on_hover: Option<HoverListener>,
    control: Control,
}

/// A [`Fade`] with the given resting and hover background.
pub fn fade(id: impl Into<ElementId>, rest: Hsla, hover: Hsla) -> Fade {
    let id = id.into();
    fade_on(div().id(id.clone()), id, rest, hover)
}

/// A [`Fade`] around an element that already has its id; `key` keeps the fade's state and must
/// be unique in the window (usually the element's id).
pub fn fade_on(base: Stateful<Div>, key: impl Into<ElementId>, rest: Hsla, hover: Hsla) -> Fade {
    Fade { base, id: key.into(), rest, hover, pressed: None, on_hover: None, control: Control::default() }
}

/// A [`Fade`] without a resting background (rows of lists and menus).
pub fn fade_row(id: impl Into<ElementId>, hover: Hsla) -> Fade {
    // The same colour with no alpha, so only the alpha changes on the way.
    fade(id, hover.opacity(0.), hover)
}

impl Fade {
    /// The background while the left button is held down on the box (it fades there too).
    pub fn pressed(mut self, color: Hsla) -> Self {
        self.pressed = Some(color);
        self
    }

    /// Called when the mouse enters (`true`) or leaves (`false`).
    pub fn on_hover_change(mut self, listener: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_hover = Some(Rc::new(listener));
        self
    }
}

const HOVERED: u8 = 1;
const PRESSED: u8 = 2;

impl RenderOnce for Fade {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        // Whether the mouse is over the box (and holds it down) lives in element state keyed by
        // the id; changing it re-renders the view the box is in.
        let pointer = window.use_keyed_state(self.id.clone(), cx, |_, _| 0u8);
        let bits = *pointer.read(cx);
        let target = match self.pressed {
            Some(pressed) if bits & PRESSED != 0 => pressed,
            _ if bits & HOVERED != 0 => self.hover,
            _ => self.rest,
        };
        // A box that never changes colour needs no transition; one with a press colour may
        // still change its resting colour (a tab that gets selected) and eases then.
        let color = if self.rest == self.hover && self.pressed.is_none() {
            self.rest
        } else {
            transition(self.id.clone(), target, Transition::new(HOVER_FADE), window, cx)
        };
        let set = |pointer: &Entity<u8>, mask: u8, on: bool, cx: &mut App| {
            pointer.update(cx, |bits, cx| {
                let next = if on { *bits | mask } else { *bits & !mask };
                if next != *bits {
                    *bits = next;
                    cx.notify();
                }
            });
        };
        let listener = self.on_hover;
        let hover_state = pointer.clone();
        self.control
            .dress(self.base, &self.id, window, cx)
            .bg(color)
            .on_hover(move |is_hovered, window, cx| {
                // Leaving also ends a press that is let go of elsewhere.
                let mask = if *is_hovered { HOVERED } else { HOVERED | PRESSED };
                set(&hover_state, mask, *is_hovered, cx);
                if let Some(listener) = &listener {
                    listener(*is_hovered, window, cx);
                }
            })
            .when(self.pressed.is_some(), |base| {
                let (down, up) = (pointer.clone(), pointer);
                base.on_mouse_down(MouseButton::Left, move |_, _, cx| set(&down, PRESSED, true, cx))
                    .on_mouse_up(MouseButton::Left, move |_, _, cx| set(&up, PRESSED, false, cx))
            })
            .test_support()
    }
}

/// A menu that fades and rises in, and that the keyboard can walk through (`access::menu`).
pub fn pop_menu(id: &'static str, surface: Div) -> impl IntoElement {
    access::menu(id, pop_in(id, surface))
}

/// Lets a menu, popover or card fade and rise in over [`POP_IN`]. `id` must stay the same while
/// the surface is on screen (the animation runs once per appearance). With reduced motion the
/// surface is simply there.
pub fn pop_in(id: impl Into<ElementId>, surface: Div) -> impl IntoElement {
    surface.relative().with_animation(id, Animation::new(POP_IN).with_easing(ease_out_quint()), |surface, t| {
        surface.opacity(t).top(px(4.) * (1. - t))
    })
}

/// A dialog's content fading in (the library slides the dialog frame itself).
pub fn fade_in(id: impl Into<ElementId>, content: Div) -> impl IntoElement {
    content.with_animation(id, Animation::new(POP_IN), |content, t| content.opacity(t))
}

/// How long work may take before the screen says it is going on ([`late`]): most reads are done
/// sooner, and a spinner that is gone again at once only flickers.
const LATE: Duration = Duration::from_millis(150);

/// How long it then takes to fade in.
const LATE_FADE: Duration = Duration::from_millis(120);

/// `content`, unseen for [`LATE`] and then fading in. It takes its room from the start, so nothing
/// moves. `id` must stay the same while the wait goes on. With reduced motion it is simply there.
pub fn late(id: impl Into<ElementId>, content: Div) -> impl IntoElement {
    let whole = LATE + LATE_FADE;
    let start = LATE.as_secs_f32() / whole.as_secs_f32();
    content.with_animation(id, Animation::new(whole), move |content, t| content.opacity(((t - start) / (1. - start)).clamp(0., 1.)))
}

/// The turning mark of work that is going on, `size` wide.
pub fn spinner(size: Pixels, colour: Hsla) -> Div {
    div().flex_none().child(Spinner::new().with_size(size).color(colour))
}

/// A line that says what is going on, after a spinner. For a read that is usually done at once,
/// take [`loading`].
pub fn working_line(text: impl Into<SharedString>, colour: Hsla) -> Div {
    div()
        .flex()
        .min_w_0()
        .items_center()
        .gap(px(7.))
        .text_color(colour)
        .child(spinner(px(12.), colour))
        .child(div().min_w_0().child(access::prose(text)))
}

/// What is being read, where its result will be: a [`working_line`] that comes [`late`].
pub fn loading(text: impl Into<SharedString>) -> impl IntoElement {
    late("loading", working_line(text, theme::muted()))
}

/// [`loading`] in small text.
pub fn loading_small(text: impl Into<SharedString>) -> Div {
    div().text_size(theme::font_small()).child(loading(text))
}

/// [`loading`] in the middle of a view that has nothing else to show yet.
pub fn loading_area(text: impl Into<SharedString>) -> Div {
    div().flex_1().flex().items_center().justify_center().p(px(24.)).child(loading(text))
}

/// An element id made of a name and a number: `row-12`.
pub fn eid(name: &str, ix: usize) -> ElementId {
    ElementId::Name(format!("{name}-{ix}").into())
}

/// A single-colour glyph from `assets/icons/`.
pub fn glyph(path: &'static str, size: Pixels, color: Hsla) -> Svg {
    svg().path(path).size(size).flex_none().text_color(color)
}

/// How long a Copy button shows that it copied after a click.
const COPIED_FOR: Duration = Duration::from_millis(1500);

/// The "Copied" feedback of one Copy button, kept with `use_keyed_state`.
#[derive(Default)]
pub struct CopyFeedback {
    shown: bool,
    /// Counts clicks, so the clear of an earlier click does not cut a later one short.
    click: u64,
}

impl CopyFeedback {
    /// Whether to show it now, and the number of clicks so far (to replay an animation).
    pub fn state(&self) -> (bool, u64) {
        (self.shown, self.click)
    }

    /// Puts `text` on the clipboard and shows the feedback for a moment.
    pub fn copy(feedback: &Entity<Self>, text: String, cx: &mut App) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        feedback.update(cx, |state, cx| {
            state.shown = true;
            state.click += 1;
            let click = state.click;
            cx.notify();
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(COPIED_FOR).await;
                let _ = this.update(cx, |state, cx| {
                    if state.click == click {
                        state.shown = false;
                        cx.notify();
                    }
                });
            })
            .detach();
        });
    }
}

/// How a code block in rendered Markdown looks, with room above the code for its language and
/// buttons, which otherwise cover the end of the first line where it is narrow.
pub fn block_style() -> TextViewStyle {
    TextViewStyle {
        code_block: StyleRefinement::default().pt(px(34.)).bg(theme::input_bg()).border_1().border_color(theme::border()).rounded(px(7.)),
        ..TextViewStyle::default()
    }
}

/// A button in the top right corner of a code block.
pub fn block_button(id: ElementId) -> Press {
    clickable(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.))
        .h(px(22.))
        .px(px(6.))
        .rounded(theme::radius_row())
        .cursor_pointer()
        .text_size(theme::font_tiny())
        .text_color(theme::text_soft())
        .hover(|s| s.bg(theme::border_input()).text_color(theme::text()))
}

/// The Copy button of a code block. `key` keeps its "Copied" feedback: unique in the window.
pub fn copy_block_button(id: ElementId, key: String, code: String, window: &mut Window, cx: &mut App) -> Press {
    let feedback = window.use_keyed_state(SharedString::from(key), cx, |_, _| CopyFeedback::default());
    let (copied, clicks) = feedback.read(cx).state();
    let button = block_button(id).aria_label("Copy this block").on_click(move |_, _, cx| CopyFeedback::copy(&feedback, code.clone(), cx));
    if copied {
        button.child(pop_in(
            // A new id per click replays the animation on a repeat click.
            eid("md-copied", clicks as usize),
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .text_color(theme::green_text())
                .child(glyph(assets::ICON_CHECK, px(12.), theme::green_text()))
                .child("Copied"),
        ))
    } else {
        button.child(glyph(assets::ICON_COPY, px(12.), theme::muted()))
    }
}

/// What a session, a check or a pull request is doing. Each has a shape of its own, so that it
/// can be told apart without its colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Working,
    NeedsYou,
    Done,
    Failed,
    Idle,
}

/// The shape of `status`. The one for work turns; with reduced motion it stands still.
pub fn status(status: Status, size: Pixels) -> Svg {
    let (path, color) = match status {
        Status::Working => (assets::STATUS_WORKING, theme::blue_text()),
        Status::NeedsYou => (assets::STATUS_NEEDS, theme::amber_text()),
        Status::Done => (assets::STATUS_DONE, theme::green_text()),
        Status::Failed => (assets::STATUS_FAILED, theme::red_text()),
        Status::Idle => (assets::STATUS_IDLE, theme::hsla(theme::LINE_NUMBER)),
    };
    let glyph = glyph(path, size, color);
    if status != Status::Working {
        return glyph;
    }
    glyph.with_timed_transformation(TimedTransformation::rotation(STATUS_TURN, Transformation::default()).with_max_fps(30.))
}

/// How long the shape of [`Status::Working`] takes for one turn.
const STATUS_TURN: Duration = Duration::from_millis(1100);

/// Two circles inside each other, each filled clockwise to its fraction in its colour, see
/// [`rings`].
#[derive(IntoElement)]
pub struct Rings {
    id: ElementId,
    /// The outer one first.
    parts: [(f64, Hsla); 2],
    size: Pixels,
}

/// Two circles inside each other, `size` wide: how much of two limits is used, the outer one first.
pub fn rings(id: impl Into<ElementId>, parts: [(f64, Hsla); 2], size: Pixels) -> Rings {
    Rings { id: id.into(), parts, size }
}

impl RenderOnce for Rings {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let [(outer, outer_color), (inner, inner_color)] = self.parts;
        let mut eased = |name: &'static str, fraction: f64| {
            transition((self.id.clone(), name), fraction.clamp(0., 1.) as f32, Transition::new(RING_FILL), window, cx).clamp(0., 1.)
        };
        let parts = [(eased("outer", outer), outer_color), (eased("inner", inner), inner_color)];
        let draw = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let radius = bounds.size.width.as_f32() / 2.;
                // Of the radius: a line of a quarter, a gap of a fifth, and the next line.
                let (line, step) = (radius * 0.25, radius * 0.45);
                for (ix, (fraction, color)) in parts.into_iter().enumerate() {
                    let outside = radius - step * ix as f32;
                    let arc = Arc::new().inner_radius(outside - line).outer_radius(outside);
                    arc.paint(&ArcData::new(&(), 0, 1., 0., TAU), color.opacity(0.22), &bounds, window);
                    if fraction > 0. {
                        arc.paint(&ArcData::new(&(), 1, fraction, 0., fraction * TAU), color, &bounds, window);
                    }
                }
            },
        );
        div().flex_none().size(self.size).child(draw.size_full())
    }
}

/// How long a circle of [`Rings`] takes to fill to a new fraction.
const RING_FILL: Duration = Duration::from_millis(200);

/// A small text button without a surface, for the lesser actions next to a [`button`].
pub fn ghost_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Fade {
    fade_row(id, theme::raised())
        .flex()
        .flex_none()
        .items_center()
        .h(px(28.))
        .px(px(12.))
        .rounded(theme::radius())
        .cursor_pointer()
        .text_color(theme::text_soft())
        .font_weight(FontWeight::MEDIUM)
        .child(label.into())
}

/// An icon button in a panel's bar.
pub fn tool_button(id: impl Into<ElementId>, icon: &'static str) -> Fade {
    fade_row(id, theme::raised())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(theme::tool_size())
        .rounded(theme::radius())
        .cursor_pointer()
        .child(glyph(icon, theme::tool_icon(), theme::muted()))
}

/// How long a busy refresh icon takes for one turn.
pub const SPIN_TURN: Duration = Duration::from_millis(800);

/// The turning icon of a Refresh button, so the user sees that a reload runs and when it is done.
/// [`Spin::start`] when the work starts, [`Spin::stop`] when it is done: the icon then finishes
/// the turn it is in, so a reload that takes a few milliseconds still shows one turn and the icon
/// comes to rest upright. With reduced motion the icon dims instead of turning.
#[derive(Default)]
pub struct Spin {
    since: Option<Instant>,
    /// Counts starts, so a stop that was waiting for the end of a turn leaves a new run alone.
    runs: usize,
}

impl Spin {
    pub fn start(&mut self) {
        self.runs += 1;
        self.since.get_or_insert_with(Instant::now);
    }

    /// Ends the spin at the end of its current turn. `spin` finds this `Spin` in the view again.
    pub fn stop<T: 'static>(&mut self, cx: &mut Context<T>, spin: fn(&mut T) -> &mut Spin) {
        let Some(since) = self.since else {
            return;
        };
        let runs = self.runs;
        let turn = SPIN_TURN.as_secs_f32();
        let rest = turn - since.elapsed().as_secs_f32() % turn;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs_f32(rest)).await;
            this.update(cx, |this, cx| {
                let spin = spin(this);
                if spin.runs == runs {
                    spin.since = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// `glyph`, turning while busy.
    pub fn icon(&self, id: impl Into<ElementId>, glyph: Svg, cx: &App) -> AnyElement {
        let Some(since) = self.since else {
            return glyph.into_any_element();
        };
        if cx.reduce_motion() {
            return glyph.opacity(0.45).into_any_element();
        }
        // The angle comes from the start time, not from the animation's own clock, so the stop
        // at the end of a turn lands upright.
        glyph
            .with_animation(id, Animation::new(SPIN_TURN).repeat(), move |glyph, _| {
                let turns = since.elapsed().as_secs_f32() / SPIN_TURN.as_secs_f32();
                glyph.with_transformation(Transformation::rotate(radians(turns.fract() * std::f32::consts::TAU)))
            })
            .into_any_element()
    }
}

/// A multi-colour file-type icon from `assets/file-icons/`.
pub fn file_icon(path: &'static str) -> Img {
    img(path).size(theme::icon_size()).flex_none()
}

/// The look of a menu, popover or card, without taking the mouse (hover cards).
pub fn popup_surface() -> Div {
    div()
        .flex()
        .flex_col()
        .p(px(6.))
        .rounded(px(10.))
        .bg(theme::raised())
        .border_1()
        .border_color(theme::border_popover())
        .shadow_lg()
        .text_color(theme::text())
        .text_size(theme::font_size())
}

/// The surface of a menu or popover: what is under it does not get the mouse.
pub fn popup() -> Div {
    popup_surface().occlude()
}

/// How high the list in a popup may get: `most`, or less in a low window (or at a high zoom),
/// where `rest` is what must stay free for all above and below the list. The list scrolls.
pub fn list_height(most: Pixels, rest: Pixels, window: &Window) -> Pixels {
    (window.viewport_size().height - rest).max(px(84.)).min(most)
}

/// The small heading at the top of a menu, on one line: a name too long for the menu is cut off.
pub fn menu_title(text: impl Into<SharedString>) -> Div {
    div().flex_none().truncate().px(px(10.)).pt(px(6.)).pb(px(4.)).text_size(theme::font_tiny()).font_weight(FontWeight::SEMIBOLD).text_color(theme::muted()).child(text.into())
}

/// The line between groups of menu rows.
pub fn menu_separator() -> Div {
    div().h(px(1.)).my(px(6.)).mx(px(4.)).flex_none().bg(theme::border_popover())
}

/// How high a row of a menu is.
pub fn menu_row_height() -> Pixels {
    px(30.)
}

/// One row of a menu. `selected` rows get the selection colour; the others fade in a hover
/// colour.
pub fn menu_row(id: impl Into<ElementId>, selected: bool) -> Fade {
    let row = if selected { fade(id, theme::selected_raised(), theme::selected_raised()) } else { fade_row(id, theme::border_input()) };
    row.flex()
        .flex_none()
        .items_center()
        .gap(px(9.))
        .h(menu_row_height())
        .px(px(10.))
        .rounded(theme::radius())
        .cursor_pointer()
        .role(Role::MenuItem)
        .aria_selected(selected)
}

/// A menu row that can not be used right now: dimmed, no hover, give it no `on_click`.
pub fn menu_row_disabled(id: impl Into<ElementId>) -> Fade {
    let nothing = gpui_kit::transparent_black();
    fade(id, nothing, nothing).flex().flex_none().items_center().gap(px(9.)).h(menu_row_height()).px(px(10.)).rounded(theme::radius()).opacity(0.45).role(Role::MenuItem).unusable(true)
}

/// The muted text at the right end of a menu row (a count, a shortcut).
pub fn menu_hint(text: impl Into<SharedString>) -> Div {
    div().flex_none().text_size(theme::font_small()).font_weight(FontWeight::NORMAL).text_color(theme::muted()).child(text.into())
}

/// What is in a row of a right-click menu: `label`, and `hint` at its right end (none when empty).
/// The label stays whole; a hint too long for the menu (a file name) is cut off.
fn menu_item_text(row: Fade, label: SharedString, hint: SharedString) -> Fade {
    if hint.is_empty() {
        return row.child(div().flex_1().min_w_0().truncate().child(label));
    }
    row.child(div().flex_none().child(label)).child(menu_hint(hint).flex_1().min_w_0().truncate().text_right())
}

/// The colours a workspace can have, a ring around the one that is `current`; a click gives `pick`
/// the name of the colour. The last dot is for a colour of the user's own: a click runs `custom`,
/// which folds the picker (`colour_picker.rs`) out or in. The dots' ids are `<id>-<colour>`, in
/// lower case.
pub fn colour_dots(
    id: &'static str,
    current: theme::WorkspaceAccent,
    pick: impl Fn(&'static str, &mut Window, &mut App) + 'static,
    custom: impl Fn(&mut Window, &mut App) + 'static,
) -> Div {
    let pick = Rc::new(pick);
    let dot = |name: &'static str, selected: bool| {
        clickable(SharedString::from(format!("{id}-{}", name.to_ascii_lowercase())))
            .flex()
            .items_center()
            .justify_center()
            .size(px(26.))
            .rounded_full()
            .border_2()
            .border_color(if selected { theme::text() } else { gpui_kit::transparent_black() })
            .cursor_pointer()
    };
    let own = current.is_custom();
    let last = dot("Custom", own)
        .aria_label("Custom colour")
        .aria_selected(own)
        .explain("Custom colour")
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(18.))
                .rounded_full()
                .bg(if own { theme::hsla(current.picked()) } else { theme::border_popover() })
                .child(glyph(assets::ICON_PLUS, px(10.), if own { current.badge_fg() } else { theme::text() })),
        )
        .on_click(move |_, window, cx| custom(window, cx));
    let dots = theme::ACCENTS.iter().map(move |accent| {
        let name = accent.name;
        let pick = pick.clone();
        dot(name, name == current.name)
            .role(Role::RadioButton)
            .aria_label(name)
            .aria_toggled((name == current.name).into())
            .explain(name)
            .child(div().size(px(18.)).rounded_full().bg(accent.color()))
            .on_click(move |_, window, cx| pick(name, window, cx))
    });
    div().flex().items_center().gap(px(4.)).children(dots).child(last)
}

/// A view with a right-click menu: what closes it (a click outside, a click on a row).
pub trait MenuOwner: Sized + 'static {
    fn close_menu(&mut self);
}

/// What a row of a [`context_menu`] does, run on the view after the menu is closed.
pub type MenuAction<V> = Box<dyn Fn(&mut V, &mut Window, &mut Context<V>)>;

/// A row of a right-click menu: `label`, `hint` at its right end (none when empty); a click
/// closes the menu and runs `action`.
pub fn menu_item<V: MenuOwner>(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    hint: impl Into<SharedString>,
    cx: &mut Context<V>,
    action: MenuAction<V>,
) -> Fade {
    let (label, hint) = (label.into(), hint.into());
    menu_item_text(menu_row(id, false).aria_label(label.clone()), label, hint)
        .on_click(cx.listener(move |this, _, window, cx| {
            this.close_menu();
            action(this, window, cx);
            cx.notify();
        }))
}

/// The rows of a right-click menu on a web address: open it as a click does (`open`: a
/// browser tab of the ticket, or the system browser, see [`links_in_app_browser`]), open it in
/// the default browser of the system (only when Open Link does not already), and copy it.
pub fn link_menu_rows<V: MenuOwner>(id: &'static str, url: &str, cx: &mut Context<V>, open: MenuAction<V>) -> Vec<Fade> {
    let mut rows = vec![menu_item((id, 0usize), "Open Link", "", cx, open)];
    if links_in_app_browser(cx) {
        let url = url.to_string();
        rows.push(menu_item((id, 1usize), "Open in Default Browser", "", cx, Box::new(move |_, _, cx| cx.open_url(&url))));
    }
    let url = url.to_string();
    rows.push(menu_item((id, 2usize), "Copy Link", "", cx, Box::new(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(url.clone())))));
    rows
}

/// A row of a right-click menu that can not be used right now, with why at its right end (none
/// when empty).
pub fn menu_item_disabled(id: impl Into<ElementId>, label: impl Into<SharedString>, why: impl Into<SharedString>) -> Fade {
    let (label, why) = (label.into(), why.into());
    menu_item_text(menu_row_disabled(id).aria_label(label.clone()).aria_description(why.clone()), label, why)
}

/// The surface of a right-click menu, `width` wide; a click outside it closes the menu.
pub fn menu_popup<V: MenuOwner>(width: Pixels, cx: &mut Context<V>) -> Div {
    popup()
        .w(width)
        .on_mouse_down_out(cx.listener(|this: &mut V, _, _, cx| {
            this.close_menu();
            cx.notify();
        }))
        // Only comes here when the keyboard opened the menu (`access::menu`).
        .on_key_down(cx.listener(|this: &mut V, event: &KeyDownEvent, _, cx| {
            if event.keystroke.key == "escape" {
                this.close_menu();
                cx.stop_propagation();
                cx.notify();
            }
        }))
}

/// A right-click menu (`menu`, usually a [`menu_popup`]) at `at`, over everything else and kept
/// inside the window.
pub fn context_menu(at: Point<Pixels>, priority: usize, menu: impl IntoElement) -> Deferred {
    // by its place, so that a second right-click elsewhere fades in again
    let id = SharedString::from(format!("context-menu-{}-{}", at.x.as_f32(), at.y.as_f32()));
    let menu = access::menu("context-menu", pop_in(id, div().child(menu)));
    deferred(anchored().position(at).snap_to_window_with_margin(px(8.)).child(menu)).with_priority(priority)
}

/// How a [`button`] looks.
#[derive(Clone, Copy, PartialEq)]
pub enum ButtonKind {
    /// Filled with the given accent colour, for the main action.
    Primary(Hsla),
    /// A quiet filled button.
    Secondary,
    /// Red text, for actions that delete something.
    Danger,
}

/// A text button, 28 px high. `disabled` buttons are dimmed and must not get an `on_click`.
/// The colour brightens on hover (120 ms) and the button dips slightly while pressed.
pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, kind: ButtonKind, disabled: bool) -> Fade {
    button_frame(id, kind, disabled).child(label.into())
}

/// A [`button`] with an icon before its label.
pub fn button_with_icon(id: impl Into<ElementId>, icon: &'static str, label: impl Into<SharedString>, kind: ButtonKind) -> Fade {
    button_frame(id, kind, false).gap(px(7.)).child(glyph(icon, px(12.), theme::text_soft())).child(label.into())
}

/// A [`button`] with a spinner where its label starts: the button that set a job going, saying
/// so while the job runs. Always disabled, since pressing it again would do nothing.
pub fn busy_button(id: impl Into<ElementId>, label: impl Into<SharedString>, kind: ButtonKind) -> Fade {
    let colour = match kind {
        ButtonKind::Primary(_) => theme::on_accent(),
        ButtonKind::Secondary => theme::text(),
        ButtonKind::Danger => theme::red_text(),
    };
    button_frame(id, kind, true)
        .gap(px(6.))
        .child(spinner(px(13.), colour))
        .child(label.into())
}

/// The button that sets a job going: a [`busy_button`] while the job runs, a [`button`] otherwise.
/// Like that one it must not get an `on_click` while it is `disabled` or `busy`.
pub fn job_button(id: impl Into<ElementId>, label: impl Into<SharedString>, kind: ButtonKind, disabled: bool, busy: bool) -> Fade {
    if busy { busy_button(id, label, kind) } else { button(id, label, kind, disabled) }
}

/// The look of a button without its contents, so a plain one and a busy one are the same button.
fn button_frame(id: impl Into<ElementId>, kind: ButtonKind, disabled: bool) -> Fade {
    let rest = match kind {
        ButtonKind::Primary(accent) => accent,
        ButtonKind::Secondary => theme::border_input(),
        ButtonKind::Danger => theme::danger_bg(),
    };
    let hover = if disabled { rest } else { theme::brighten(rest, 1.18) };
    fade(id, rest, hover)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(28.))
        .px(px(12.))
        .rounded(theme::radius())
        .text_size(theme::font_size())
        .map(|b| match kind {
            ButtonKind::Primary(_) => b.text_color(theme::on_accent()).font_weight(FontWeight::SEMIBOLD),
            ButtonKind::Secondary => b.text_color(theme::text()).font_weight(FontWeight::MEDIUM),
            ButtonKind::Danger => b.text_color(theme::red_text()).font_weight(FontWeight::MEDIUM),
        })
        .map(|b| {
            if disabled {
                b.opacity(0.45).unusable(true)
            } else {
                b.cursor_pointer().active(|s| s.opacity(0.82))
            }
        })
}

/// The Cancel button of a dialog: closes it. Dimmed and not clickable while `busy`.
pub fn cancel_button(id: impl Into<ElementId>, label: impl Into<SharedString>, busy: bool) -> Fade {
    fade_row(id, theme::raised())
        .flex()
        .flex_none()
        .items_center()
        .h(px(28.))
        .px(px(12.))
        .rounded(theme::radius_row())
        .text_color(theme::text_soft())
        .child(label.into())
        .map(|b| if busy { b.opacity(0.45).unusable(true) } else { b.cursor_pointer().on_click(|_, window, cx| window.close_dialog(cx)) })
}

/// The row of buttons at the bottom of a dialog, right-aligned, starting with `cancel` (usually
/// a [`cancel_button`]). Add the other buttons as children.
pub fn dialog_footer(cancel: impl IntoElement) -> Div {
    div().flex().justify_end().gap(px(8.)).mt(px(4.)).mx(-dialog_padding()).px(dialog_padding()).pt(px(12.)).border_t_1().border_color(theme::border()).child(cancel)
}

/// The space between the edge of a dialog and what is in it.
pub fn dialog_padding() -> Pixels {
    px(20.)
}

/// The look every dialog starts from. Dialogs draw outside the shell, so they don't inherit its
/// text size.
pub fn dialog(dialog: Dialog) -> Dialog {
    dialog.text_size(theme::font_size()).p(dialog_padding()).pt(px(16.)).pb(px(12.)).rounded(px(12.))
}

/// A path with the home folder as `~`.
pub fn short_path(path: &std::path::Path) -> String {
    match dirs::home_dir().and_then(|home| path.strip_prefix(home).ok().map(|rest| rest.display().to_string())) {
        Some(rest) if rest.is_empty() => "~".to_string(),
        Some(rest) => format!("~/{rest}"),
        None => path.display().to_string(),
    }
}

/// The parts of a dialog under its title, one under the other.
pub fn dialog_body() -> Div {
    div().flex().flex_col().gap(px(16.)).pt(px(6.))
}

/// A row of a [`rows_box`]: a repo, a file.
pub fn box_row() -> Div {
    div().flex().items_center().gap(px(10.)).min_h(px(46.)).px(px(12.)).py(px(6.))
}

/// A bordered box of rows, with a line between them.
pub fn rows_box(rows: impl IntoIterator<Item = AnyElement>) -> Div {
    div()
        .flex()
        .flex_col()
        .rounded(theme::radius_panel())
        .border_1()
        .border_color(theme::border())
        .children(rows.into_iter().enumerate().map(|(ix, row)| div().when(ix > 0, |d| d.border_t_1().border_color(theme::border())).child(row)))
}

type ConfirmRun = Rc<dyn Fn(&mut Window, &mut App)>;

/// A dialog that asks before doing something: a title, a line of text and a row of buttons,
/// Cancel first. Every other button closes the dialog, then runs its action. A click beside the
/// dialog does not close it. Build it with [`confirm`], open it with [`Confirm::open`].
pub struct Confirm {
    title: SharedString,
    text: SharedString,
    width: Pixels,
    cancel: (ElementId, SharedString),
    actions: Vec<(ElementId, SharedString, ButtonKind, ConfirmRun)>,
}

/// A [`Confirm`] dialog 460 px wide whose Cancel button has the id `cancel_id`.
pub fn confirm(title: impl Into<SharedString>, text: impl Into<SharedString>, cancel_id: impl Into<ElementId>) -> Confirm {
    Confirm { title: title.into(), text: text.into(), width: px(460.), cancel: (cancel_id.into(), "Cancel".into()), actions: Vec::new() }
}

impl Confirm {
    pub fn width(mut self, width: Pixels) -> Self {
        self.width = width;
        self
    }

    /// Another label for the Cancel button ("Keep open").
    pub fn cancel_label(mut self, label: impl Into<SharedString>) -> Self {
        self.cancel.1 = label.into();
        self
    }

    /// A button after Cancel: it closes the dialog and runs `run`.
    pub fn action(
        mut self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        kind: ButtonKind,
        run: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.actions.push((id.into(), label.into(), kind, Rc::new(run)));
        self
    }

    pub fn open(self, window: &mut Window, cx: &mut App) {
        let this = Rc::new(self);
        window.open_dialog(cx, move |dialog, _, _| {
            let buttons = this.actions.iter().map(|(id, label, kind, run)| {
                let run = run.clone();
                button(id.clone(), label.clone(), *kind, false).on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    run(window, cx);
                })
            });
            self::dialog(dialog).title(this.title.clone()).w(this.width).overlay_closable(false).child(
                dialog_body()
                    .child(div().text_color(theme::text_soft()).child(this.text.clone()))
                    .child(dialog_footer(cancel_button(this.cancel.0.clone(), this.cancel.1.clone(), false)).children(buttons)),
            )
        });
    }
}

/// The label above a field of a dialog.
pub fn field_label(text: impl Into<SharedString>) -> Div {
    div().font_weight(FontWeight::MEDIUM).child(text.into())
}

/// The red line under a form that says what went wrong.
pub fn error_text(text: impl Into<SharedString>) -> Div {
    div().text_size(theme::font_small()).text_color(theme::red_text()).child(access::prose(text))
}

/// The sunken, bordered box of a list or a search field inside a dialog or panel.
pub fn well() -> Div {
    div().rounded(theme::radius()).bg(theme::input_bg()).border_1().border_color(theme::border_input())
}

/// A square button with an icon, 28 px (removing a row, picking a folder). `disabled` buttons are
/// dimmed and must not get an `on_click`.
pub fn icon_button(id: impl Into<ElementId>, icon: &'static str, disabled: bool) -> Fade {
    fade(id, theme::border_input(), if disabled { theme::border_input() } else { theme::border_popover() })
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(28.))
        .rounded(theme::radius())
        .map(|b| if disabled { b.opacity(0.45).unusable(true) } else { b.cursor_pointer().active(|s| s.opacity(0.82)) })
        .child(glyph(icon, px(14.), theme::text_soft()))
}

/// The round mark of a radio button: a ring, filled in the middle while `on`.
pub fn radio_mark(on: bool) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(16.))
        .rounded_full()
        .border_1()
        .border_color(if on { theme::text() } else { theme::border_popover() })
        .bg(theme::input_bg())
        .when(on, |r| r.child(div().size(px(8.)).rounded_full().bg(theme::text())))
}

/// A small quiet button for inside rows and cards (24 px high).
pub fn small_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Fade {
    fade(id, theme::border_input(), theme::border_popover())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(24.))
        .px(px(10.))
        .rounded(theme::radius_row())
        .cursor_pointer()
        .active(|s| s.opacity(0.82))
        .child(label.into())
}

/// The minus or the plus (`up`) of a [`stepper`]. It must not get an `on_click` when not `enabled`.
pub fn step_button(id: impl Into<ElementId>, up: bool, enabled: bool) -> Fade {
    fade_row(id, theme::raised())
        .aria_label(if up { "Bigger" } else { "Smaller" })
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(28.))
        .rounded(theme::radius_row())
        .cursor_pointer()
        .child(glyph(if up { assets::ICON_PLUS } else { assets::ICON_MINUS }, px(12.), theme::text_soft()))
        .when(!enabled, |b| b.opacity(0.4).unusable(true))
}

/// A size between a minus and a plus, in one box.
pub fn stepper(minus: Fade, value: impl IntoElement, plus: Fade) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .rounded(theme::radius())
        .border_1()
        .border_color(theme::border_input())
        .bg(theme::input_bg())
        .child(minus)
        .child(value)
        .child(plus)
}

/// A [`small_button`] whose job is running: dimmed, with a spinner. It must not get an `on_click`.
pub fn busy_small_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Fade {
    fade(id, theme::border_input(), theme::border_input())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .h(px(24.))
        .px(px(10.))
        .rounded(theme::radius_row())
        .opacity(0.6)
        .unusable(true)
        .child(spinner(px(11.), theme::text()))
        .child(label.into())
}

/// An on/off switch with its label to the left; the whole row is the click target. The knob
/// slides and the track changes colour in [`HOVER_FADE`].
#[derive(IntoElement)]
pub struct Toggle {
    id: ElementId,
    base: Stateful<Div>,
    on: bool,
    control: Control,
}

pub fn toggle(id: impl Into<ElementId>, on: bool) -> Toggle {
    let id = id.into();
    Toggle { base: div().id(id.clone()).aria_toggled(on.into()), id, on, control: Control::default() }.role(Role::Switch)
}

impl RenderOnce for Toggle {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let policy = || Transition::new(HOVER_FADE);
        let track = transition(self.id.clone(), if self.on { theme::text() } else { theme::border_popover() }, policy(), window, cx);
        let knob_x = transition(self.id.clone(), if self.on { px(16.) } else { px(2.) }, policy(), window, cx);
        self.control
            .dress(self.base, &self.id, window, cx)
            .flex()
            .items_center()
            .gap(px(12.))
            .min_h(px(28.))
            .cursor_pointer()
            .child(
                div().relative().flex_none().w(px(32.)).h(px(18.)).rounded_full().bg(track).child(
                    div()
                        .absolute()
                        .top(px(2.))
                        .left(knob_x)
                        .size(px(14.))
                        .rounded_full()
                        .bg(if self.on || theme::is_light() { theme::panel() } else { theme::text_soft() }),
                ),
            )
            .test_support()
    }
}

/// The square mark of a checkbox: filled, with a tick, while `on`.
pub fn checkbox_mark(checked: bool) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(16.))
        .rounded(px(4.))
        .border_1()
        .map(|b| {
            if checked {
                b.bg(theme::text()).border_color(theme::text()).child(glyph(assets::ICON_CHECK, px(12.), theme::panel()))
            } else {
                b.bg(theme::input_bg()).border_color(theme::border_popover())
            }
        })
}

/// A check box with a label to its right. The whole row is the click target.
pub fn checkbox(id: impl Into<ElementId>, checked: bool, name: impl Into<SharedString>, label: impl IntoElement) -> Press {
    clickable(id)
        .role(Role::CheckBox)
        .aria_label(name)
        .aria_toggled(checked.into())
        .flex()
        .items_center()
        .gap(px(8.))
        .h(theme::row_height())
        .cursor_pointer()
        .child(checkbox_mark(checked))
        .child(label)
}

/// The scrollbar used everywhere: a 6 px thumb that grows to 8 px while the mouse is on it.
/// Put it as the last child of a `relative()` parent of the scrolling element.
pub fn scrollbar<H: ScrollbarHandle + Clone>(handle: &H, vertical: bool) -> Scrollbar {
    slim_track(if vertical { Scrollbar::vertical(handle) } else { Scrollbar::horizontal(handle) })
}

/// The thumb (colours, sizes, the growing) stays the library's own, so it is the same as in the views
/// that draw their own scrollbar (the chat, the read-only diff). Only the invisible track is narrower
/// than its 16 px: 4 px inset and the 8 px thumb, so it covers less of the rows below it.
fn slim_track(bar: Scrollbar) -> Scrollbar {
    bar.styles(|styles| {
        styles.track(|style| style.width(px(12.))).track_hover(|style| style.width(px(12.))).track_active(|style| style.width(px(12.)))
    })
}

/// Draws a code editor's scrollbars in the same style
/// (`editor_state.set_scrollbar_renderer(Some(ui::editor_scrollbars()))`).
pub fn editor_scrollbars() -> gpui_kit::base::input::EditorScrollbarRenderer {
    std::rc::Rc::new(|context, _window, _cx| {
        let (axis, placement) = (context.axis(), context.placement());
        slim_track(Scrollbar::new(&context).axis(axis).placement(placement)).into_any_element()
    })
}

/// The two letters on a workspace badge: the first two characters, upper case.
pub fn initials(name: &str) -> SharedString {
    name.chars().filter(|c| c.is_alphanumeric()).take(2).flat_map(char::to_uppercase).collect::<String>().into()
}

/// A key of text fields for hints: "⌘C" on macOS, "Ctrl+C" elsewhere. The keys of commands are in
/// `keys::hint`, since the user can change them.
pub fn shortcut(key: &str) -> SharedString {
    if cfg!(target_os = "macos") {
        format!("⌘{key}").into()
    } else {
        format!("Ctrl+{key}").into()
    }
}

/// Our own button as the trigger of a library dropdown menu (which takes only its `Button`
/// otherwise).
pub struct MenuTrigger<E>(pub E);

impl<E: Styled> Styled for MenuTrigger<E> {
    fn style(&mut self) -> &mut StyleRefinement {
        self.0.style()
    }
}

impl<E: InteractiveElement> InteractiveElement for MenuTrigger<E> {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.0.interactivity()
    }
}

impl<E> Selectable for MenuTrigger<E> {
    fn selected(self, _: bool) -> Self {
        self
    }

    fn is_selected(&self) -> bool {
        false
    }
}

impl<E: IntoElement> IntoElement for MenuTrigger<E> {
    type Element = E::Element;

    fn into_element(self) -> Self::Element {
        self.0.into_element()
    }
}

impl<E: Styled + InteractiveElement + IntoElement + 'static> DropdownMenu for MenuTrigger<E> {}

/// Whether clicked web links open in a browser tab of the worktree
/// ([`tandom_core::state::UiSettings::links_in_app_browser`]); the shell keeps it in step with
/// the settings.
struct LinksInAppBrowser(bool);
impl Global for LinksInAppBrowser {}

pub fn set_links_in_app_browser(on: bool, cx: &mut App) {
    cx.set_global(LinksInAppBrowser(on));
}

/// Clicked web links open in Tandom's own browser: macOS (the only place it exists) with the
/// setting on, which it is until the settings say otherwise.
pub fn links_in_app_browser(cx: &App) -> bool {
    cfg!(target_os = "macos") && cx.try_global::<LinksInAppBrowser>().is_none_or(|links| links.0)
}

/// Opens a link that is not a web page or e-mail address (see
/// `tandom_core::weblinks::opens_without_asking`) only after the user says so: a notification
/// names it, with an Open button. Web and mail links open at once.
pub fn open_external(url: &str, window: &mut Window, cx: &mut App) {
    use crate::toast::{Countdown as _, LONG};
    use gpui_kit::component::button::Button;
    use gpui_kit::component::notification::Notification;
    if tandom_core::weblinks::opens_without_asking(url) {
        cx.open_url(url);
        return;
    }
    struct ExternalLink;
    let shown: String = if url.chars().count() > 120 { url.chars().take(120).chain(['…']).collect() } else { url.to_string() };
    let url = url.to_string();
    let note = Notification::warning(format!("{shown}\n\nThis link opens another app. Open it only if you trust where it came from."))
        .title("Open with another app?")
        .id::<ExternalLink>()
        .action(move |_, _, _| {
            let url = url.clone();
            Button::new("open-external").label("Open").cursor_pointer().on_click(move |_, _, cx| cx.open_url(&url))
        });
    window.push_notification(note.closes_after(LONG), cx);
}
