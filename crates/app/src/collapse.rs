//! Motion for things that open and close, so they do not jump: side panels slide in and out,
//! the rows of a tree slide open and shut around a folder, and disclosure chevrons turn.
//!
//! All of it asks for frames only while something moves, and with reduced motion
//! (`cx.reduce_motion()`, the switch in settings) everything is at its end state at once.

use std::f32::consts::FRAC_PI_2;
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::base::motion::{transition, Transition};
use gpui_kit::base::MotionReveal;
use gpui_kit::*;

use crate::{assets, theme};

/// How long opening or closing takes.
pub const COLLAPSE: Duration = Duration::from_millis(180);

/// The furthest the rows below a folder slide; a folder of hundreds of rows does not send them
/// flying past.
const MAX_SLIDE: f32 = 480.;

/// The vanished rows a closing folder still draws as they fade; more are out of view anyway.
const MAX_GHOSTS: usize = 40;

fn ease_out_cubic(t: f32) -> f32 {
    1. - (1. - t).powi(3)
}

/// How far a panel or section is open: 0 closed, 1 open, in between for [`COLLAPSE`] after
/// `open` changed. The first value is taken as it is (nothing slides in at start-up).
/// Call it while rendering; `id` must be unique in the window.
pub fn openness(id: impl Into<ElementId>, open: bool, window: &mut Window, cx: &mut App) -> f32 {
    transition(id.into(), if open { 1f32 } else { 0. }, Transition::new(COLLAPSE), window, cx)
}

/// How long a control shown on hover (a panel's hide button) takes to fade in or out.
pub const REVEAL: Duration = Duration::from_millis(140);

/// Shows a panel's hide button only while the pointer is over that panel, with a short fade.
/// The button keeps its place when hidden, so nothing moves, and cannot be clicked unseen.
///
/// The hover lives in the window's element state, not in the panel: it goes when the panel is
/// hidden, so a panel closed with its own button does not come back with the button showing.
pub struct PanelHover {
    id: &'static str,
    hovered: Entity<bool>,
}

impl PanelHover {
    /// Call it while rendering the panel; `id` must be unique in the panel.
    pub fn new(id: &'static str, window: &mut Window, cx: &mut App) -> Self {
        PanelHover { id, hovered: window.use_keyed_state(id, cx, |_, _| false) }
    }

    /// `panel` (its outermost element), watched for the pointer.
    pub fn track<E: StatefulInteractiveElement>(&self, panel: E) -> E {
        let state = self.hovered.clone();
        panel.on_hover(move |hovered, _, cx| {
            state.update(cx, |state, cx| {
                if *state != *hovered {
                    *state = *hovered;
                    cx.notify();
                }
            })
        })
    }

    /// `button` as visible as it is in this frame.
    pub fn reveal<E: Styled>(&self, button: E, window: &mut Window, cx: &mut App) -> E {
        let target = if *self.hovered.read(cx) { 1f32 } else { 0. };
        let opacity = if cx.reduce_motion() {
            target
        } else {
            let id = ElementId::from((self.id, 1usize));
            transition(id, target, Transition::new(REVEAL).ease(ease_out_cubic), window, cx)
        };
        if opacity <= 0. { button.invisible() } else { button.opacity(opacity) }
    }
}

/// A disclosure chevron that turns from pointing right (closed) to pointing down (open).
/// `id` must stay with the folder it belongs to (its path, not its row number, where rows move).
#[derive(IntoElement)]
pub struct Chevron {
    id: ElementId,
    open: bool,
    color: Hsla,
}

pub fn chevron(id: impl Into<ElementId>, open: bool, color: Hsla) -> Chevron {
    Chevron { id: id.into(), open, color }
}

impl RenderOnce for Chevron {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let turn = openness(self.id, self.open, window, cx);
        svg()
            .path(assets::ICON_CHEVRON_RIGHT)
            .size(theme::chevron_size())
            .flex_none()
            .text_color(self.color)
            .with_transformation(Transformation::rotate(radians(turn * FRAC_PI_2)))
    }
}

/// The opening or closing of one folder in a list of rows, played over [`COLLAPSE`]: the rows
/// below the folder slide from where they were to where they are now, over rows that fade in
/// (opening) or out (closing). `R` is the list's row type; a closing folder keeps the rows that
/// went (its "ghosts") to draw them while they fade.
pub struct Disclosure<R> {
    run: Option<Run<R>>,
    generation: usize,
}

struct Run<R> {
    /// The folder's row in the new list.
    at: usize,
    /// Rows that came (> 0) or went (< 0) right below it.
    delta: isize,
    ghosts: Rc<Vec<R>>,
    started: Instant,
}

impl<R> Default for Disclosure<R> {
    fn default() -> Self {
        Disclosure { run: None, generation: 0 }
    }
}

impl<R: Clone> Disclosure<R> {
    /// Compares the rows before and after folder `at` (its index in `after`) opened or closed,
    /// and plays the difference. Everything that changed must be right below the folder, as it
    /// is for one folder opening or closing; other changes are not animated.
    pub fn changed(&mut self, at: usize, before: &[R], after: &[R]) {
        let delta = after.len() as isize - before.len() as isize;
        if delta == 0 || at >= after.len() || at >= before.len() {
            return;
        }
        let ghosts = if delta < 0 { before[at + 1..at + 1 + delta.unsigned_abs()].to_vec() } else { Vec::new() };
        self.generation += 1;
        self.run = Some(Run { at, delta, ghosts: Rc::new(ghosts), started: Instant::now() });
    }

    /// Stops a running animation (the list changed under it in another way).
    pub fn stop(&mut self) {
        self.run = None;
    }

    /// Where the animation is, for drawing this frame; `None` when nothing moves. Asks for the
    /// next frame while it runs.
    pub fn frame(&self, window: &mut Window, cx: &App) -> Option<DisclosureFrame<R>> {
        let run = self.run.as_ref()?;
        let elapsed = run.started.elapsed();
        if cx.reduce_motion() || elapsed >= COLLAPSE {
            return None;
        }
        window.request_animation_frame();
        Some(DisclosureFrame {
            at: run.at,
            delta: run.delta,
            t: ease_out_cubic(elapsed.as_secs_f32() / COLLAPSE.as_secs_f32()),
            ghosts: run.ghosts.clone(),
            generation: self.generation,
        })
    }
}

/// One frame of a [`Disclosure`]. Cheap to clone into a list's render callback.
#[derive(Clone)]
pub struct DisclosureFrame<R> {
    at: usize,
    delta: isize,
    /// Eased progress, 0 to 1.
    t: f32,
    ghosts: Rc<Vec<R>>,
    generation: usize,
}

impl<R> DisclosureFrame<R> {
    /// Row `ix` of a list in which every row is `height` tall (a `uniform_list`), as it is in this
    /// frame. `cover` is the list's background: the sliding rows are painted with it so the rows
    /// they pass over do not show through. `ghost` draws a vanished row (number `n` of them) for a
    /// closing folder.
    pub fn uniform_row(
        &self,
        ix: usize,
        row: AnyElement,
        height: Pixels,
        cover: Hsla,
        mut ghost: impl FnMut(usize, &R) -> AnyElement,
    ) -> AnyElement {
        let (at, t) = (self.at, self.t);
        if ix == at && self.delta < 0 {
            // The rows that went hang below the folder, fading, until the rows below it have
            // slid up over them.
            let ghosts = self.ghosts.iter().take(MAX_GHOSTS).enumerate().map(|(n, r)| ghost(n, r));
            return div()
                .relative()
                .w_full()
                .h(height)
                .child(row)
                .child(div().absolute().top(height).left_0().w_full().flex().flex_col().opacity(1. - t).children(ghosts))
                .into_any_element();
        }
        let added = self.delta.max(0) as usize;
        if ix > at && ix <= at + added {
            return div().w_full().h(height).opacity(t).child(row).into_any_element();
        }
        if ix > at + added {
            let max = MAX_SLIDE * theme::zoom();
            let slide = (-(self.delta as f32) * f32::from(height)).clamp(-max, max) * (1. - t);
            return div().relative().top(theme::raw_px(slide)).w_full().h(height).bg(cover).child(row).into_any_element();
        }
        row
    }

    /// For a list of rows of any height (not virtual): the rows the folder at `at` got, wrapped
    /// in a container that grows from nothing, or, right after the folder, the ghosts of the rows
    /// it lost in one that shrinks away. `rows` are the drawn rows of the list in order; `ghost`
    /// draws a vanished row.
    pub fn reveal_rows(&self, mut rows: Vec<AnyElement>, mut ghost: impl FnMut(usize, &R) -> AnyElement) -> Vec<AnyElement> {
        let (at, t) = (self.at, self.t);
        if at >= rows.len() {
            return rows;
        }
        let id = ElementId::Name(format!("disclosure-{}", self.generation).into());
        if self.delta > 0 {
            let end = (at + 1 + self.delta as usize).min(rows.len());
            let added: Vec<AnyElement> = rows.drain(at + 1..end).collect();
            let block = div().w_full().flex().flex_col().opacity(t).children(added).into_any_element();
            rows.insert(at + 1, MotionReveal::new(id, t, block).into_any_element());
        } else {
            let ghosts = self.ghosts.iter().take(MAX_GHOSTS).enumerate().map(|(n, r)| ghost(n, r));
            let block = div().w_full().flex().flex_col().opacity(1. - t).children(ghosts).into_any_element();
            rows.insert(at + 1, MotionReveal::new(id, 1. - t, block).into_any_element());
        }
        rows
    }
}

/// A side panel that slides in and out of a resizable split (the Files, Claude and terminal
/// panels), as the shell keeps it between frames.
///
/// While it moves the panel keeps its full size, so its content does not reflow, and is pushed
/// over the edge of the window by a negative margin while its neighbour takes the room it frees
/// (the split's container must clip). The first time it is fully open the split is told its
/// size ([`PanelSlide::settle`]): a panel that was hidden when the split was first laid out
/// would otherwise come back at the size the split guesses for it (and its neighbour, measured
/// alone, keeps claiming all the room). After that the split remembers it by itself.
#[derive(Default)]
pub struct SidePanel {
    /// Whether it was open in the last frame; `None` before the first.
    was_open: Option<bool>,
    /// The split has laid it out at its own size: it was open at the start, or has settled.
    laid_out: bool,
    /// From opening until the split has been told its size.
    settling: bool,
    settle_asked: bool,
    /// Its size along the split when last seen fully open and settled.
    size: Rc<Cell<Option<Pixels>>>,
}

impl SidePanel {
    /// The panel in this frame. `id` must be unique in the window; `default` is its size along
    /// the split for when it has not been seen open yet.
    pub fn frame(&mut self, id: &'static str, open: bool, default: Pixels, window: &mut Window, cx: &mut App) -> PanelSlide {
        let t = openness(id, open, window, cx);
        match self.was_open {
            None if open => self.laid_out = true,
            Some(false) if open && !self.laid_out => {
                self.settling = true;
                self.settle_asked = false;
            }
            _ => {}
        }
        if !open {
            self.settling = false;
        }
        self.was_open = Some(open);
        let hold = (t > 0. && t < 1.) || (open && self.settling);
        let settle = open && t >= 1. && self.settling && !self.settle_asked;
        if settle {
            self.settle_asked = true;
        }
        PanelSlide {
            open: t,
            full: self.size.get().unwrap_or(default),
            hold,
            settle,
            measure: (!hold && t >= 1.).then(|| self.size.clone()),
        }
    }

    /// Whether it still waits for the split to be told its size.
    pub fn settling(&self) -> bool {
        self.settling
    }

    /// The split has been told its size.
    pub fn settled(&mut self) {
        self.settling = false;
        self.laid_out = true;
    }
}

/// A [`SidePanel`] in one frame.
pub struct PanelSlide {
    /// 0 hidden, 1 shown.
    pub open: f32,
    /// The panel's size along the split.
    pub full: Pixels,
    /// Its size must be held at `full` (`size_range(full..full)`).
    pub hold: bool,
    /// It has just come fully open: tell the split its size now (`resize_panel` on the next
    /// frame, then [`SidePanel::settled`]).
    pub settle: bool,
    measure: Option<Rc<Cell<Option<Pixels>>>>,
}

impl PanelSlide {
    /// Whether the panel is drawn at all.
    pub fn visible(&self) -> bool {
        self.open > 0.
    }

    /// The margin on its outer edge that pushes it out of view: 0 when fully open.
    pub fn margin(&self) -> Pixels {
        -(self.full * (1. - self.open))
    }

    /// An invisible child that remembers the panel's size along the split (its width, or its
    /// height when `vertical`). Put it in an element that fills the panel and is `relative()`.
    pub fn measure(&self, vertical: bool) -> impl IntoElement {
        let size = self.measure.clone();
        canvas(
            move |bounds, _, _| {
                if let Some(size) = size {
                    size.set(Some(if vertical { bounds.size.height } else { bounds.size.width }));
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full()
    }
}

/// Needs GPUI's test windows: `cargo test -p tandom --features driver panel_hover`.
#[cfg(all(test, feature = "driver"))]
mod panel_hover {
    use gpui_kit::{
        div, point, px, Context, InteractiveElement as _, IntoElement, Modifiers, ParentElement as _, Pixels, Point, Render, Styled as _,
        TestAppContext, VisualTestContext, Window,
    };

    use super::PanelHover;

    /// A window with a panel in its left 100 pixels.
    struct Host {
        open: bool,
        hovered: bool,
    }

    impl Render for Host {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.hovered = false;
            let panel = self.open.then(|| {
                let hover = PanelHover::new("panel-hover", window, cx);
                self.hovered = *hover.hovered.read(cx);
                let button = hover.reveal(div(), window, cx);
                // A child over all of it, as the lists and the terminal in the real panels.
                hover.track(div().id("panel")).w(px(100.)).h_full().child(div().id("list").size_full()).child(button)
            });
            div().size_full().children(panel)
        }
    }

    #[gpui_kit::test]
    fn follows_the_pointer_and_is_forgotten_with_the_panel(cx: &mut TestAppContext) {
        cx.update(gpui_kit::component::init);
        let window = cx.add_window(|_, _| Host { open: true, hovered: false });
        let host = window.root(cx).unwrap();
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        let (inside, outside): (Point<Pixels>, Point<Pixels>) = (point(px(50.), px(50.)), point(px(150.), px(50.)));
        let go = |to, cx: &mut VisualTestContext| {
            cx.simulate_mouse_move(to, None, Modifiers::default());
            cx.run_until_parked();
            host.read_with(cx, |host, _| host.hovered)
        };
        let set_open = |open, cx: &mut VisualTestContext| {
            host.update(cx, |host, cx| {
                host.open = open;
                cx.notify();
            });
            cx.run_until_parked();
        };
        assert!(!go(outside, cx));
        assert!(go(inside, cx));
        assert!(!go(outside, cx));

        assert!(go(inside, cx));
        set_open(false, cx);
        go(outside, cx);
        set_open(true, cx);
        assert!(!host.read_with(cx, |host, _| host.hovered), "reopened with the pointer elsewhere");
    }
}
