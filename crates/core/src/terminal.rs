//! An interactive terminal: the user's shell in a pseudo terminal, with a VT parser and the
//! screen grid (`alacritty_terminal`). No GUI code: the UI asks for a [`Screen`] (styled runs
//! per visible line) and draws it, and hands keys, pastes, scrolling and selections back.
//!
//! Threads: `alacritty_terminal` reads the PTY on its own thread and updates the grid behind a
//! mutex. `on_event` is called on that thread; send the events over a channel to the UI.
//! Dropping a [`Terminal`] stops that thread, which closes the PTY and hangs up the shell
//! (and with it the programs it runs in the foreground).

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use alacritty_terminal::event::{Event as AlacEvent, EventListener, OnResize, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, TermMode};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::{Color, CursorShape as AlacCursorShape, NamedColor, Rgb as AlacRgb};
use alacritty_terminal::Term;

use crate::proc::lock;

/// Lines kept above the screen.
pub const SCROLLBACK: usize = 10_000;

/// A colour as red, green, blue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn hex(hex: u32) -> Rgb {
        Rgb { r: (hex >> 16) as u8, g: (hex >> 8) as u8, b: hex as u8 }
    }

    /// `self` moved `t` (0..1) of the way to `other`.
    fn mix(self, other: Rgb, t: f32) -> Rgb {
        let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round().clamp(0., 255.) as u8;
        Rgb { r: m(self.r, other.r), g: m(self.g, other.g), b: m(self.b, other.b) }
    }
}

/// The colours a terminal draws with. The 256-colour cube and the grey ramp are derived.
#[derive(Debug, Clone, PartialEq)]
pub struct Palette {
    pub foreground: Rgb,
    pub background: Rgb,
    /// Black, red, green, yellow, blue, magenta, cyan, white, then their bright versions.
    pub ansi: [Rgb; 16],
}

impl Default for Palette {
    /// A dark palette that sits on the app's panel colour.
    fn default() -> Self {
        Palette {
            foreground: Rgb::hex(0xdfe1e5),
            background: Rgb::hex(0x1e1f22),
            ansi: [
                Rgb::hex(0x2b2d30),
                Rgb::hex(0xf0706a),
                Rgb::hex(0x73bd79),
                Rgb::hex(0xe2b45a),
                Rgb::hex(0x6fa3f7),
                Rgb::hex(0xc58ae6),
                Rgb::hex(0x4fc1c9),
                Rgb::hex(0xc9ccd1),
                Rgb::hex(0x6f737a),
                Rgb::hex(0xff8f87),
                Rgb::hex(0x93d998),
                Rgb::hex(0xf5cc7a),
                Rgb::hex(0x94bdff),
                Rgb::hex(0xdca6f5),
                Rgb::hex(0x7ad9e0),
                Rgb::hex(0xffffff),
            ],
        }
    }
}

impl Palette {
    /// The same for a light panel. "White" is a grey here: programs write text in it.
    pub fn light() -> Self {
        Palette {
            foreground: Rgb::hex(0x1f2328),
            background: Rgb::hex(0xffffff),
            ansi: [
                Rgb::hex(0x1f2328),
                Rgb::hex(0xc0362c),
                Rgb::hex(0x1f7a34),
                Rgb::hex(0x8a5a00),
                Rgb::hex(0x2563c4),
                Rgb::hex(0x8e3bb5),
                Rgb::hex(0x0b7285),
                Rgb::hex(0x5b626e),
                Rgb::hex(0x6b727e),
                Rgb::hex(0xcc3a2f),
                Rgb::hex(0x237f3a),
                Rgb::hex(0x946100),
                Rgb::hex(0x2f6bd0),
                Rgb::hex(0x9a45c2),
                Rgb::hex(0x127a8d),
                Rgb::hex(0x3f4652),
            ],
        }
    }

    /// Colour `index` of the 256-colour table.
    pub fn indexed(&self, index: u8) -> Rgb {
        match index {
            0..=15 => self.ansi[index as usize],
            16..=231 => {
                let i = index - 16;
                let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
                Rgb { r: level(i / 36), g: level((i / 6) % 6), b: level(i % 6) }
            }
            232..=255 => {
                let v = 8 + (index - 232) * 10;
                Rgb { r: v, g: v, b: v }
            }
        }
    }
}

/// What a terminal tells the UI. Called on the PTY thread.
#[derive(Debug, Clone, PartialEq)]
pub enum TerminalEvent {
    /// The screen changed: draw it again. Sent once until [`Terminal::screen`] was called.
    Changed,
    /// The program set the window title (`\e]0;title\a`); empty resets it.
    Title(String),
    /// The program asked to put text on the clipboard (OSC 52).
    Copy(String),
    Bell,
    /// The shell exited; the terminal shows its last screen and takes no more input.
    Exited(Option<i32>),
}

/// How to start a terminal.
#[derive(Debug, Clone, Default)]
pub struct TerminalOptions {
    /// Working folder of the shell.
    pub cwd: PathBuf,
    /// Program and arguments. `None`: the user's login shell (`$SHELL -l`).
    pub program: Option<(String, Vec<String>)>,
    pub columns: u16,
    pub lines: u16,
    pub palette: Palette,
}

/// Cursor shapes the UI draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Underline,
    Beam,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    /// Line on screen (0 = top of the visible area) and column.
    pub line: usize,
    pub column: usize,
    pub shape: CursorShape,
    /// The cell under the cursor holds a double-width character.
    pub wide: bool,
}

/// A stretch of cells on one line with the same look.
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    /// First column.
    pub column: usize,
    /// Number of cells it covers (a wide character covers two).
    pub cells: usize,
    pub text: String,
    pub fg: Rgb,
    /// `None`: the terminal's background (draw nothing).
    pub bg: Option<Rgb>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    /// Part of the mouse selection.
    pub selected: bool,
}

/// A web address on the screen (see [`Terminal::link_at`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenLink {
    /// What to open, with a scheme.
    pub url: String,
    /// The cells it covers, per visible line: `(line, first column, columns)`. More than one when
    /// the address wraps onto the next line.
    pub spans: Vec<(usize, usize, usize)>,
}

/// The visible part of a terminal, ready to draw.
#[derive(Debug, Clone, PartialEq)]
pub struct Screen {
    pub columns: usize,
    pub lines: usize,
    /// One entry per visible line, top to bottom.
    pub rows: Vec<Vec<Run>>,
    /// `None` when hidden by the program or scrolled out of view.
    pub cursor: Option<Cursor>,
    /// How many lines the view is scrolled up into the history (0 = at the bottom).
    pub scrolled: usize,
    /// Lines of history above the screen.
    pub history: usize,
}

impl Screen {
    /// The text of each visible line, trailing spaces removed.
    #[cfg(test)]
    pub fn text_lines(&self) -> Vec<String> {
        self.rows
            .iter()
            .map(|runs| {
                let mut line = String::new();
                for run in runs {
                    while line.chars().count() < run.column {
                        line.push(' ');
                    }
                    line.push_str(&run.text);
                }
                line.trim_end().to_string()
            })
            .collect()
    }
}

/// What a selection grabs: characters, words (double click) or lines (triple click).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionKind {
    Simple,
    Word,
    Line,
}

/// Size of the text area in cells and pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Size {
    columns: usize,
    lines: usize,
    cell_width: u16,
    cell_height: u16,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.lines
    }

    fn screen_lines(&self) -> usize {
        self.lines
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

impl Size {
    fn window_size(&self) -> WindowSize {
        WindowSize {
            num_lines: self.lines as u16,
            num_cols: self.columns as u16,
            cell_width: self.cell_width,
            cell_height: self.cell_height,
        }
    }
}

type EventFn = Box<dyn Fn(TerminalEvent) + Send + Sync>;

/// Receives the emulator's events on the PTY thread.
#[derive(Clone)]
struct Listener {
    on_event: Arc<EventFn>,
    /// The PTY writer, set right after the event loop is made (the terminal needs the listener
    /// first). Answers to the program's queries (cursor position, colours) go through it.
    pty: Arc<Mutex<Option<EventLoopSender>>>,
    palette: Arc<Mutex<Palette>>,
    size: Arc<Mutex<Size>>,
    /// A `Changed` was sent and the UI did not read the screen since.
    pending: Arc<AtomicBool>,
}

impl Listener {
    fn write(&self, text: String) {
        if let Some(pty) = self.pty.lock().ok().and_then(|pty| pty.clone()) {
            let _ = pty.send(Msg::Input(Cow::Owned(text.into_bytes())));
        }
    }
}

impl EventListener for Listener {
    fn send_event(&self, event: AlacEvent) {
        match event {
            AlacEvent::Wakeup => {
                if !self.pending.swap(true, Ordering::AcqRel) {
                    (self.on_event)(TerminalEvent::Changed);
                }
            }
            AlacEvent::Title(title) => (self.on_event)(TerminalEvent::Title(title)),
            AlacEvent::ResetTitle => (self.on_event)(TerminalEvent::Title(String::new())),
            AlacEvent::ClipboardStore(_, text) => (self.on_event)(TerminalEvent::Copy(text)),
            AlacEvent::Bell => (self.on_event)(TerminalEvent::Bell),
            AlacEvent::PtyWrite(text) => self.write(text),
            AlacEvent::ColorRequest(index, format) => {
                let rgb = {
                    let palette = lock(&self.palette);
                    match index {
                        0..=255 => palette.indexed(index as u8),
                        i if i == NamedColor::Background as usize => palette.background,
                        _ => palette.foreground,
                    }
                };
                self.write(format(AlacRgb { r: rgb.r, g: rgb.g, b: rgb.b }));
            }
            AlacEvent::TextAreaSizeRequest(format) => {
                let size = self.size.lock().map(|size| size.window_size()).ok();
                if let Some(size) = size {
                    self.write(format(size));
                }
            }
            AlacEvent::ChildExit(status) => (self.on_event)(TerminalEvent::Exited(status.code())),
            AlacEvent::Exit => (self.on_event)(TerminalEvent::Exited(None)),
            // Reading the clipboard is not offered to programs.
            AlacEvent::ClipboardLoad(..) | AlacEvent::MouseCursorDirty | AlacEvent::CursorBlinkingChange => {}
        }
    }
}

/// The PTY as the event loop reads it, see [`PtyReader`]; all else is alacritty's.
struct Pty {
    pty: tty::Pty,
    reader: PtyReader,
}

/// Linux says `EIO` once the program has exited and everything is read, where macOS says end of file. On
/// an error the event loop drops what it had read but not yet shown (the screen was being drawn),
/// so the last lines of a program could get lost. As end of file they are shown.
struct PtyReader(std::fs::File);

impl std::io::Read for PtyReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self.0.read(buf) {
            Err(e) if e.raw_os_error() == Some(libc::EIO) => Ok(0),
            result => result,
        }
    }
}

impl tty::EventedReadWrite for Pty {
    type Reader = PtyReader;
    type Writer = std::fs::File;

    unsafe fn register(&mut self, poll: &Arc<polling::Poller>, interest: polling::Event, mode: polling::PollMode) -> std::io::Result<()> {
        // SAFETY: the caller's promise (it deregisters before the PTY is dropped) is passed on
        unsafe { self.pty.register(poll, interest, mode) }
    }

    fn reregister(&mut self, poll: &Arc<polling::Poller>, interest: polling::Event, mode: polling::PollMode) -> std::io::Result<()> {
        self.pty.reregister(poll, interest, mode)
    }

    fn deregister(&mut self, poll: &Arc<polling::Poller>) -> std::io::Result<()> {
        self.pty.deregister(poll)
    }

    fn reader(&mut self) -> &mut PtyReader {
        &mut self.reader
    }

    fn writer(&mut self) -> &mut std::fs::File {
        self.pty.writer()
    }
}

impl tty::EventedPty for Pty {
    fn next_child_event(&mut self) -> Option<tty::ChildEvent> {
        self.pty.next_child_event()
    }
}

impl OnResize for Pty {
    fn on_resize(&mut self, size: WindowSize) {
        self.pty.on_resize(size);
    }
}

/// One running shell with its screen.
pub struct Terminal {
    term: Arc<FairMutex<Term<Listener>>>,
    pty: EventLoopSender,
    palette: Arc<Mutex<Palette>>,
    size: Arc<Mutex<Size>>,
    pending: Arc<AtomicBool>,
    exited: Arc<AtomicBool>,
    /// The shell's process and a handle on its PTY of our own, to see what runs in front.
    shell_pid: libc::pid_t,
    master: std::fs::File,
}

impl Terminal {
    /// Starts the shell in `options.cwd`. Errors when the PTY or the program can not be started.
    pub fn start(options: TerminalOptions, on_event: impl Fn(TerminalEvent) + Send + Sync + 'static) -> Result<Terminal, String> {
        let size = Size {
            columns: options.columns.max(2) as usize,
            lines: options.lines.max(1) as usize,
            cell_width: 8,
            cell_height: 16,
        };
        let palette = Arc::new(Mutex::new(options.palette.clone()));
        let exited = Arc::new(AtomicBool::new(false));
        let on_event: EventFn = {
            let exited = exited.clone();
            Box::new(move |event| {
                if matches!(event, TerminalEvent::Exited(_)) {
                    // ChildExit and then Exit: tell the UI once.
                    if exited.swap(true, Ordering::AcqRel) {
                        return;
                    }
                }
                on_event(event)
            })
        };
        let listener = Listener {
            on_event: Arc::new(on_event),
            pty: Arc::default(),
            palette: palette.clone(),
            size: Arc::new(Mutex::new(size)),
            pending: Arc::new(AtomicBool::new(false)),
        };
        let config = Config { scrolling_history: SCROLLBACK, ..Config::default() };
        let term = Arc::new(FairMutex::new(Term::new(config, &size, listener.clone())));

        let cwd = if options.cwd.is_dir() { options.cwd.clone() } else { dirs::home_dir().unwrap_or_default() };
        let mut env = shell_env();
        env.extend(crate::isolate::variables(&cwd));
        let pty_options = tty::Options {
            shell: Some(shell_program(options.program.clone())).flatten(),
            working_directory: Some(cwd),
            drain_on_exit: true,
            env,
        };
        let pty = tty::new(&pty_options, size.window_size(), 0).map_err(|e| format!("Could not start the terminal: {e}"))?;
        let shell_pid = pty.child().id() as libc::pid_t;
        let master = pty.file().try_clone().map_err(|e| format!("Could not start the terminal: {e}"))?;
        let pty = Pty { reader: PtyReader(pty.file().try_clone().map_err(|e| format!("Could not start the terminal: {e}"))?), pty };
        let event_loop = EventLoop::new(term.clone(), listener.clone(), pty, true, false)
            .map_err(|e| format!("Could not start the terminal: {e}"))?;
        let sender = event_loop.channel();
        if let Ok(mut slot) = listener.pty.lock() {
            *slot = Some(sender.clone());
        }
        // Detached: the thread ends after `Msg::Shutdown` (see Drop) or when the shell exits,
        // and dropping its PTY hangs up the shell.
        let _ = event_loop.spawn();
        Ok(Terminal {
            term,
            pty: sender,
            palette,
            size: listener.size.clone(),
            pending: listener.pending.clone(),
            exited,
            shell_pid,
            master,
        })
    }

    /// A command runs in front (a dev server, vim, a test run): the terminal's foreground
    /// process group is not the shell's own. Unlike [`Self::accepts_paste`] this is also right for a
    /// shell without bracketed paste. A job put in the background (`&`) is not seen.
    pub fn command_running(&self) -> bool {
        use std::os::fd::AsRawFd as _;
        if self.has_exited() {
            return false;
        }
        // SAFETY: only reads the foreground group of a descriptor this terminal owns.
        let front = unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) };
        front > 0 && front != self.shell_pid
    }

    /// The program in front reads a line without showing what is typed: it asks for a password
    /// (`sudo`, `ssh`). A shell's or a menu's own line editing hides it too, but reads key by key.
    pub fn asks_password(&self) -> bool {
        use std::os::fd::AsRawFd as _;
        // SAFETY: only reads the settings of a descriptor this terminal owns, into a value that
        // is used when the call says it filled it.
        let mut settings = unsafe { std::mem::zeroed::<libc::termios>() };
        if self.has_exited() || unsafe { libc::tcgetattr(self.master.as_raw_fd(), &mut settings) } != 0 {
            return false;
        }
        settings.c_lflag & libc::ECHO == 0 && settings.c_lflag & libc::ICANON != 0
    }

    /// `text` typed key by key (not pasted), on one line: control characters are left out.
    pub fn type_text(&self, text: &str) {
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        self.input_typed(text.into_bytes());
    }

    /// Ctrl+C, as if typed.
    pub fn interrupt(&self) {
        self.input_typed(vec![0x03]);
    }

    /// The shell has exited.
    pub fn has_exited(&self) -> bool {
        self.exited.load(Ordering::Acquire)
    }

    /// Sends bytes to the program as typed input.
    pub fn write(&self, bytes: impl Into<Cow<'static, [u8]>>) {
        let bytes = bytes.into();
        if bytes.is_empty() || self.has_exited() {
            return;
        }
        let _ = self.pty.send(Msg::Input(bytes));
    }

    /// A key press; `false` when the key means nothing to a terminal (the caller may use it).
    /// Typing scrolls back to the bottom and clears the selection.
    pub fn key(&self, key: &str, key_char: Option<&str>, mods: KeyMods) -> bool {
        let app_cursor = self.mode().contains(TermMode::APP_CURSOR);
        let Some(bytes) = key_bytes(key, key_char, mods, app_cursor, cfg!(target_os = "macos")) else {
            return false;
        };
        self.input_typed(bytes);
        true
    }

    /// Text from the clipboard: bracketed when the program asked for it, so a shell does not
    /// run the lines one by one.
    pub fn paste(&self, text: &str) {
        let bracketed = self.mode().contains(TermMode::BRACKETED_PASTE);
        self.input_typed(paste_bytes(text, bracketed));
    }

    /// Commands to run: pasted, then Enter.
    pub fn run(&self, commands: &str) {
        let bracketed = self.mode().contains(TermMode::BRACKETED_PASTE);
        self.input_typed(run_bytes(commands, bracketed));
    }

    /// The shell enabled bracketed paste, which shells do once their line editor is ready.
    pub fn accepts_paste(&self) -> bool {
        self.mode().contains(TermMode::BRACKETED_PASTE)
    }

    fn input_typed(&self, bytes: Vec<u8>) {
        {
            let mut term = self.term.lock();
            term.scroll_display(Scroll::Bottom);
            term.selection = None;
        }
        self.write(bytes);
    }

    fn mode(&self) -> TermMode {
        *self.term.lock().mode()
    }

    /// The program shows the alternate screen (vim, htop, less).
    pub fn alt_screen(&self) -> bool {
        self.mode().contains(TermMode::ALT_SCREEN)
    }

    /// Resizes the grid and tells the program. Cheap when nothing changed.
    pub fn resize(&self, columns: usize, lines: usize, cell_width: f32, cell_height: f32) {
        let size = Size {
            columns: columns.max(2),
            lines: lines.max(1),
            cell_width: cell_width.round().clamp(1., 1000.) as u16,
            cell_height: cell_height.round().clamp(1., 1000.) as u16,
        };
        {
            let Ok(mut current) = self.size.lock() else { return };
            if *current == size {
                return;
            }
            *current = size;
        }
        self.term.lock().resize(size);
        let _ = self.pty.send(Msg::Resize(size.window_size()));
    }

    /// Mouse wheel by `lines` (positive = up). Scrolls the history; in a full-screen program
    /// the wheel is passed on (as wheel events when it reports the mouse, else as arrow keys).
    pub fn scroll(&self, lines: i32, line: usize, column: usize) {
        if lines == 0 {
            return;
        }
        let mode = self.mode();
        if mode.intersects(TermMode::MOUSE_MODE) {
            let button = if lines > 0 { 64 } else { 65 };
            let report = if mode.contains(TermMode::SGR_MOUSE) {
                format!("\x1b[<{button};{};{}M", column + 1, line + 1)
            } else {
                let byte = |v: usize| (32 + v.min(222) as u8 + 1) as char;
                format!("\x1b[M{}{}{}", (32 + button) as u8 as char, byte(column), byte(line))
            };
            let bytes: Vec<u8> = report.repeat(lines.unsigned_abs().min(10) as usize).into_bytes();
            self.write(bytes);
        } else if mode.contains(TermMode::ALT_SCREEN) && mode.contains(TermMode::ALTERNATE_SCROLL) {
            let arrow = match (lines > 0, mode.contains(TermMode::APP_CURSOR)) {
                (true, true) => "\x1bOA",
                (true, false) => "\x1b[A",
                (false, true) => "\x1bOB",
                (false, false) => "\x1b[B",
            };
            self.write(arrow.repeat(lines.unsigned_abs().min(20) as usize).into_bytes());
        } else {
            self.term.lock().scroll_display(Scroll::Delta(lines));
        }
    }

    /// Scrolls the history by a page (positive = up).
    pub fn scroll_page(&self, up: bool) {
        self.term.lock().scroll_display(if up { Scroll::PageUp } else { Scroll::PageDown });
    }

    /// Starts a mouse selection at a visible cell. `right_half`: the press was on the right
    /// half of the cell.
    pub fn select_start(&self, line: usize, column: usize, right_half: bool, kind: SelectionKind) {
        let mut term = self.term.lock();
        let point = viewport_point(&term, line, column);
        let side = if right_half { Side::Right } else { Side::Left };
        let ty = match kind {
            SelectionKind::Simple => SelectionType::Simple,
            SelectionKind::Word => SelectionType::Semantic,
            SelectionKind::Line => SelectionType::Lines,
        };
        term.selection = Some(Selection::new(ty, point, side));
    }

    /// Moves the end of the selection to a visible cell.
    pub fn select_update(&self, line: usize, column: usize, right_half: bool) {
        let mut term = self.term.lock();
        let point = viewport_point(&term, line, column);
        let side = if right_half { Side::Right } else { Side::Left };
        if let Some(selection) = term.selection.as_mut() {
            selection.update(point, side);
        }
    }

    /// What a right-click at a visible cell takes: the selection when the click is on it, else the
    /// word there. A click on an empty stretch leaves the selection as it is.
    pub fn select_at(&self, line: usize, column: usize) {
        let mut term = self.term.lock();
        let point = viewport_point(&term, line, column);
        let on_selection = term.selection.as_ref().filter(|s| !s.is_empty()).and_then(|s| s.to_range(&*term)).is_some_and(|range| range.contains(point));
        let c = term.grid()[point].c;
        if !on_selection && c != '\0' && !c.is_whitespace() {
            term.selection = Some(Selection::new(SelectionType::Semantic, point, Side::Left));
        }
    }

    /// Selects everything, history included.
    pub fn select_all(&self) {
        let mut term = self.term.lock();
        let top = term.topmost_line();
        let bottom = term.bottommost_line();
        let last = term.last_column();
        let mut selection = Selection::new(SelectionType::Simple, Point::new(top, Column(0)), Side::Left);
        selection.update(Point::new(bottom, last), Side::Right);
        term.selection = Some(selection);
    }

    /// The selected text; `None` when nothing (or only an empty stretch) is selected.
    pub fn selection_text(&self) -> Option<String> {
        let term = self.term.lock();
        let selection = term.selection.as_ref()?;
        if selection.is_empty() {
            return None;
        }
        term.selection_to_string().filter(|text| !text.is_empty())
    }

    /// The last `max_lines` lines of output, history included, as plain text: what "Add to
    /// Claude" sends when nothing is selected. Lines the terminal wrapped are joined again, and
    /// the empty lines under the prompt are left out. Empty when nothing was printed yet.
    pub fn recent_text(&self, max_lines: usize) -> String {
        let term = self.term.lock();
        let last = term.last_column();
        let end = Point::new(term.bottommost_line(), last);
        // Only the rows that are needed: a full history is megabytes, and this holds up the
        // terminal. From the bottom up: past the empty rows, then to the start of enough lines.
        let mut first = term.bottommost_line();
        let mut lines = 0;
        while first > term.topmost_line() {
            // blank as `trim_end` below sees it: a row of coloured spaces is not a line either
            if lines > 0 || !(0..=last.0).all(|column| term.grid()[first][Column(column)].c.is_whitespace()) {
                lines += usize::from(!term.grid()[first - 1i32][last].flags.contains(Flags::WRAPLINE));
            }
            if lines >= max_lines {
                break;
            }
            first -= 1i32;
        }
        let text = term.bounds_to_string(Point::new(first, Column(0)), end);
        let lines: Vec<&str> = text.trim_end().lines().map(str::trim_end).collect();
        lines[lines.len().saturating_sub(max_lines)..].join("\n")
    }

    /// Removes the screen and the history (Cmd+K): the shell redraws its prompt after
    /// a form feed.
    pub fn clear(&self) {
        {
            let mut term = self.term.lock();
            term.grid_mut().clear_history();
            term.selection = None;
        }
        // Ctrl+L: the shell clears the screen and draws its prompt again.
        self.write(b"\x0c".to_vec());
    }

    /// The web address under a visible cell, if any (see [`crate::weblinks`]). A line the
    /// terminal wrapped is read together with the lines it continues on, so a long address
    /// that wraps is found whole.
    pub fn link_at(&self, line: usize, column: usize) -> Option<ScreenLink> {
        let term = self.term.lock();
        let grid = term.grid();
        let at = viewport_point(&term, line, column);
        let last = term.last_column();
        let wraps = |l: i32| grid[Line(l)][last].flags.contains(Flags::WRAPLINE);
        // at most a few lines either way: an address is not a page long
        let mut first = at.line.0;
        while first > term.topmost_line().0 && at.line.0 - first < 8 && wraps(first - 1) {
            first -= 1;
        }
        let mut end = at.line.0;
        while end < term.bottommost_line().0 && end - at.line.0 < 8 && wraps(end) {
            end += 1;
        }
        // the text, and the cell each of its characters starts in
        let mut text = String::new();
        let mut cells: Vec<(usize, Point)> = Vec::new();
        let mut l = first;
        while l <= end {
            for c in 0..term.columns() {
                let cell = &grid[Line(l)][Column(c)];
                if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                    continue;
                }
                cells.push((text.len(), Point::new(Line(l), Column(c))));
                text.push(if cell.c == '\0' || cell.c == '\t' { ' ' } else { cell.c });
            }
            l += 1;
        }
        let cell_of = |byte: usize| cells.partition_point(|(start, _)| *start <= byte).checked_sub(1).map(|ix| cells[ix].1);
        let link = crate::weblinks::find(&text).into_iter().find(|link| {
            let (Some(from), Some(to)) = (cell_of(link.start), cell_of(link.end - 1)) else {
                return false;
            };
            from <= at && at <= to
        })?;
        let from = cell_of(link.start)?;
        let to = cell_of(link.end - 1)?;
        let offset = grid.display_offset() as i32;
        let mut spans = Vec::new();
        let mut l = from.line.0;
        while l <= to.line.0 {
            let start = if l == from.line.0 { from.column.0 } else { 0 };
            let stop = if l == to.line.0 { to.column.0 } else { last.0 };
            let visible = l + offset;
            if visible >= 0 && (visible as usize) < term.screen_lines() {
                spans.push((visible as usize, start, stop + 1 - start));
            }
            l += 1;
        }
        Some(ScreenLink { url: link.url, spans })
    }

    /// The visible lines with their colours, the cursor and the selection.
    pub fn screen(&self) -> Screen {
        self.pending.store(false, Ordering::Release);
        let palette = lock(&self.palette).clone();
        let term = self.term.lock();
        build_screen(&term, &palette)
    }

    /// Other colours from now on, also for what is on the screen already.
    pub fn set_palette(&self, palette: Palette) {
        *lock(&self.palette) = palette;
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.pty.send(Msg::Shutdown);
    }
}

/// The program to start: the given one, else the user's login shell.
fn shell_program(program: Option<(String, Vec<String>)>) -> Option<tty::Shell> {
    if let Some((program, args)) = program {
        return Some(tty::Shell::new(program, args));
    }
    let shell = std::env::var("SHELL").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "/bin/zsh".into());
    Some(tty::Shell::new(shell, vec!["-l".into()]))
}

/// Environment for the shell: the PATH a terminal app would have, a terminal type that
/// programs know, and UTF-8 when the app was started without a locale (from the Dock).
fn shell_env() -> HashMap<String, String> {
    let mut env = HashMap::new();
    env.insert("TERM".into(), "xterm-256color".into());
    env.insert("COLORTERM".into(), "truecolor".into());
    env.insert("TERM_PROGRAM".into(), "Tandom".into());
    env.insert("PATH".into(), crate::env::path().to_string_lossy().into_owned());
    if std::env::var_os("LANG").is_none_or(|lang| lang.is_empty()) {
        env.insert("LANG".into(), "en_US.UTF-8".into());
    }
    env
}

/// The grid point of a visible cell.
fn viewport_point<T>(term: &Term<T>, line: usize, column: usize) -> Point {
    let offset = term.grid().display_offset() as i32;
    let lines = term.screen_lines().max(1);
    let columns = term.columns().max(1);
    Point::new(Line(line.min(lines - 1) as i32 - offset), Column(column.min(columns - 1)))
}

fn build_screen<T: EventListener>(term: &Term<T>, palette: &Palette) -> Screen {
    let content = term.renderable_content();
    let columns = term.columns();
    let lines = term.screen_lines();
    let offset = content.display_offset;
    let colors = content.colors;
    let resolve = |color: Color, bold: bool| -> Rgb {
        match color {
            Color::Spec(rgb) => Rgb { r: rgb.r, g: rgb.g, b: rgb.b },
            Color::Indexed(ix) => {
                // Bold text in one of the 8 normal colours uses the bright one, like most terminals.
                let ix = if bold && ix < 8 { ix + 8 } else { ix };
                colors[ix as usize].map(|c| Rgb { r: c.r, g: c.g, b: c.b }).unwrap_or_else(|| palette.indexed(ix))
            }
            Color::Named(named) => {
                let custom = colors[named].map(|c| Rgb { r: c.r, g: c.g, b: c.b });
                custom.unwrap_or_else(|| match named {
                    NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::Cursor => palette.foreground,
                    NamedColor::Background => palette.background,
                    NamedColor::DimForeground => palette.foreground.mix(palette.background, 0.33),
                    other => {
                        let ix = other as usize;
                        if ix < 16 {
                            let ix = if bold && ix < 8 { ix + 8 } else { ix };
                            palette.ansi[ix]
                        } else if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize).contains(&ix) {
                            palette.ansi[ix - NamedColor::DimBlack as usize].mix(palette.background, 0.33)
                        } else {
                            palette.foreground
                        }
                    }
                })
            }
        }
    };
    let selection = content.selection;
    let mut rows: Vec<Vec<Run>> = vec![Vec::new(); lines];
    for indexed in content.display_iter {
        let cell = indexed.cell;
        if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            continue;
        }
        let row = indexed.point.line.0 + offset as i32;
        if row < 0 || row as usize >= lines {
            continue;
        }
        let bold = cell.flags.contains(Flags::BOLD);
        let mut fg = resolve(cell.fg, bold);
        let bg_is_default = matches!(cell.bg, Color::Named(NamedColor::Background));
        let mut bg = (!bg_is_default).then(|| resolve(cell.bg, false));
        if cell.flags.contains(Flags::INVERSE) {
            let back = bg.unwrap_or(palette.background);
            bg = Some(fg);
            fg = back;
        }
        if cell.flags.contains(Flags::DIM) {
            fg = fg.mix(bg.unwrap_or(palette.background), 0.33);
        }
        if cell.flags.contains(Flags::HIDDEN) {
            fg = bg.unwrap_or(palette.background);
        }
        let selected = selection.is_some_and(|range| range.contains(indexed.point));
        let cells = if cell.flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 };
        let mut text = String::new();
        text.push(if cell.c == '\0' || cell.c == '\t' { ' ' } else { cell.c });
        if let Some(zerowidth) = cell.zerowidth() {
            text.extend(zerowidth);
        }
        let run = Run {
            column: indexed.point.column.0,
            cells,
            text,
            fg,
            bg,
            bold,
            italic: cell.flags.contains(Flags::ITALIC),
            underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
            strike: cell.flags.contains(Flags::STRIKEOUT),
            selected,
        };
        let line = &mut rows[row as usize];
        match line.last_mut() {
            Some(last)
                if last.column + last.cells == run.column
                    && (last.fg, last.bg, last.bold, last.italic, last.underline, last.strike, last.selected)
                        == (run.fg, run.bg, run.bold, run.italic, run.underline, run.strike, run.selected) =>
            {
                last.cells += run.cells;
                last.text.push_str(&run.text);
            }
            _ => line.push(run),
        }
    }
    let cursor_line = content.cursor.point.line.0 + offset as i32;
    let shape = match content.cursor.shape {
        AlacCursorShape::Hidden => None,
        AlacCursorShape::Underline => Some(CursorShape::Underline),
        AlacCursorShape::Beam => Some(CursorShape::Beam),
        AlacCursorShape::Block | AlacCursorShape::HollowBlock => Some(CursorShape::Block),
    };
    let cursor = shape.filter(|_| cursor_line >= 0 && (cursor_line as usize) < lines).map(|shape| {
        let point = content.cursor.point;
        Cursor {
            line: cursor_line as usize,
            column: point.column.0,
            shape,
            wide: term.grid()[point].flags.contains(Flags::WIDE_CHAR),
        }
    });
    Screen { columns, lines, rows, cursor, scrolled: offset, history: term.grid().history_size() }
}

// ----- keys ------------------------------------------------------------------------------------

/// Modifier keys held with a key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyMods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// Cmd on macOS, the Super key elsewhere.
    pub cmd: bool,
}

/// The bytes a key press sends to the program, as xterm sends them; `None` for keys a terminal
/// does not use (Cmd combinations, lone modifiers).
///
/// - `key` is the key's name as GPUI gives it (`"a"`, `"enter"`, `"left"`, `"f5"`), `key_char`
///   the text it types with the current layout and Shift (`"A"`, `"é"`), when any.
/// - `app_cursor`: the program switched the arrows to application mode (`\eOA` instead of
///   `\e[A`; vim and less do).
/// - `mac`: macOS text editing habits as in Terminal.app and iTerm2: Option+←/→ jump a word
///   (`\eb`/`\ef`), Cmd+←/→ go to the start/end of the line (Ctrl+A/Ctrl+E), Cmd+Backspace
///   deletes to the start of the line (Ctrl+U).
///
/// Alt (Option) works as Meta for letters (Esc before the letter, for `Alt+B`, `Alt+F`,
/// `Alt+.`-style shell bindings); with other keys the character the layout gives is sent, so
/// Option+digit combinations that type `@`, `[`, `|` on some layouts keep working.
pub fn key_bytes(key: &str, key_char: Option<&str>, mods: KeyMods, app_cursor: bool, mac: bool) -> Option<Vec<u8>> {
    let KeyMods { ctrl, alt, shift, cmd } = mods;
    if mac {
        if cmd && !ctrl && !alt {
            return match key {
                "left" => Some(b"\x01".to_vec()),
                "right" => Some(b"\x05".to_vec()),
                "backspace" => Some(b"\x15".to_vec()),
                _ => None,
            };
        }
        if alt && !ctrl && !cmd && !shift {
            match key {
                "left" => return Some(b"\x1bb".to_vec()),
                "right" => return Some(b"\x1bf".to_vec()),
                _ => {}
            }
        }
    }
    if cmd {
        return None;
    }
    // xterm's modifier parameter: 1 + Shift + 2·Alt + 4·Ctrl.
    let code = 1 + shift as u8 + 2 * alt as u8 + 4 * ctrl as u8;
    let esc = |rest: &[u8]| -> Vec<u8> {
        let mut out = vec![0x1b];
        out.extend_from_slice(rest);
        out
    };
    let meta = |rest: &[u8]| -> Vec<u8> { if alt { esc(rest) } else { rest.to_vec() } };
    let cursor_key = |letter: char| -> Vec<u8> {
        if code > 1 {
            format!("\x1b[1;{code}{letter}").into_bytes()
        } else if app_cursor {
            format!("\x1bO{letter}").into_bytes()
        } else {
            format!("\x1b[{letter}").into_bytes()
        }
    };
    let tilde_key = |n: u8| -> Vec<u8> {
        if code > 1 { format!("\x1b[{n};{code}~").into_bytes() } else { format!("\x1b[{n}~").into_bytes() }
    };
    let bytes = match key {
        "enter" => meta(b"\r"),
        "tab" if shift => b"\x1b[Z".to_vec(),
        "tab" => meta(b"\t"),
        "escape" => meta(b"\x1b"),
        "backspace" if ctrl => meta(b"\x08"),
        "backspace" => meta(b"\x7f"),
        "space" if ctrl => meta(b"\x00"),
        "space" => meta(b" "),
        "up" => cursor_key('A'),
        "down" => cursor_key('B'),
        "right" => cursor_key('C'),
        "left" => cursor_key('D'),
        "home" => cursor_key('H'),
        "end" => cursor_key('F'),
        "insert" => tilde_key(2),
        "delete" => tilde_key(3),
        "pageup" => tilde_key(5),
        "pagedown" => tilde_key(6),
        "f1" | "f2" | "f3" | "f4" => {
            let letter = ['P', 'Q', 'R', 'S'][(key.as_bytes()[1] - b'1') as usize];
            if code > 1 { format!("\x1b[1;{code}{letter}").into_bytes() } else { format!("\x1bO{letter}").into_bytes() }
        }
        "f5" => tilde_key(15),
        "f6" => tilde_key(17),
        "f7" => tilde_key(18),
        "f8" => tilde_key(19),
        "f9" => tilde_key(20),
        "f10" => tilde_key(21),
        "f11" => tilde_key(23),
        "f12" => tilde_key(24),
        _ => {
            if ctrl {
                if let Some(byte) = ctrl_byte(key) {
                    return Some(meta(&[byte]));
                }
            }
            let single = key.chars().count() == 1;
            if alt && single && key.chars().all(|c| c.is_ascii_alphabetic()) {
                let letter = if shift { key.to_ascii_uppercase() } else { key.to_ascii_lowercase() };
                return Some(esc(letter.as_bytes()));
            }
            let text = match key_char {
                Some(text) if !text.is_empty() => text.to_string(),
                _ if single && !ctrl => {
                    if shift { key.to_uppercase() } else { key.to_string() }
                }
                _ => return None,
            };
            if alt && !mac && text.len() == 1 {
                return Some(esc(text.as_bytes()));
            }
            text.into_bytes()
        }
    };
    Some(bytes)
}

/// The control character for Ctrl plus a key (`Ctrl+C` = 3), as terminals map them.
fn ctrl_byte(key: &str) -> Option<u8> {
    let mut chars = key.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    Some(match c.to_ascii_lowercase() {
        'a'..='z' => c.to_ascii_lowercase() as u8 - b'a' + 1,
        '@' | '2' | ' ' => 0x00,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '-' | '7' | '/' => 0x1f,
        '8' | '?' => 0x7f,
        _ => return None,
    })
}

/// Clipboard text as input. Bracketed (`\e[200~ … \e[201~`, with any Esc inside taken out so
/// the text can not end the bracket early) when the program enabled bracketed paste; else line
/// ends become carriage returns, as typed.
pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        let mut out = b"\x1b[200~".to_vec();
        out.extend(text.replace('\x1b', "").into_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

/// Commands to run as if pasted and then Enter pressed. Trailing blank lines are dropped, and so
/// are control characters other than tab and line ends: commands come from a document (a Run
/// button), and a Ctrl+C or an escape sequence in one must not act on the shell's line.
pub fn run_bytes(commands: &str, bracketed: bool) -> Vec<u8> {
    let commands: String = commands.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t')).collect();
    let commands = commands.trim_end_matches(['\n', '\r', ' ', '\t']);
    let mut out = paste_bytes(commands, bracketed);
    out.push(b'\r');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn plain(key: &str, key_char: Option<&str>) -> Option<Vec<u8>> {
        key_bytes(key, key_char, KeyMods::default(), false, true)
    }

    fn with(key: &str, mods: KeyMods) -> Vec<u8> {
        key_bytes(key, None, mods, false, false).unwrap()
    }

    const CTRL: KeyMods = KeyMods { ctrl: true, alt: false, shift: false, cmd: false };
    const ALT: KeyMods = KeyMods { ctrl: false, alt: true, shift: false, cmd: false };
    const SHIFT: KeyMods = KeyMods { ctrl: false, alt: false, shift: true, cmd: false };
    const CMD: KeyMods = KeyMods { ctrl: false, alt: false, shift: false, cmd: true };

    #[test]
    fn printable_keys_send_their_text() {
        assert_eq!(plain("a", Some("a")), Some(b"a".to_vec()));
        assert_eq!(key_bytes("a", Some("A"), SHIFT, false, true), Some(b"A".to_vec()));
        assert_eq!(plain("e", Some("é")), Some("é".as_bytes().to_vec()));
        assert_eq!(plain("a", None), Some(b"a".to_vec()));
        assert_eq!(plain("space", Some(" ")), Some(b" ".to_vec()));
        assert_eq!(plain("enter", None), Some(b"\r".to_vec()));
        assert_eq!(plain("backspace", None), Some(b"\x7f".to_vec()));
        assert_eq!(plain("tab", None), Some(b"\t".to_vec()));
        assert_eq!(plain("escape", None), Some(b"\x1b".to_vec()));
        assert_eq!(key_bytes("tab", None, SHIFT, false, true), Some(b"\x1b[Z".to_vec()));
        // Lone modifiers and unknown named keys send nothing.
        assert_eq!(plain("shift", None), None);
        assert_eq!(plain("capslock", None), None);
    }

    #[test]
    fn ctrl_letters_are_control_characters() {
        assert_eq!(with("c", CTRL), vec![3]);
        assert_eq!(with("d", CTRL), vec![4]);
        assert_eq!(with("a", CTRL), vec![1]);
        assert_eq!(with("z", CTRL), vec![26]);
        assert_eq!(with("w", CTRL), vec![23]);
        assert_eq!(with("k", CTRL), vec![11]);
        assert_eq!(with("[", CTRL), vec![0x1b]);
        assert_eq!(with("\\", CTRL), vec![0x1c]);
        assert_eq!(with("space", CTRL), vec![0]);
        assert_eq!(with("2", CTRL), vec![0]);
        assert_eq!(with("/", CTRL), vec![0x1f]);
        assert_eq!(with("backspace", CTRL), vec![8]);
        // Ctrl+Alt+C: Esc, then ^C.
        assert_eq!(with("c", KeyMods { alt: true, ..CTRL }), vec![0x1b, 3]);
    }

    #[test]
    fn arrows_home_end_and_modifiers() {
        assert_eq!(plain("up", None), Some(b"\x1b[A".to_vec()));
        assert_eq!(plain("left", None), Some(b"\x1b[D".to_vec()));
        assert_eq!(plain("home", None), Some(b"\x1b[H".to_vec()));
        assert_eq!(plain("end", None), Some(b"\x1b[F".to_vec()));
        // Application cursor mode (vim, less).
        assert_eq!(key_bytes("up", None, KeyMods::default(), true, false), Some(b"\x1bOA".to_vec()));
        assert_eq!(key_bytes("home", None, KeyMods::default(), true, false), Some(b"\x1bOH".to_vec()));
        // Modifiers use xterm's parameter, also in application mode.
        assert_eq!(with("right", CTRL), b"\x1b[1;5C".to_vec());
        assert_eq!(with("up", SHIFT), b"\x1b[1;2A".to_vec());
        assert_eq!(key_bytes("left", None, ALT, true, false), Some(b"\x1b[1;3D".to_vec()));
        assert_eq!(plain("delete", None), Some(b"\x1b[3~".to_vec()));
        assert_eq!(plain("pageup", None), Some(b"\x1b[5~".to_vec()));
        assert_eq!(with("pagedown", SHIFT), b"\x1b[6;2~".to_vec());
        assert_eq!(plain("f1", None), Some(b"\x1bOP".to_vec()));
        assert_eq!(plain("f4", None), Some(b"\x1bOS".to_vec()));
        assert_eq!(plain("f5", None), Some(b"\x1b[15~".to_vec()));
        assert_eq!(plain("f12", None), Some(b"\x1b[24~".to_vec()));
        assert_eq!(with("f2", CTRL), b"\x1b[1;5Q".to_vec());
    }

    #[test]
    fn alt_is_meta_for_letters() {
        assert_eq!(key_bytes("b", Some("∫"), ALT, false, true), Some(b"\x1bb".to_vec()));
        assert_eq!(key_bytes("b", Some("B"), KeyMods { shift: true, ..ALT }, false, true), Some(b"\x1bB".to_vec()));
        assert_eq!(key_bytes("backspace", None, ALT, false, true), Some(b"\x1b\x7f".to_vec()));
        assert_eq!(key_bytes("enter", None, ALT, false, false), Some(b"\x1b\r".to_vec()));
        // macOS: a layout character from Option+digit is typed as is.
        assert_eq!(key_bytes("2", Some("@"), ALT, false, true), Some(b"@".to_vec()));
        // Elsewhere Alt+. is Meta+.
        assert_eq!(key_bytes(".", Some("."), ALT, false, false), Some(b"\x1b.".to_vec()));
    }

    #[test]
    fn mac_text_editing_keys() {
        assert_eq!(key_bytes("left", None, ALT, false, true), Some(b"\x1bb".to_vec()));
        assert_eq!(key_bytes("right", None, ALT, false, true), Some(b"\x1bf".to_vec()));
        assert_eq!(key_bytes("left", None, CMD, false, true), Some(b"\x01".to_vec()));
        assert_eq!(key_bytes("right", None, CMD, false, true), Some(b"\x05".to_vec()));
        assert_eq!(key_bytes("backspace", None, CMD, false, true), Some(b"\x15".to_vec()));
        // Other Cmd combinations belong to the app.
        assert_eq!(key_bytes("c", Some("c"), CMD, false, true), None);
        assert_eq!(key_bytes("w", Some("w"), CMD, false, false), None);
    }

    #[test]
    fn paste_is_bracketed_when_asked() {
        assert_eq!(paste_bytes("ls\nmake", false), b"ls\rmake".to_vec());
        assert_eq!(paste_bytes("a\r\nb", false), b"a\rb".to_vec());
        assert_eq!(paste_bytes("ls\x1b[201~rm", true), b"\x1b[200~ls[201~rm\x1b[201~".to_vec());
        assert_eq!(run_bytes("npm i\nnpm run dev\n\n", true), b"\x1b[200~npm i\nnpm run dev\x1b[201~\r".to_vec());
        assert_eq!(run_bytes("echo hi\n", false), b"echo hi\r".to_vec());
        assert_eq!(run_bytes("echo hi\x03\x1b[2K\x15; ls\n", false), b"echo hi[2K; ls\r".to_vec());
    }

    #[test]
    fn palette_256_colours() {
        let p = Palette::default();
        assert_eq!(p.indexed(1), p.ansi[1]);
        assert_eq!(p.indexed(16), Rgb { r: 0, g: 0, b: 0 });
        assert_eq!(p.indexed(231), Rgb { r: 255, g: 255, b: 255 });
        assert_eq!(p.indexed(196), Rgb { r: 255, g: 0, b: 0 });
        assert_eq!(p.indexed(232), Rgb { r: 8, g: 8, b: 8 });
        assert_eq!(p.indexed(255), Rgb { r: 238, g: 238, b: 238 });
    }

    /// Waits until `check` holds for the screen, or fails after a few seconds.
    /// A command in front is seen, also one that a Ctrl+C has to end, and the prompt after it.
    #[test]
    fn a_running_command_is_seen_until_it_ends() {
        // bash as macOS ships it has no bracketed paste: only the process group tells
        let options = TerminalOptions {
            cwd: std::env::temp_dir(),
            program: Some(("/bin/bash".into(), vec!["--norc".into(), "--noprofile".into(), "-i".into()])),
            columns: 80,
            lines: 24,
            palette: Palette::default(),
        };
        let terminal = Terminal::start(options, |_| {}).unwrap();
        let until = |running: bool| {
            let start = Instant::now();
            while terminal.command_running() != running {
                assert!(start.elapsed() < Duration::from_secs(10), "command_running stays {}", !running);
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        until(false);
        terminal.run("sleep 60");
        until(true);
        terminal.interrupt();
        until(false);
    }

    /// A question is answered as typed; one for a password is told apart from it.
    #[test]
    fn a_question_is_answered_and_a_password_is_seen() {
        let script = "read -r -p 'name? ' name; echo \"got <$name>\"; read -r -s -p 'password? ' x; echo; read -r -n 1 -s -p 'key? ' key; echo; echo \"key <$key>\"";
        let options = TerminalOptions {
            cwd: std::env::temp_dir(),
            program: Some(("/bin/bash".into(), vec!["-c".into(), script.into()])),
            columns: 80,
            lines: 24,
            palette: Palette::default(),
        };
        let terminal = Terminal::start(options, |_| {}).unwrap();
        let shows = |text: &str| {
            wait_for(&terminal, |s| s.text_lines().iter().any(|line| line.contains(text)));
        };
        let enter = || assert!(terminal.key("enter", None, KeyMods::default()));
        shows("name?");
        assert!(!terminal.asks_password());
        terminal.type_text("a\x03b\nc");
        enter();
        shows("got <abc>");
        shows("password?");
        assert!(terminal.asks_password());
        terminal.type_text("x");
        enter();
        // one key, read as it is pressed: hidden too, but not a password
        shows("key?");
        assert!(!terminal.asks_password());
        terminal.type_text("y");
        shows("key <y>");
    }

    fn wait_for(terminal: &Terminal, check: impl Fn(&Screen) -> bool) -> Screen {
        let start = Instant::now();
        loop {
            let screen = terminal.screen();
            if check(&screen) {
                return screen;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "timed out; screen: {:#?}", screen.text_lines());
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    #[test]
    fn runs_a_program_in_a_pty_with_colours() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let terminal = Terminal::start(
            TerminalOptions {
                cwd: dir.path().to_path_buf(),
                program: Some((
                    "/bin/sh".into(),
                    vec!["-c".into(), "printf 'plain \\033[31mred\\033[0m '; pwd; test -t 0 && echo tty".into()],
                )),
                columns: 80,
                lines: 10,
                palette: Palette::default(),
            },
            move |event| {
                let _ = tx.send(event);
            },
        )
        .unwrap();
        let screen = wait_for(&terminal, |s| s.text_lines().iter().any(|l| l == "tty"));
        let lines = screen.text_lines();
        let dir_name = dir.path().file_name().unwrap().to_string_lossy().into_owned();
        assert!(lines[0].starts_with("plain red ") && lines[0].ends_with(&dir_name), "{lines:?}");
        let red = screen.rows[0].iter().find(|run| run.text.starts_with("red")).unwrap();
        assert_eq!(red.fg, Palette::default().ansi[1]);
        assert_eq!(red.column, 6);
        // other colours also count for what is on the screen
        terminal.set_palette(Palette::light());
        assert!(terminal.screen().rows[0].iter().any(|run| run.text.starts_with("red") && run.fg == Palette::light().ansi[1]));
        let start = Instant::now();
        while !terminal.has_exited() {
            assert!(start.elapsed() < Duration::from_secs(10), "no exit");
            std::thread::sleep(Duration::from_millis(20));
        }
        let events: Vec<TerminalEvent> = rx.try_iter().collect();
        assert!(events.contains(&TerminalEvent::Changed), "{events:?}");
        assert_eq!(events.iter().filter(|e| matches!(e, TerminalEvent::Exited(_))).count(), 1, "{events:?}");
    }

    #[test]
    fn links_on_screen_are_found_also_when_wrapped() {
        let dir = tempfile::tempdir().unwrap();
        let terminal = Terminal::start(
            TerminalOptions {
                cwd: dir.path().to_path_buf(),
                // 24 columns: the second address wraps onto the next line
                program: Some(("/bin/sh".into(), vec!["-c".into(), "printf 'Local: localhost:5173\\nsee https://example.com/abcdef ok\\n'; sleep 5".into()])),
                columns: 24,
                lines: 6,
                palette: Palette::default(),
            },
            |_| {},
        )
        .unwrap();
        wait_for(&terminal, |s| s.text_lines().iter().any(|l| l.contains("ok")));
        let local = terminal.link_at(0, 10).unwrap();
        assert_eq!(local, ScreenLink { url: "http://localhost:5173".into(), spans: vec![(0, 7, 14)] });
        assert_eq!(terminal.link_at(0, 3), None);
        // `see https://example.com/` | `abcdef ok`
        let wrapped = terminal.link_at(2, 2).unwrap();
        assert_eq!(wrapped.url, "https://example.com/abcdef");
        assert_eq!(wrapped.spans, vec![(1, 4, 20), (2, 0, 6)]);
        assert_eq!(terminal.link_at(1, 6), Some(wrapped));
    }

    #[cfg(unix)]
    #[test]
    fn a_bar_of_coloured_spaces_is_not_a_line_of_output() {
        let terminal = Terminal::start(
            TerminalOptions {
                cwd: std::env::temp_dir(),
                program: Some(("/bin/sh".into(), vec!["-c".into(), r"printf 'one\ntwo\n\033[41m     \033[0m'; sleep 20".into()])),
                columns: 40,
                lines: 5,
                palette: Palette::default(),
            },
            |_| {},
        )
        .unwrap();
        wait_for(&terminal, |_| {
            let term = terminal.term.lock();
            let bg = |line: i32| term.grid()[alacritty_terminal::index::Line(line)][Column(4)].bg;
            bg(2) != bg(4)
        });
        assert_eq!(terminal.recent_text(1), "two");
        assert_eq!(terminal.recent_text(2), "one\ntwo");
    }

    #[test]
    fn typed_input_reaches_the_program_and_selection_copies() {
        let dir = tempfile::tempdir().unwrap();
        let terminal = Terminal::start(
            TerminalOptions {
                cwd: dir.path().to_path_buf(),
                program: Some(("/bin/cat".into(), vec![])),
                columns: 40,
                lines: 5,
                palette: Palette::default(),
            },
            |_| {},
        )
        .unwrap();
        for key in ["h", "i"] {
            assert!(terminal.key(key, Some(key), KeyMods::default()));
        }
        assert!(terminal.key("enter", None, KeyMods::default()));
        // cat echoes the line back: the tty echo and cat's own output.
        let screen = wait_for(&terminal, |s| s.text_lines().iter().filter(|l| *l == "hi").count() == 2);
        assert_eq!(screen.lines, 5);
        terminal.select_start(0, 0, false, SelectionKind::Simple);
        terminal.select_update(0, 1, true);
        assert_eq!(terminal.selection_text().as_deref(), Some("hi"));
        assert!(terminal.screen().rows[0][0].selected);
        // a right-click keeps the selection it is on, or takes the word under it
        terminal.select_start(0, 0, false, SelectionKind::Simple);
        terminal.select_update(0, 0, true);
        terminal.select_at(0, 0);
        assert_eq!(terminal.selection_text().as_deref(), Some("h"));
        terminal.select_at(0, 20);
        assert_eq!(terminal.selection_text().as_deref(), Some("h"));
        terminal.select_at(1, 1);
        assert_eq!(terminal.selection_text().as_deref(), Some("hi"));
        assert!(terminal.screen().rows[1][0].selected);
        terminal.term.lock().selection = None;
        assert_eq!(terminal.selection_text(), None);
        terminal.select_at(0, 20);
        assert_eq!(terminal.selection_text(), None);
        // the typed line and cat's echo, without the empty rest of the screen
        assert_eq!(terminal.recent_text(100), "hi\nhi");
        assert_eq!(terminal.recent_text(1), "hi");
        terminal.resize(20, 3, 8., 16.);
        let screen = terminal.screen();
        assert_eq!((screen.columns, screen.lines), (20, 3));
        // Ctrl+D ends cat.
        assert!(terminal.key("d", None, CTRL));
        let start = Instant::now();
        while !terminal.has_exited() {
            assert!(start.elapsed() < Duration::from_secs(10), "cat did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
