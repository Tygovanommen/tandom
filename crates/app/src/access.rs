//! Keyboard and screen reader access for Tandom's own controls.
//!
//! Every control made by `ui.rs` goes through [`Control`]: it gets a role, a name, Return and
//! Space, a place in the Tab order and a focus ring. None of that may be felt by someone who only
//! uses the mouse, and in particular a click must not take the focus out of the editor or the
//! prompt. So a control can only be focused while the keyboard is in use (GPUI draws the window
//! again between a key press and handling it, so the first Tab already finds the controls), while
//! it has the focus, or while VoiceOver runs.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::WindowExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme;

/// The key context of a focused control. Return is taken from the dialog around it (which would
/// confirm) in [`bind_keys`], so that it presses the control.
const CONTEXT: &str = "Control";

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("enter", NoAction, Some(CONTEXT))]);
}

thread_local! {
    /// Where Shift+F10 opens a right-click menu: the control or list row the keyboard is on.
    static MENU_AT: RefCell<Option<(FocusHandle, Point<Pixels>)>> = const { RefCell::new(None) };
    /// A right-click menu is being opened from the keyboard. GPUI takes the click that opens it
    /// for a mouse that is in use, so [`keyboard`] is told otherwise.
    static MENU_BY_KEY: Cell<bool> = const { Cell::new(false) };
}

/// Whether the keyboard was used last.
pub fn keyboard(window: &Window) -> bool {
    window.last_input_was_keyboard() || MENU_BY_KEY.get()
}

/// Whether a screen reader is running. Asked at most once a second: every control asks.
pub fn screen_reader(window: &Window) -> bool {
    #[cfg(target_os = "macos")]
    {
        let _ = window;
        system::flags().voice_over
    }
    #[cfg(not(target_os = "macos"))]
    window.is_a11y_active()
}

/// "Increase contrast" of the system's accessibility settings.
pub fn more_contrast() -> bool {
    system::flags().more_contrast
}

/// "Reduce motion" of the system's accessibility settings.
pub fn less_motion() -> bool {
    system::flags().less_motion
}

mod system {
    use super::*;

    #[derive(Clone, Copy, Default)]
    pub struct Flags {
        pub voice_over: bool,
        pub more_contrast: bool,
        pub less_motion: bool,
    }

    thread_local!(static FLAGS: Cell<Option<(Instant, Flags)>> = const { Cell::new(None) });

    pub fn flags() -> Flags {
        if let Some((read, flags)) = FLAGS.get() {
            if read.elapsed() < Duration::from_secs(1) {
                return flags;
            }
        }
        let flags = read();
        FLAGS.set(Some((Instant::now(), flags)));
        flags
    }

    #[cfg(all(target_os = "macos", not(test)))]
    fn read() -> Flags {
        let workspace = objc2_app_kit::NSWorkspace::sharedWorkspace();
        Flags {
            voice_over: workspace.isVoiceOverEnabled(),
            more_contrast: workspace.accessibilityDisplayShouldIncreaseContrast(),
            less_motion: workspace.accessibilityDisplayShouldReduceMotion(),
        }
    }

    #[cfg(not(all(target_os = "macos", not(test))))]
    fn read() -> Flags {
        Flags::default()
    }
}

/// The keyboard focus of one control, kept in element state.
struct ControlFocus(FocusHandle);

/// What a control says about itself, collected while it is built and put on its element by
/// [`Control::dress`].
#[derive(Default)]
pub struct Control {
    pub clicks: bool,
    pub role: Option<Role>,
    pub name: Option<SharedString>,
    pub disabled: bool,
    /// Left out of the Tab order: a row of a list that is walked with the arrow keys.
    pub in_list: bool,
    /// Opens a popover of gpui-kit, which handles the click, Return and Space itself.
    pub opens_popover: bool,
    /// Its explanation (a tooltip), also its name when it has no other.
    pub about: Option<SharedString>,
    /// The text put directly in the control, its name unless it is given one.
    text: String,
}

impl Control {
    /// Collects the plain text among `children`.
    pub fn read(&mut self, child: &mut AnyElement) {
        let text = if let Some(text) = child.downcast_mut::<SharedString>() {
            text.clone()
        } else if let Some(text) = child.downcast_mut::<&'static str>() {
            SharedString::from(*text)
        } else {
            return;
        };
        if !self.text.is_empty() {
            self.text.push(' ');
        }
        self.text.push_str(&text);
    }

    pub fn dress(self, base: Stateful<Div>, id: &ElementId, window: &mut Window, cx: &mut App) -> Stateful<Div> {
        let clicks = self.clicks || self.opens_popover;
        if !clicks && self.role.is_none() && !self.disabled {
            return base;
        }
        let named = self.name.is_some();
        let name = if named {
            self.name
        } else if !self.text.is_empty() {
            Some(SharedString::from(self.text))
        } else {
            self.about.clone()
        };
        #[cfg(debug_assertions)]
        if name.is_none() && window.is_a11y_active() {
            eprintln!("control without a name for screen readers: {id:?}");
        }
        let about = self.about.filter(|about| name.as_ref() != Some(about));
        let base = base
            .when(self.role.is_none(), |base| base.role(Role::Button))
            .when_some(name.filter(|_| !named), |base, name| base.aria_label(name))
            .when_some(about, |base, about| base.aria_description(about))
            .when(self.disabled, |base| base.a11y_synthetic_children(|node| node.parent_node().set_disabled()));
        if !clicks || self.disabled || self.in_list {
            return base;
        }
        let focus = window.use_keyed_state(id.clone(), cx, |_, cx| ControlFocus(cx.focus_handle())).read(cx).0.clone();
        let focused = focus.is_focused(window);
        if !(keyboard(window) || focused || screen_reader(window)) || kept_out_by_dialog(id, window, cx) {
            return base;
        }
        base.track_focus(&focus.tab_index(0).tab_stop(true))
            .when(focused && keyboard(window), |base| ring(base).child(menu_target()))
            // Runs before GPUI's own listener, which would move the focus here.
            .on_any_mouse_down(|_, window, _| window.prevent_default())
            .when(!self.opens_popover, |base| {
                // GPUI has noted the key by now; the list or panel around the control must not act on it.
                base.key_context(CONTEXT).on_key_down(|event, _, cx| {
                    if presses(&event.keystroke) {
                        cx.stop_propagation();
                    }
                })
            })
    }
}

thread_local! {
    /// Whether a dialog was open when a control last asked, and since when it is not.
    static DIALOG: Cell<(bool, Option<Instant>)> = const { Cell::new((false, None)) };
    /// The newest dialog that has been drawn. They are numbered.
    static DIALOG_DRAWN: Cell<Option<u64>> = const { Cell::new(None) };
    /// The window that shows dialogs.
    static DIALOGS_IN: Cell<Option<WindowId>> = const { Cell::new(None) };
}

/// Says that `window` is the one that shows dialogs.
pub fn shows_dialogs(window: &Window) {
    DIALOGS_IN.set(Some(window.window_handle().window_id()));
}

/// Whether a dialog was open in the last frame.
#[cfg(target_os = "macos")]
pub fn dialog_open() -> bool {
    DIALOG.get().0
}

/// `focus` of a list that is walked with the arrow keys, as a Tab stop when a [`Control`] beside it
/// would be one.
pub fn list_focus(focus: &FocusHandle, window: &mut Window, cx: &mut App) -> FocusHandle {
    let reachable = (keyboard(window) || screen_reader(window)) && !kept_out_by_dialog(&"list".into(), window, cx);
    focus.clone().tab_index(0).tab_stop(reachable)
}

/// How long a dialog that closes looks for the focus after it began to fade out. It takes the next
/// Tab stop it finds, and only then what had the focus before, so that has to be all it finds.
const DIALOG_LEAVES: Duration = Duration::from_millis(240);

/// Whether the control `id` can not be reached because of a dialog: it is behind an open one, or
/// one that is fading out, or in one that is only just opening.
fn kept_out_by_dialog(id: &ElementId, window: &mut Window, cx: &mut App) -> bool {
    let (was_open, closed) = DIALOG.get();
    // asking another window (a desktop notification) for its dialogs panics
    if DIALOGS_IN.get() != Some(window.window_handle().window_id()) {
        return false;
    }
    let open = window.has_active_dialog(cx);
    let closed = if was_open && !open { Some(Instant::now()) } else { closed.filter(|_| !open) };
    DIALOG.set((open, closed));
    if !open && closed.is_none_or(|at| at.elapsed() >= DIALOG_LEAVES) {
        return false;
    }
    let dialog = window.with_global_id(id.clone(), |path, _| {
        path.iter().find_map(|id| match id {
            ElementId::NamedInteger(name, dialog) if name == "dialog-instance" => Some(*dialog),
            _ => None,
        })
    });
    let Some(dialog) = dialog else { return true };
    if DIALOG_DRAWN.get() >= Some(dialog) {
        return false;
    }
    // A new dialog puts the focus on its first Tab stop. That may be a field, but no button: with
    // the focus on Cancel, Return would no longer confirm. So its controls come a frame later.
    window.defer(cx, move |window, _| {
        if DIALOG_DRAWN.get() < Some(dialog) {
            DIALOG_DRAWN.set(Some(dialog));
            window.refresh();
        }
    });
    true
}

fn presses(key: &Keystroke) -> bool {
    matches!(key.key.as_str(), "enter" | "space") && !key.modifiers.modified()
}

/// The ring around what the keyboard is on. Drawn as a shadow: it takes no room.
pub fn ring<E: Styled>(element: E) -> E {
    let mut line = BoxShadow::new(px(0.), px(0.), theme::focus_ring());
    line.spread_radius = px(2.);
    line.inset = true;
    element.shadow(vec![line])
}

/// Goes in what the keyboard is on (a control, the selected row of a list that has the focus):
/// Shift+F10 opens its right-click menu.
pub fn menu_target() -> impl IntoElement {
    canvas(|bounds, window, cx| MENU_AT.set(window.focused(cx).map(|focus| (focus, bounds.center()))), |_, _, _, _| {})
        .absolute()
        .inset_0()
}

/// Shift+F10: a right click on what the keyboard is on. `false` when that is nothing.
pub fn open_menu(window: &mut Window, cx: &mut App) -> bool {
    let Some((_, position)) = MENU_AT.take().filter(|(focus, _)| focus.is_focused(window)) else {
        return false;
    };
    MENU_BY_KEY.set(true);
    window.defer(cx, move |window, cx| {
        let (button, modifiers) = (MouseButton::Right, Modifiers::default());
        window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent { button, position, modifiers, click_count: 1, first_mouse: false }), cx);
        window.dispatch_event(PlatformInput::MouseUp(MouseUpEvent { button, position, modifiers, click_count: 1 }), cx);
    });
    true
}

/// A menu that is drawn over the window. Opened with the keyboard, its first row gets the focus,
/// the arrow keys walk through the rows, and the focus goes back when it closes. Opened with the
/// mouse it is only `menu`.
#[derive(IntoElement)]
pub struct Menu {
    id: ElementId,
    menu: AnyElement,
}

pub fn menu(id: impl Into<ElementId>, menu: impl IntoElement) -> Menu {
    Menu { id: id.into(), menu: menu.into_any_element() }
}

struct MenuFocus {
    scope: FocusHandle,
    by_key: bool,
    before: Option<FocusHandle>,
    /// What had the focus in the menu when it was last drawn.
    inside: Option<FocusHandle>,
}

impl RenderOnce for Menu {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.id.clone(), cx, |window, cx| {
            let by_key = keyboard(window);
            let scope = cx.focus_handle();
            let before = window.focused(cx);
            if by_key {
                let scope = scope.clone();
                // The rows are Tab stops once this frame is drawn.
                window.defer(cx, move |window, cx| {
                    if !scope.contains_focused(window, cx) {
                        scope.focus(window, cx);
                        window.focus_next(cx);
                    }
                });
                cx.on_release_in(window, |this: &mut MenuFocus, window, cx| {
                    MENU_BY_KEY.set(false);
                    if this.inside.is_some() && window.focused(cx) == this.inside {
                        match &this.before {
                            Some(before) => before.focus(window, cx),
                            None => window.blur(cx),
                        }
                    }
                })
                .detach();
            }
            MenuFocus { scope, by_key, before, inside: None }
        });
        let (scope, by_key) = (state.read(cx).scope.clone(), state.read(cx).by_key);
        if by_key {
            let inside = window.focused(cx).filter(|_| scope.contains_focused(window, cx));
            if inside.is_some() {
                state.update(cx, |state, _| state.inside = inside);
            }
        }
        let name = SharedString::from(format!("{:?}", self.id));
        let menu = div().id(self.id).role(Role::Menu).child(self.menu);
        if !by_key {
            return menu.into_any_element();
        }
        menu.track_focus(&scope)
            .tab_group()
            .on_key_down(|event, window, cx| {
                match event.keystroke.key.as_str() {
                    "down" => window.focus_next(cx),
                    "up" => window.focus_prev(cx),
                    _ => return,
                }
                cx.stop_propagation();
            })
            .focus_trap(name, &scope)
            .into_any_element()
    }
}

/// One of the window's areas (the files, the editor, ...), for F6 and for screen readers. A click on
/// it moves no focus, as with a [`Control`].
pub fn area(id: &'static str, name: &'static str, focus: &FocusHandle, content: Div, window: &Window) -> Stateful<Div> {
    content.id(id).role(Role::Region).aria_label(name).when(keyboard(window) || screen_reader(window), |area| {
        area.track_focus(focus).on_any_mouse_down(|_, window, _| window.prevent_default())
    })
}

/// Speaks `text` when it changes, without showing it.
pub fn announce(id: impl Into<ElementId>, text: impl Into<SharedString>) -> impl IntoElement {
    use gpui_kit::component::live_region::LiveRegion;
    LiveRegion::new(id, text).absolute().size_0().overflow_hidden()
}

/// A tooltip that a screen reader knows too.
pub trait Explained: StatefulInteractiveElement + Sized {
    fn explain(self, text: impl Into<SharedString>) -> Self {
        let text = text.into();
        self.aria_description(text.clone()).tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx))
    }

    /// The whole of a text that is cut where it stands, wrapped when it is long. The control it
    /// is in has the whole text as its name, so a screen reader is told nothing twice.
    fn explain_full(self, text: impl Into<SharedString>) -> Self {
        let text = text.into();
        self.tooltip(move |window, cx| Tooltip::new(text.clone()).max_w(crate::theme::px(420.)).build(window, cx))
    }
}
impl<E: StatefulInteractiveElement + Sized> Explained for E {}

/// Text a screen reader can read. Plain strings are only drawn. `id` must be unique among what is
/// beside it.
pub fn text(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Text {
    Text::new(id.into(), text.into())
}

/// [`text`] that needs no id: the line itself is, with its place among the same lines in this
/// frame ("up to date" shows for each of the agents).
pub fn prose(line: impl Into<SharedString>) -> Prose {
    Prose(line.into())
}

#[derive(IntoElement)]
pub struct Prose(SharedString);

thread_local!(static LINES: RefCell<HashMap<SharedString, u64>> = RefCell::default());

impl RenderOnce for Prose {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let place = LINES.with_borrow_mut(|lines| {
            if lines.is_empty() {
                // after this frame
                cx.defer(|_| LINES.with_borrow_mut(HashMap::clear));
            }
            let place = lines.entry(self.0.clone()).or_default();
            *place += 1;
            *place
        });
        text(ElementId::NamedInteger(self.0.clone(), place), self.0)
    }
}
