//! Picks any colour for a workspace, next to the ones Tandom has itself (`ui::colour_dots`): a
//! field with every shade of one hue, a bar with the hues, and the colour as a hex code to type
//! or paste. It is folded out in the right-click menu of a workspace's badge and in Settings.
//!
//! Every change is told at once ([`ColourPicked`]), so the workspace shows it while dragging.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::Sizable as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::{self, px};
use crate::access;

/// Another colour was picked, 0xRRGGBB.
pub struct ColourPicked(pub u32);

/// The two parts that are dragged in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    /// Left to right more saturated, bottom to top brighter.
    Shade,
    Hue,
}

/// How far an arrow key goes, as a part of the whole; with Shift ten times as far.
const KEY_STEP: f32 = 0.01;

pub struct ColourPicker {
    /// The hue, saturation and value, each 0 to 1. Kept instead of the colour itself: a grey has
    /// no hue, and the bar must not jump when the shade passes through one.
    hsv: [f32; 3],
    hex: Entity<InputState>,
    /// Where the parts are in the window, from the last layout.
    shade_area: Rc<Cell<Bounds<Pixels>>>,
    hue_area: Rc<Cell<Bounds<Pixels>>>,
    drag: Option<Part>,
    shade_focus: FocusHandle,
    hue_focus: FocusHandle,
    _hex_changes: Subscription,
}

impl EventEmitter<ColourPicked> for ColourPicker {}

impl ColourPicker {
    pub fn new(colour: u32, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hex = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("#rrggbb");
            input.set_value(theme::hex(colour), window, cx);
            input
        });
        let changes = cx.subscribe_in(&hex, window, |this, input, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                // also comes from `pick`, which has the colour already
                let Some(colour) = theme::parse_hex(&input.read(cx).value()).filter(|colour| *colour != this.colour()) else {
                    return;
                };
                this.hsv = to_hsv(colour, this.hsv);
                cx.emit(ColourPicked(colour));
                cx.notify();
            }
            // what is no colour makes way for the one that is used
            InputEvent::PressEnter { .. } | InputEvent::Blur => this.write_hex(window, cx),
            InputEvent::Focus => {}
        });
        ColourPicker {
            hsv: to_hsv(colour, [0.; 3]),
            hex,
            shade_area: Rc::default(),
            hue_area: Rc::default(),
            drag: None,
            shade_focus: cx.focus_handle(),
            hue_focus: cx.focus_handle(),
            _hex_changes: changes,
        }
    }

    fn colour(&self) -> u32 {
        from_hsv(self.hsv)
    }

    fn write_hex(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = theme::hex(self.colour());
        if self.hex.read(cx).value() != text.as_str() {
            self.hex.update(cx, |input, cx| input.set_value(text, window, cx));
        }
    }

    fn pick(&mut self, hsv: [f32; 3], window: &mut Window, cx: &mut Context<Self>) {
        let before = self.colour();
        self.hsv = hsv.map(|part| part.clamp(0., 1.));
        self.write_hex(window, cx);
        if self.colour() != before {
            cx.emit(ColourPicked(self.colour()));
        }
        cx.notify();
    }

    /// The pointer is at `at` while `part` is pressed; outside of it the nearest edge counts.
    fn pick_at(&mut self, part: Part, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let area = match part {
            Part::Shade => self.shade_area.get(),
            Part::Hue => self.hue_area.get(),
        };
        if area.size.width <= px(0.) || area.size.height <= px(0.) {
            return;
        }
        let (x, y) = ((at.x - area.origin.x) / area.size.width, (at.y - area.origin.y) / area.size.height);
        let [h, s, v] = self.hsv;
        self.pick(if part == Part::Shade { [h, x, 1. - y] } else { [x, s, v] }, window, cx);
    }

    fn key(&mut self, part: Part, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let step = if event.keystroke.modifiers.shift { KEY_STEP * 10. } else { KEY_STEP };
        let (x, y) = match event.keystroke.key.as_str() {
            "left" => (-step, 0.),
            "right" => (step, 0.),
            "up" => (0., step),
            "down" => (0., -step),
            _ => return,
        };
        // up and down leave the hue bar, in a menu to the next row
        if part == Part::Hue && x == 0. {
            return;
        }
        let [h, s, v] = self.hsv;
        self.pick(if part == Part::Shade { [h, s + x, v + y] } else { [h + x, s, v] }, window, cx);
        cx.stop_propagation();
    }

    /// Takes the size of a part, and follows the pointer everywhere in the window while it is dragged.
    fn follow(&self, part: Part, cx: &mut Context<Self>) -> impl IntoElement {
        let area = if part == Part::Shade { self.shade_area.clone() } else { self.hue_area.clone() };
        let (view, dragging) = (cx.entity().downgrade(), self.drag == Some(part));
        canvas(
            move |bounds, _, _| area.set(bounds),
            move |_, _, window, _| {
                if !dragging {
                    return;
                }
                let moved = view.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    moved
                        .update(cx, |this, cx| {
                            if event.pressed_button == Some(MouseButton::Left) {
                                this.pick_at(part, event.position, window, cx);
                            } else {
                                this.drag = None;
                                cx.notify();
                            }
                        })
                        .ok();
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                        view.update(cx, |this, cx| {
                            this.drag = None;
                            cx.notify();
                        })
                        .ok();
                    }
                });
            },
        )
        .absolute()
        .inset_0()
    }

    /// What the two parts have in common. `name` is for a screen reader.
    fn part(&self, part: Part, name: &'static str, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let (id, focus) = match part {
            Part::Shade => ("colour-shade", &self.shade_focus),
            Part::Hue => ("colour-hue", &self.hue_focus),
        };
        let focused = focus.is_focused(window) && access::keyboard(window);
        div()
            .id(id)
            .relative()
            .w_full()
            .role(Role::Slider)
            .aria_label(name)
            .track_focus(&access::list_focus(focus, window, cx))
            .cursor(CursorStyle::Crosshair)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    // a click takes no focus, as with every control
                    window.prevent_default();
                    this.drag = Some(part);
                    this.pick_at(part, event.position, window, cx);
                }),
            )
            .on_key_down(cx.listener(move |this, event, window, cx| this.key(part, event, window, cx)))
            .when(focused, |area| area.child(access::ring(div().absolute().inset(px(-3.)).rounded(px(8.)))))
    }
}

/// The ring that shows where in a part the colour is; `x` and `y` from 0 to 1.
fn knob(x: f32, y: f32, colour: Hsla) -> Div {
    div()
        .absolute()
        .left(relative(x))
        .top(relative(y))
        .size(px(14.))
        .ml(px(-7.))
        .mt(px(-7.))
        .rounded_full()
        .border_2()
        .border_color(theme::white())
        .bg(colour)
        .shadow_sm()
}

impl Render for ColourPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let [h, s, v] = self.hsv;
        let colour = theme::hsla(self.colour());
        let pure = |hue: f32| theme::hsla(from_hsv([hue, 1., 1.]));
        let (white, black) = (theme::hsla(theme::WHITE), theme::hsla(0_u32));
        let layer = |from: Hsla, to: Hsla, angle: f32| {
            div().absolute().inset_0().rounded(px(6.)).bg(linear_gradient(angle, linear_color_stop(from, 0.), linear_color_stop(to, 1.)))
        };
        let shade = self
            .part(Part::Shade, "Shade", window, cx)
            .h(px(120.))
            .child(layer(white, pure(h), 90.))
            .child(layer(black.opacity(0.), black, 180.))
            .child(self.follow(Part::Shade, cx))
            .child(knob(s, 1. - v, colour));
        // a gradient has two colours, so the bar is six of them
        let hues = (0..6).map(|ix| {
            let (from, to) = (pure(ix as f32 / 6.), pure((ix + 1) as f32 / 6.));
            div()
                .flex_1()
                .h_full()
                .bg(linear_gradient(90., linear_color_stop(from, 0.), linear_color_stop(to, 1.)))
                .when(ix == 0, |part| part.rounded_l(px(5.)))
                .when(ix == 5, |part| part.rounded_r(px(5.)))
        });
        let hue = self
            .part(Part::Hue, "Hue", window, cx)
            .h(px(10.))
            .child(div().absolute().inset_0().flex().children(hues))
            .child(self.follow(Part::Hue, cx))
            .child(knob(h, 0.5, pure(h)));
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .w_full()
            .child(shade)
            .child(hue)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_none().size(px(24.)).rounded(px(6.)).border_1().border_color(theme::border_popover()).bg(colour))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.hex).bg(theme::input_bg()).id("colour-hex").aria_label("Hex code").small().text_size(theme::font_size()),
                        ),
                    ),
            )
    }
}

/// `before` gives the hue of a grey, and the saturation of black, which have none themselves.
fn to_hsv(colour: u32, before: [f32; 3]) -> [f32; 3] {
    let [r, g, b] = [16, 8, 0].map(|shift| ((colour >> shift) & 0xff) as f32 / 255.);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let range = max - min;
    if max == 0. {
        return [before[0], before[1], 0.];
    }
    if range == 0. {
        return [before[0], 0., max];
    }
    let sixth = if max == r {
        ((g - b) / range).rem_euclid(6.)
    } else if max == g {
        (b - r) / range + 2.
    } else {
        (r - g) / range + 4.
    };
    [sixth / 6., range / max, max]
}

fn from_hsv([h, s, v]: [f32; 3]) -> u32 {
    let channel = |n: f32| {
        let k = (n + h * 6.).rem_euclid(6.);
        let part = v - v * s * k.min(4. - k).clamp(0., 1.);
        (part * 255.).round() as u32
    };
    channel(5.) << 16 | channel(3.) << 8 | channel(1.)
}

#[cfg(test)]
mod tests {
    use super::{from_hsv, to_hsv};

    #[test]
    fn colours_survive_the_way_to_hsv_and_back() {
        for colour in [0x000000, 0xffffff, 0x808080, 0xff0000, 0x00ff00, 0x0000ff, 0xe2a53a, 0xb9a5f5, 0x123456, 0xff00fe] {
            assert_eq!(from_hsv(to_hsv(colour, [0.; 3])), colour, "{colour:06x}");
        }
        // every step of the channels, not only the round ones
        for n in 0..=255 {
            let colour = n << 16 | (255 - n) << 8 | (n * 7 % 256);
            assert_eq!(from_hsv(to_hsv(colour, [0.; 3])), colour, "{colour:06x}");
        }
    }

    #[test]
    fn a_grey_keeps_the_hue_that_was_picked() {
        assert_eq!(to_hsv(0x808080, [0.7, 0.5, 0.5])[0], 0.7);
        assert_eq!(to_hsv(0x000000, [0.7, 0.5, 0.5]), [0.7, 0.5, 0.]);
    }
}
