//! One terminal: draws the screen of a `tandom_core::terminal::Terminal` cell by cell in the code
//! font and hands it keys, pastes, the mouse wheel and selections.
//!
//! The emulator (PTY, parser, grid) is in core; this view only knows how to paint a
//! [`Screen`] and how GPUI events map to terminal input. The screen is drawn in a `canvas`:
//! its prepaint knows the size, so it resizes the terminal there and reads the screen right
//! after, in the same frame.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, Sizable as _};
use gpui_kit::*;
use tandom_core::terminal::{CursorShape, KeyMods, Palette, Rgb, Screen, ScreenLink, SelectionKind, Terminal, TerminalEvent, TerminalOptions};

use gpui_kit::prelude::FluentBuilder as _;
use crate::theme::px;
use crate::{keys, theme, ui};

actions!(terminal, [Copy, Paste, SelectAll, NewTerminalTab, CloseTerminalTab]);

/// Space between the panel's edge and the first cell.
fn padding_size() -> Pixels { px(14.) }
/// How much output "Add to Claude" takes when nothing is selected: enough for a failing test
/// run or a stack trace, without filling the conversation with an hour of logs.
pub const CAPTURE_LINES: usize = 300;
/// Line height as a multiple of the font size.
const LINE_HEIGHT: f32 = 1.3;
/// Commands queued for a new shell are typed once its line editor is ready (it enables
/// bracketed paste), or once its output went quiet for this long, or after `RUN_MAX_WAIT`.
const RUN_QUIET: Duration = Duration::from_millis(400);
const RUN_MAX_WAIT: Duration = Duration::from_secs(5);
/// A shell that is there sooner than this shows no "Starting": it would only flash.
const LOADER_AFTER: Duration = Duration::from_millis(150);

pub enum TerminalViewEvent {
    /// The shell exited. `quick_failure`: it failed right after starting, so the tab should
    /// stay to show why.
    Exited { quick_failure: bool },
    /// Cmd+click (Ctrl+click off macOS) on a web address, or Open Link in its right-click
    /// menu: open it.
    OpenLink(String),
    /// "Add to Claude" in the right-click menu, with the selected text.
    AddToClaude(String),
}

/// The right-click menu.
struct TextMenu {
    at: Point<Pixels>,
    /// The web address that was clicked.
    link: Option<String>,
    /// The text selected when the menu opened: output that comes in while it is open can take
    /// the selection away.
    selected: Option<String>,
}

/// Where the cells were drawn in the last frame, for mapping the mouse to cells.
#[derive(Clone, Copy, Default)]
struct Layout {
    origin: Point<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    columns: usize,
    lines: usize,
}

impl Layout {
    /// The cell under a window position: (line, column, on its right half).
    fn cell_at(&self, position: Point<Pixels>) -> (usize, usize, bool) {
        if self.cell_width <= px(0.) || self.line_height <= px(0.) {
            return (0, 0, false);
        }
        let x = ((position.x - self.origin.x) / self.cell_width).max(0.);
        let y = ((position.y - self.origin.y) / self.line_height).max(0.);
        let column = (x as usize).min(self.columns.saturating_sub(1));
        let line = (y as usize).min(self.lines.saturating_sub(1));
        (line, column, x.fract() > 0.5)
    }
}

pub struct TerminalView {
    /// `None` while it starts, and when it could not ([`Self::error`]).
    terminal: Option<Arc<Terminal>>,
    /// It takes long enough to start to say so.
    show_loader: bool,
    /// Why the shell could not be started.
    error: Option<SharedString>,
    focus: FocusHandle,
    layout: Rc<Cell<Layout>>,
    started: Instant,
    exited: bool,
    /// Commands to type once the shell is ready.
    pending_run: Option<String>,
    last_output: Option<Instant>,
    /// The shell has shown its prompt at least once (it turned on bracketed paste).
    seen_prompt: bool,
    selecting: bool,
    /// Wheel movement not yet worth a whole line.
    scroll_rest: Pixels,
    /// Where the mouse is over the terminal, and the web address under it (underlined).
    mouse: Option<Point<Pixels>>,
    hovered_link: Option<ScreenLink>,
    /// Cmd (Ctrl off macOS) is held: the address under the mouse opens on a click.
    link_modifier: bool,
    menu: Option<TextMenu>,
    _events: Task<()>,
    _run: Option<Task<()>>,
}

impl EventEmitter<TerminalViewEvent> for TerminalView {}

impl ui::MenuOwner for TerminalView {
    fn close_menu(&mut self) {
        self.menu = None;
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// The terminal colours, from the theme tokens.
fn palette() -> Palette {
    let base = if theme::is_light() { Palette::light() } else { Palette::default() };
    Palette { foreground: Rgb::hex(theme::TEXT.value()), background: Rgb::hex(theme::PANEL.value()), ..base }
}

fn color(rgb: Rgb) -> Hsla {
    gpui_kit::rgb(((rgb.r as u32) << 16) | ((rgb.g as u32) << 8) | rgb.b as u32).into()
}

impl TerminalView {
    /// Starts the user's shell in `cwd`, as soon as the PATH for it is known: the first time that
    /// takes as long as the user's shell profile, seconds for some.
    pub fn new(cwd: PathBuf, cx: &mut Context<Self>) -> Self {
        let events = cx.spawn(async move |this, cx| {
            let known = cx.background_spawn(async { tandom_core::env::path() });
            let loader = cx.spawn({
                let this = this.clone();
                async move |cx| {
                    cx.background_executor().timer(LOADER_AFTER).await;
                    this.update(cx, |this, cx| {
                        this.show_loader = true;
                        cx.notify();
                    })
                    .ok();
                }
            });
            known.await;
            drop(loader);
            let Ok(events) = this.update(cx, |this, cx| this.start(cwd, cx)) else {
                return;
            };
            while let Ok(event) = events.recv().await {
                if this.update(cx, |this, cx| this.on_event(event, cx)).is_err() {
                    break;
                }
            }
        });
        TerminalView {
            terminal: None,
            show_loader: false,
            error: None,
            focus: cx.focus_handle(),
            layout: Rc::default(),
            started: Instant::now(),
            exited: false,
            pending_run: None,
            last_output: None,
            seen_prompt: false,
            selecting: false,
            scroll_rest: px(0.),
            mouse: None,
            hovered_link: None,
            link_modifier: false,
            menu: None,
            _events: events,
            _run: None,
        }
    }

    /// Starts the shell. Here and not in the background: a thread there has signals blocked, and
    /// the shell and all it runs would inherit that.
    fn start(&mut self, cwd: PathBuf, cx: &mut Context<Self>) -> async_channel::Receiver<TerminalEvent> {
        let (tx, rx) = async_channel::unbounded::<TerminalEvent>();
        let started = Terminal::start(
            TerminalOptions { cwd, program: None, columns: 100, lines: 24, palette: palette() },
            move |event| {
                let _ = tx.send_blocking(event);
            },
        );
        match started {
            Ok(terminal) => self.terminal = Some(Arc::new(terminal)),
            Err(message) => {
                self.error = Some(message.into());
                self.pending_run = None;
            }
        }
        self.started = Instant::now();
        cx.notify();
        rx
    }

    /// The shell is not there yet.
    fn starting(&self) -> bool {
        self.terminal.is_none() && self.error.is_none()
    }

    fn on_event(&mut self, event: TerminalEvent, cx: &mut Context<Self>) {
        match event {
            TerminalEvent::Changed => {
                self.last_output = Some(Instant::now());
                if !self.seen_prompt && self.terminal.as_ref().is_some_and(|t| t.accepts_paste()) {
                    self.seen_prompt = true;
                }
                // the text under the mouse may have changed or moved
                if self.mouse.is_some() {
                    self.update_hovered_link();
                }
                cx.notify();
            }
            TerminalEvent::Copy(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            TerminalEvent::Title(_) | TerminalEvent::Bell => {}
            TerminalEvent::Exited(code) => {
                self.exited = true;
                let quick_failure = code != Some(0) && self.started.elapsed() < Duration::from_secs(2);
                cx.emit(TerminalViewEvent::Exited { quick_failure });
                cx.notify();
            }
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    /// The shell can take commands now without interrupting anything: it waits at its prompt
    /// (shells turn bracketed paste on there and off while a command runs), or it is still
    /// starting up and [`Self::run_when_ready`] will wait for that prompt.
    pub fn takes_commands(&self) -> bool {
        let Some(terminal) = &self.terminal else {
            return self.starting() && self.pending_run.is_none();
        };
        if self.exited || self.pending_run.is_some() || terminal.alt_screen() {
            return false;
        }
        terminal.accepts_paste() || (!self.seen_prompt && self.started.elapsed() < RUN_MAX_WAIT)
    }

    /// A command runs in the shell, or is about to (typed once the shell is ready).
    pub fn busy(&self) -> bool {
        !self.exited && (self.pending_run.is_some() || self.terminal.as_ref().is_some_and(|terminal| terminal.command_running()))
    }

    /// Commands given to [`Self::run_when_ready`] are still to be typed.
    pub fn run_pending(&self) -> bool {
        !self.exited && self.pending_run.is_some()
    }

    /// The command running asks for a password.
    pub fn asks_password(&self) -> bool {
        self.terminal.as_ref().is_some_and(|terminal| terminal.asks_password())
    }

    /// Types `text` into the running command, as the user would.
    pub fn type_text(&self, text: &str) {
        if let Some(terminal) = &self.terminal {
            terminal.type_text(text);
        }
    }

    /// Presses a key of `INPUT_KEYS` in the running command.
    pub fn press_key(&self, key: &str) {
        let (key, ctrl) = key.strip_prefix("ctrl+").map_or((key, false), |key| (key, true));
        let typed = (key == "space").then_some(" ");
        if let Some(terminal) = &self.terminal {
            terminal.key(key, typed, KeyMods { ctrl, ..KeyMods::default() });
        }
    }

    /// Ctrl+C; what was still to be typed is not typed any more.
    pub fn interrupt(&mut self, cx: &mut Context<Self>) {
        self.pending_run = None;
        if let Some(terminal) = &self.terminal {
            terminal.interrupt();
        }
        cx.notify();
    }

    /// Types `commands` (as a paste, then Enter) as soon as the shell is ready for them.
    pub fn run_when_ready(&mut self, commands: String, cx: &mut Context<Self>) {
        self.pending_run = Some(commands);
        self._run = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(50)).await;
            let done = this.update(cx, |this, cx| this.flush_run(cx)).unwrap_or(true);
            if done {
                break;
            }
        }));
    }

    /// Types the queued commands when the shell looks ready; true when nothing is left to do.
    fn flush_run(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(terminal) = self.terminal.clone() else {
            return !self.starting();
        };
        if self.pending_run.is_none() || self.exited {
            return true;
        }
        let quiet = self.last_output.is_some_and(|at| at.elapsed() >= RUN_QUIET);
        if terminal.accepts_paste() || quiet || self.started.elapsed() >= RUN_MAX_WAIT {
            if let Some(commands) = self.pending_run.take() {
                terminal.run(&commands);
                cx.notify();
            }
            return true;
        }
        false
    }

    // ----- input ---------------------------------------------------------------------------

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(terminal) = self.terminal.clone() else {
            return;
        };
        let keystroke = &event.keystroke;
        let m = keystroke.modifiers;
        // Shift+PageUp/PageDown scroll the history, as in most terminals.
        if m.shift && !m.control && !m.alt && !m.platform && !terminal.alt_screen() {
            if let "pageup" | "pagedown" = keystroke.key.as_str() {
                terminal.scroll_page(keystroke.key == "pageup");
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }
        let mods = KeyMods { ctrl: m.control, alt: m.alt, shift: m.shift, cmd: m.platform };
        if terminal.key(&keystroke.key, keystroke.key_char.as_deref(), mods) {
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn copy(&mut self, _: &Copy, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.terminal.as_ref().and_then(|t| t.selection_text()) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn paste(&mut self, _: &Paste, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(terminal) = self.terminal.clone() else {
            return;
        };
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            terminal.paste(&text);
            cx.notify();
        }
    }

    fn select_all(&mut self, _: &SelectAll, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(terminal) = &self.terminal {
            terminal.select_all();
            cx.notify();
        }
    }

    /// The last `lines` lines of output, for the agent's `terminal_read`; `None` without a shell.
    pub fn recent_text(&self, lines: usize) -> Option<String> {
        if self.starting() {
            return Some(String::new());
        }
        Some(self.terminal.as_ref()?.recent_text(lines))
    }

    /// What "Add to Claude" takes from this terminal: the selected text, else the last
    /// [`CAPTURE_LINES`] lines of output. The flag says it is the selection. `None` when there
    /// is nothing to take (no shell, or nothing printed yet).
    pub fn capture(&self) -> Option<(String, bool)> {
        let terminal = self.terminal.as_ref()?;
        if let Some(selected) = terminal.selection_text().filter(|text| !text.trim().is_empty()) {
            return Some((selected, true));
        }
        Some((terminal.recent_text(CAPTURE_LINES), false)).filter(|(text, _)| !text.trim().is_empty())
    }

    /// Looks up the web address under the mouse again; true when that changed what is drawn.
    fn update_hovered_link(&mut self) -> bool {
        let link = match (&self.terminal, self.mouse) {
            (Some(terminal), Some(position)) if !self.selecting => {
                let (line, column, _) = self.layout.get().cell_at(position);
                terminal.link_at(line, column)
            }
            _ => None,
        };
        let changed = link != self.hovered_link;
        self.hovered_link = link;
        changed
    }

    fn on_modifiers_changed(&mut self, event: &ModifiersChangedEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let held = event.modifiers.secondary(cx);
        if held != self.link_modifier {
            self.link_modifier = held;
            if self.hovered_link.is_some() {
                cx.notify();
            }
        }
    }

    fn on_hover(&mut self, hovered: &bool, _window: &mut Window, cx: &mut Context<Self>) {
        if !*hovered {
            self.mouse = None;
            if self.update_hovered_link() {
                cx.notify();
            }
        }
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        let Some(terminal) = self.terminal.clone() else {
            return;
        };
        let (line, column, right) = self.layout.get().cell_at(event.position);
        // Cmd+click on an address opens it, as in iTerm and PhpStorm's terminal
        if event.modifiers.secondary(cx) && event.click_count == 1 {
            if let Some(link) = terminal.link_at(line, column) {
                cx.emit(TerminalViewEvent::OpenLink(link.url));
                return;
            }
        }
        let kind = match event.click_count {
            2 => SelectionKind::Word,
            n if n >= 3 => SelectionKind::Line,
            _ => SelectionKind::Simple,
        };
        terminal.select_start(line, column, right, kind);
        self.selecting = true;
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _window: &mut Window, cx: &mut Context<Self>) {
        self.mouse = Some(event.position);
        self.link_modifier = event.modifiers.secondary(cx);
        if self.update_hovered_link() {
            cx.notify();
        }
        if !self.selecting || event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        if let Some(terminal) = &self.terminal {
            let (line, column, right) = self.layout.get().cell_at(event.position);
            terminal.select_update(line, column, right);
            cx.notify();
        }
    }

    /// A right-click: the menu for the selection, or else for the word under the mouse, which gets
    /// selected. On a web address the menu also has the rows for that.
    fn on_right_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        let Some(terminal) = &self.terminal else {
            return;
        };
        let (line, column, _) = self.layout.get().cell_at(event.position);
        let link = terminal.link_at(line, column).map(|link| link.url);
        // (an address has Copy Link; as a word it would be cut off at the colon)
        if link.is_none() {
            terminal.select_at(line, column);
        }
        self.selecting = false;
        self.menu = Some(TextMenu { at: event.position, link, selected: terminal.selection_text() });
        cx.notify();
    }

    fn render_menu(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let TextMenu { at, link, selected } = self.menu.as_ref()?;
        let mut popup = ui::menu_popup(px(220.), cx).id("terminal-menu");
        if let Some(url) = link {
            let open = url.clone();
            let rows = ui::link_menu_rows("terminal-link-menu", url, cx, Box::new(move |_, _, cx| cx.emit(TerminalViewEvent::OpenLink(open.clone()))));
            popup = popup.children(rows).child(ui::menu_separator());
        }
        let copy_hint = keys::hint("terminal-copy", cx);
        let (copy, add) = match selected {
            Some(text) => {
                let (copied, added) = (text.clone(), text.clone());
                (
                    ui::menu_item("terminal-menu-copy", "Copy", copy_hint, cx, Box::new(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copied.clone())))),
                    ui::menu_item("terminal-menu-add-to-claude", "Add to Claude", "", cx, Box::new(move |_, _, cx| cx.emit(TerminalViewEvent::AddToClaude(added.clone())))),
                )
            }
            None => (ui::menu_item_disabled("terminal-menu-copy", "Copy", copy_hint), ui::menu_item_disabled("terminal-menu-add-to-claude", "Add to Claude", "")),
        };
        let paste = ui::menu_item("terminal-menu-paste", "Paste", keys::hint("terminal-paste", cx), cx, Box::new(|this: &mut Self, window, cx| this.paste(&Paste, window, cx)));
        let select_all = ui::menu_item("terminal-menu-select-all", "Select All", keys::hint("terminal-select-all", cx), cx, Box::new(|this: &mut Self, window, cx| this.select_all(&SelectAll, window, cx)));
        let popup = popup.child(copy).child(paste).child(select_all).child(ui::menu_separator()).child(add);
        Some(ui::context_menu(*at, 1, popup))
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _window: &mut Window, _cx: &mut Context<Self>) {
        self.selecting = false;
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(terminal) = self.terminal.clone() else {
            return;
        };
        let layout = self.layout.get();
        let line_height = if layout.line_height > px(0.) { layout.line_height } else { px(17.) };
        self.scroll_rest += event.delta.pixel_delta(line_height).y;
        let lines = (self.scroll_rest / line_height) as i32;
        if lines != 0 {
            self.scroll_rest -= line_height * lines as f32;
            let (line, column, _) = layout.cell_at(event.position);
            terminal.scroll(lines, line, column);
            self.update_hovered_link();
            cx.notify();
        }
        cx.stop_propagation();
    }

    // ----- drawing -------------------------------------------------------------------------

    fn render_screen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let terminal = self.terminal.clone();
        let layout_slot = self.layout.clone();
        let focus = self.focus.clone();
        let family = cx.theme().mono_font_family.clone();
        let font_size = cx.theme().mono_font_size;
        let font = Font {
            family,
            features: FontFeatures::disable_ligatures(),
            fallbacks: None,
            weight: FontWeight::NORMAL,
            style: FontStyle::Normal,
        };
        let measure_font = font.clone();
        let link = self.hovered_link.clone();
        canvas(
            move |bounds, window, _cx| {
                let text_system = window.text_system();
                let font_id = text_system.resolve_font(&measure_font);
                let cell_width = text_system.advance(font_id, font_size, 'm').map(|size| size.width).unwrap_or(font_size * 0.6);
                let line_height = (font_size * LINE_HEIGHT).round();
                let inner = bounds.size.width - padding_size() * 2.;
                let columns = ((inner / cell_width).floor() as usize).max(2);
                let lines = (((bounds.size.height - padding_size()) / line_height).floor() as usize).max(1);
                let origin = point(bounds.origin.x + padding_size(), bounds.origin.y + padding_size() / 2.);
                layout_slot.set(Layout { origin, cell_width, line_height, columns, lines });
                let screen = terminal.map(|terminal| {
                    terminal.resize(columns, lines, f32::from(cell_width), f32::from(line_height));
                    terminal.set_palette(palette());
                    terminal.screen()
                });
                (screen, origin, cell_width, line_height)
            },
            move |_bounds, (screen, origin, cell_width, line_height), window, cx| {
                if let Some(screen) = screen {
                    let focused = focus.is_focused(window);
                    paint_screen(&screen, &font, font_size, origin, cell_width, line_height, focused, window, cx);
                    // the web address under the mouse is underlined: Cmd+click opens it
                    for &(line, column, cells) in link.iter().flat_map(|link| &link.spans) {
                        let left = origin.x + cell_width * column as f32;
                        let bottom = origin.y + line_height * (line + 1) as f32 - px(2.);
                        window.paint_quad(fill(Bounds::new(point(left, bottom), size(cell_width * cells as f32, px(1.))), theme::accent()));
                    }
                }
            },
        )
        .size_full()
    }
}

/// Paints backgrounds, the selection, the cursor and the text of a screen.
#[allow(clippy::too_many_arguments)]
fn paint_screen(
    screen: &Screen,
    font: &Font,
    font_size: Pixels,
    origin: Point<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    focused: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let cell_bounds = |line: usize, column: usize, cells: usize| {
        Bounds::new(
            point(origin.x + cell_width * column as f32, origin.y + line_height * line as f32),
            size(cell_width * cells as f32, line_height),
        )
    };
    let selection = theme::text_selection();
    // Backgrounds first, so wide glyphs and italics are not cut by a neighbour's background.
    for (line, runs) in screen.rows.iter().enumerate() {
        for run in runs {
            let bg = if run.selected { Some(selection) } else { run.bg.map(color) };
            if let Some(bg) = bg {
                window.paint_quad(fill(cell_bounds(line, run.column, run.cells), bg));
            }
        }
    }
    let cursor_color = theme::text();
    let mut cursor_text: Option<(usize, usize, Rgb)> = None;
    if let Some(cursor) = screen.cursor {
        let cells = if cursor.wide { 2 } else { 1 };
        let bounds = cell_bounds(cursor.line, cursor.column, cells);
        match (cursor.shape, focused) {
            (CursorShape::Block, true) => {
                window.paint_quad(fill(bounds, cursor_color));
                cursor_text = Some((cursor.line, cursor.column, Rgb::hex(theme::PANEL.value())));
            }
            (CursorShape::Block, false) => window.paint_quad(outline(bounds, cursor_color, BorderStyle::Solid)),
            (CursorShape::Beam, _) => window.paint_quad(fill(Bounds::new(bounds.origin, size(px(2.), line_height)), cursor_color)),
            (CursorShape::Underline, _) => window.paint_quad(fill(
                Bounds::new(point(bounds.origin.x, bounds.bottom() - px(2.)), size(bounds.size.width, px(2.))),
                cursor_color,
            )),
        }
    }
    for (line, runs) in screen.rows.iter().enumerate() {
        for run in runs {
            if run.text.trim().is_empty() && !run.underline && !run.strike {
                continue;
            }
            let mut run_font = font.clone();
            if run.bold {
                run_font.weight = FontWeight::BOLD;
            }
            if run.italic {
                run_font.style = FontStyle::Italic;
            }
            let fg = color(run.fg);
            let paint_text = |text: String, column: usize, fg: Hsla, window: &mut Window, cx: &mut App| {
                let len = text.len();
                let shaped = window.text_system().shape_line(
                    text.into(),
                    font_size,
                    &[TextRun {
                        len,
                        font: run_font.clone(),
                        color: fg,
                        background_color: None,
                        underline: run.underline.then(|| UnderlineStyle { thickness: px(1.), color: Some(fg), wavy: false }),
                        strikethrough: run.strike.then(|| StrikethroughStyle { thickness: px(1.), color: Some(fg) }),
                    }],
                    None,
                );
                let at = point(origin.x + cell_width * column as f32, origin.y + line_height * line as f32);
                let _ = shaped.paint(at, line_height, TextAlign::Left, None, window, cx);
            };
            match cursor_text.filter(|(l, c, _)| *l == line && *c >= run.column && *c < run.column + run.cells) {
                // The character under a block cursor is drawn in the background colour.
                Some((_, column, under)) => {
                    let chars: Vec<char> = run.text.chars().collect();
                    for (ix, ch) in chars.iter().enumerate() {
                        let at = run.column + ix;
                        let ink = if at == column { color(under) } else { fg };
                        paint_text(ch.to_string(), at, ink, window, cx);
                    }
                }
                None => paint_text(run.text.clone(), run.column, fg, window, cx),
            }
        }
    }
}

/// How many lines of output a screen reader gets.
const SAID_LINES: usize = 60;

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The screen is painted, not made of elements: a screen reader gets the last lines as text.
        let said = window.is_a11y_active().then(|| self.recent_text(SAID_LINES).unwrap_or_default());
        let body = match &self.error {
            Some(error) => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .px(px(24.))
                .text_color(theme::red_text())
                .child(error.clone())
                .into_any_element(),
            None if self.starting() => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .text_color(theme::muted())
                .when(self.show_loader, |body| {
                    body.child(Spinner::new().with_size(px(14.)).color(theme::muted())).child("Starting the terminal…")
                })
                .into_any_element(),
            None => self.render_screen(cx).into_any_element(),
        };
        div()
            .id("terminal")
            .role(Role::MultilineTextInput)
            .aria_label("Terminal")
            .when_some(said, |terminal, said| terminal.aria_value(said))
            .key_context("Terminal")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .overflow_hidden()
            .cursor(if self.hovered_link.is_some() && self.link_modifier { CursorStyle::PointingHand } else { CursorStyle::IBeam })
            .on_key_down(cx.listener(Self::on_key_down))
            .on_modifiers_changed(cx.listener(Self::on_modifiers_changed))
            .on_hover(cx.listener(Self::on_hover))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::select_all))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_mouse_down))
            .on_scroll(cx.listener(Self::on_scroll))
            .child(body)
            .children(self.render_menu(cx))
    }
}
