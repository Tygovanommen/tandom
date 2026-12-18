//! Small building blocks shared by the views: glyphs, popups, menu rows, buttons, check boxes
//! and scrollbars, all drawn from the tokens in `theme.rs`.

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::base::motion::{transition, Transition};
use gpui_kit::component::menu::DropdownMenu;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarHandle};
use gpui_kit::component::Selectable;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::px;
use crate::{assets, theme};

/// An element with an id that can be clicked, hovered and styled. With the `driver` feature it
/// is also visible to the test driver (`click id:<id>`), without changing layout.
pub trait Clickable: IntoElement + Styled + ParentElement + InteractiveElement + StatefulInteractiveElement {}
impl<T: IntoElement + Styled + ParentElement + InteractiveElement + StatefulInteractiveElement> Clickable for T {}

/// A `div` with an id, registered with the test driver.
pub fn clickable(id: impl Into<ElementId>) -> impl Clickable {
    div().id(id).test_support()
}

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
    on_hover: Option<HoverListener>,
}

/// A [`Fade`] with the given resting and hover background.
pub fn fade(id: impl Into<ElementId>, rest: Hsla, hover: Hsla) -> Fade {
    let id = id.into();
    Fade { base: div().id(id.clone()), id, rest, hover, on_hover: None }
}

/// A [`Fade`] without a resting background (rows of lists and menus).
pub fn fade_row(id: impl Into<ElementId>, hover: Hsla) -> Fade {
    // The same colour with no alpha, so only the alpha changes on the way.
    fade(id, hover.opacity(0.), hover)
}

impl Fade {
    /// Called when the mouse enters (`true`) or leaves (`false`).
    pub fn on_hover_change(mut self, listener: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_hover = Some(Rc::new(listener));
        self
    }
}

impl Styled for Fade {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl ParentElement for Fade {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.base.extend(elements);
    }
}

impl InteractiveElement for Fade {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }
}

impl StatefulInteractiveElement for Fade {}

impl RenderOnce for Fade {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        // Whether the mouse is over the box lives in element state keyed by the id; changing
        // it re-renders the view the box is in.
        let hovered = window.use_keyed_state(self.id.clone(), cx, |_, _| false);
        let target = if *hovered.read(cx) { self.hover } else { self.rest };
        let color = if self.rest == self.hover {
            self.rest
        } else {
            transition(self.id.clone(), target, Transition::new(HOVER_FADE), window, cx)
        };
        let listener = self.on_hover;
        self.base
            .bg(color)
            .on_hover(move |is_hovered, window, cx| {
                hovered.update(cx, |state, cx| {
                    if *state != *is_hovered {
                        *state = *is_hovered;
                        cx.notify();
                    }
                });
                if let Some(listener) = &listener {
                    listener(*is_hovered, window, cx);
                }
            })
            .test_support()
    }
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

/// An element id made of a name and a number: `row-12`.
pub fn eid(name: &str, ix: usize) -> ElementId {
    ElementId::Name(format!("{name}-{ix}").into())
}

/// A single-colour glyph from `assets/icons/`.
pub fn glyph(path: &'static str, size: Pixels, color: Hsla) -> Svg {
    svg().path(path).size(size).flex_none().text_color(color)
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
        if crate::claude_panel::motion::reduced(cx) {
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
        .rounded(theme::radius_panel())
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

/// The small heading at the top of a menu.
pub fn menu_title(text: impl Into<SharedString>) -> Div {
    div().px(px(8.)).pt(px(4.)).pb(px(6.)).text_size(theme::font_small()).text_color(theme::muted()).child(text.into())
}

/// The line between groups of menu rows.
pub fn menu_separator() -> Div {
    div().h(px(1.)).my(px(6.)).flex_none().bg(theme::border_popover())
}

/// One row of a menu. `selected` rows get the selection colour; the others fade in a hover
/// colour.
pub fn menu_row(id: impl Into<ElementId>, selected: bool) -> Fade {
    let row = if selected { fade(id, theme::selected(), theme::selected()) } else { fade_row(id, theme::border_input()) };
    row.flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .h(px(28.))
        .px(px(8.))
        .rounded(theme::radius_row())
        .cursor_pointer()
        .when(selected, |row| row.text_color(theme::white()))
}

/// A menu row that can not be used right now: dimmed, no hover, give it no `on_click`.
pub fn menu_row_disabled(id: impl Into<ElementId>) -> Fade {
    let nothing = gpui_kit::transparent_black();
    fade(id, nothing, nothing).flex().flex_none().items_center().gap(px(8.)).h(px(28.)).px(px(8.)).rounded(theme::radius_row()).opacity(0.45)
}

/// The muted text at the right end of a menu row (a count, a shortcut).
pub fn menu_hint(text: impl Into<SharedString>) -> Div {
    div().flex_none().text_size(theme::font_small()).font_weight(FontWeight::NORMAL).text_color(theme::text_soft()).child(text.into())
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
    let rest = match kind {
        ButtonKind::Primary(accent) => accent,
        ButtonKind::Secondary | ButtonKind::Danger => theme::border_input(),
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
            ButtonKind::Secondary => b.text_color(theme::text()),
            ButtonKind::Danger => b.text_color(theme::red_text()),
        })
        .map(|b| {
            if disabled {
                b.opacity(0.45)
            } else {
                b.cursor_pointer().active(|s| s.opacity(0.82))
            }
        })
        .child(label.into())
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

/// An on/off switch with its label to the left; the whole row is the click target. The knob
/// slides and the track changes colour in [`HOVER_FADE`].
#[derive(IntoElement)]
pub struct Toggle {
    id: ElementId,
    base: Stateful<Div>,
    on: bool,
    accent: Hsla,
}

pub fn toggle(id: impl Into<ElementId>, on: bool, accent: Hsla) -> Toggle {
    let id = id.into();
    Toggle { base: div().id(id.clone()), id, on, accent }
}

impl Styled for Toggle {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl ParentElement for Toggle {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.base.extend(elements);
    }
}

impl InteractiveElement for Toggle {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }
}

impl StatefulInteractiveElement for Toggle {}

impl RenderOnce for Toggle {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let policy = || Transition::new(HOVER_FADE);
        let track = transition(self.id.clone(), if self.on { self.accent } else { theme::border_popover() }, policy(), window, cx);
        let knob_x = transition(self.id.clone(), if self.on { px(14.) } else { px(2.) }, policy(), window, cx);
        self.base
            .flex()
            .items_center()
            .gap(px(12.))
            .min_h(px(28.))
            .cursor_pointer()
            .child(
                div().relative().flex_none().w(px(28.)).h(px(16.)).rounded_full().bg(track).child(
                    div()
                        .absolute()
                        .top(px(2.))
                        .left(knob_x)
                        .size(px(12.))
                        .rounded_full()
                        .bg(if self.on { theme::on_accent() } else { theme::text() }),
                ),
            )
            .test_support()
    }
}

/// A check box with a label to its right. The whole row is the click target.
pub fn checkbox(id: impl Into<ElementId>, checked: bool, accent: Hsla, label: impl IntoElement) -> impl Clickable {
    clickable(id)
        .flex()
        .items_center()
        .gap(px(8.))
        .h(theme::row_height())
        .cursor_pointer()
        .child(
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
                        b.bg(accent).border_color(accent).child(glyph(assets::ICON_CHECK, px(12.), theme::on_accent()))
                    } else {
                        b.bg(theme::input_bg()).border_color(theme::border_popover())
                    }
                }),
        )
        .child(label)
}

/// The thin scrollbar of the brief: 10 px track, 4 px thumb, radius 5, no track colour.
/// Put it as the last child of a `relative()` parent of the scrolling element.
pub fn scrollbar<H: ScrollbarHandle + Clone>(handle: &H, vertical: bool) -> Scrollbar {
    thin(if vertical { Scrollbar::vertical(handle) } else { Scrollbar::horizontal(handle) })
}

fn thin(bar: Scrollbar) -> Scrollbar {
    bar.styles(|styles| {
        let thumb = |color: u32| {
            move |style: gpui_kit::component::scroll::ScrollbarThumbStyle| {
                style.bg(theme::hsla(color)).width(px(4.)).inset(px(3.)).radius(px(5.))
            }
        };
        styles
            .track(|style| style.bg(gpui_kit::transparent_black()).width(px(10.)))
            .track_hover(|style| style.bg(gpui_kit::transparent_black()).width(px(10.)))
            .track_active(|style| style.bg(gpui_kit::transparent_black()).width(px(10.)))
            .thumb(thumb(theme::SCROLL_THUMB))
            .thumb_hover(thumb(theme::SCROLL_THUMB_HOVER))
            .thumb_active(thumb(theme::SCROLL_THUMB_HOVER))
    })
}

/// Draws a code editor's scrollbars in the same thin style
/// (`editor_state.set_scrollbar_renderer(Some(ui::editor_scrollbars()))`).
pub fn editor_scrollbars() -> gpui_kit::base::input::EditorScrollbarRenderer {
    std::rc::Rc::new(|context, _window, _cx| {
        let (axis, placement) = (context.axis(), context.placement());
        thin(Scrollbar::new(&context).axis(axis).placement(placement)).into_any_element()
    })
}

/// A small round state dot.
pub fn dot(color: Hsla) -> Div {
    div().size(px(7.)).flex_none().rounded_full().bg(color)
}

/// The two letters on a workspace badge: the first two characters, upper case.
pub fn initials(name: &str) -> SharedString {
    name.chars().filter(|c| c.is_alphanumeric()).take(2).flat_map(char::to_uppercase).collect::<String>().into()
}

/// The modifier key name for hints: "⌘" on macOS, "Ctrl" elsewhere.
/// The search shortcut, as shown in hints: double Shift, written as PhpStorm does.
pub fn search_shortcut() -> SharedString {
    if cfg!(target_os = "macos") {
        "Double ⇧".into()
    } else {
        "Double Shift".into()
    }
}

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
