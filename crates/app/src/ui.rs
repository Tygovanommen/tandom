//! Small building blocks shared by the views: glyphs, popups, menu rows, buttons, check boxes
//! and scrollbars, all drawn from the tokens in `theme.rs`.

use gpui_kit::component::scroll::{Scrollbar, ScrollbarHandle};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{assets, theme};

/// An element with an id that can be clicked, hovered and styled. With the `driver` feature it
/// is also visible to the test driver (`click id:<id>`), without changing layout.
pub trait Clickable: IntoElement + Styled + ParentElement + InteractiveElement + StatefulInteractiveElement {}
impl<T: IntoElement + Styled + ParentElement + InteractiveElement + StatefulInteractiveElement> Clickable for T {}

/// A `div` with an id, registered with the test driver.
pub fn clickable(id: impl Into<ElementId>) -> impl Clickable {
    div().id(id).test_support()
}

/// An element id made of a name and a number: `row-12`.
pub fn eid(name: &str, ix: usize) -> ElementId {
    ElementId::Name(format!("{name}-{ix}").into())
}

/// A single-colour glyph from `assets/icons/`.
pub fn glyph(path: &'static str, size: Pixels, color: Hsla) -> Svg {
    svg().path(path).size(size).flex_none().text_color(color)
}

/// A multi-colour file-type icon from `assets/file-icons/`.
pub fn file_icon(path: &'static str) -> Img {
    img(path).size(theme::ICON_SIZE).flex_none()
}

/// The surface of a menu or popover.
pub fn popup() -> Div {
    div()
        .flex()
        .flex_col()
        .p(px(6.))
        .rounded(theme::RADIUS_PANEL)
        .bg(theme::raised())
        .border_1()
        .border_color(theme::border_popover())
        .shadow_lg()
        .text_color(theme::text())
        .text_size(theme::FONT_SIZE)
        .occlude()
}

/// The small heading at the top of a menu.
pub fn menu_title(text: impl Into<SharedString>) -> Div {
    div().px(px(8.)).pt(px(4.)).pb(px(6.)).text_size(theme::FONT_SMALL).text_color(theme::muted()).child(text.into())
}

/// The line between groups of menu rows.
pub fn menu_separator() -> Div {
    div().h(px(1.)).my(px(6.)).flex_none().bg(theme::border_popover())
}

/// One row of a menu. `selected` rows get the selection colour.
pub fn menu_row(id: impl Into<ElementId>, selected: bool) -> impl Clickable {
    clickable(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .h(px(28.))
        .px(px(8.))
        .rounded(theme::RADIUS_ROW)
        .cursor_pointer()
        .map(|row| {
            if selected {
                row.bg(theme::selected()).text_color(theme::white())
            } else {
                row.hover(|s| s.bg(theme::border_input()))
            }
        })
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
pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, kind: ButtonKind, disabled: bool) -> impl Clickable {
    clickable(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(28.))
        .px(px(12.))
        .rounded(theme::RADIUS)
        .text_size(theme::FONT_SIZE)
        .map(|b| match kind {
            ButtonKind::Primary(accent) => b.bg(accent).text_color(theme::on_accent()).font_weight(FontWeight::SEMIBOLD),
            ButtonKind::Secondary => b.bg(theme::border_input()).text_color(theme::text()),
            ButtonKind::Danger => b.bg(theme::border_input()).text_color(theme::red_text()),
        })
        .map(|b| {
            if disabled {
                b.opacity(0.45)
            } else {
                b.cursor_pointer().hover(|s| s.opacity(0.88))
            }
        })
        .child(label.into())
}

/// A check box with a label to its right. The whole row is the click target.
pub fn checkbox(id: impl Into<ElementId>, checked: bool, accent: Hsla, label: impl IntoElement) -> impl Clickable {
    clickable(id)
        .flex()
        .items_center()
        .gap(px(8.))
        .h(theme::ROW_HEIGHT)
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
pub fn shortcut(key: &str) -> SharedString {
    if cfg!(target_os = "macos") {
        format!("⌘{key}").into()
    } else {
        format!("Ctrl+{key}").into()
    }
}
