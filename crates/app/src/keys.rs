//! The app's keyboard shortcuts: one table of commands with their default keys ([`COMMANDS`]), from
//! which the key bindings, the menu bar, the hints in menus and Settings → Keyboard shortcuts
//! (`keys_page.rs`) are made. The user's own keys ([`Overrides`]) are laid over it by [`effective`].
//!
//! A key belongs to a [`Scope`]. Two commands of one scope can not share a key. A command of a
//! narrower scope (the browser) may use a key of an app-wide one: it goes first while its part of
//! the window has focus, as Cmd+= zooms the page there and the interface everywhere else.
//!
//! Keys the shell needs in a terminal (Tab, Escape, Ctrl+letter) are taken from the app there with
//! `NoAction`, whatever the user picks, except from the command that leaves the terminal.

use std::collections::BTreeMap;

use gpui_kit::*;

/// The user's keys by command id ([`tandom_core::api::UiSettings::keys`]); empty list: none.
pub type Overrides = BTreeMap<String, Vec<String>>;

/// Where a command's keys work.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    /// Everywhere.
    App,
    Browser,
    Terminal,
    Picture,
}

impl Scope {
    /// The key contexts its keys are bound in.
    fn contexts(self) -> &'static [Option<&'static str>] {
        match self {
            Scope::App => &[None],
            // The text inputs' own keys (Cmd+[ indents) would win in the address bar.
            Scope::Browser => &[Some("Browser"), Some("Browser > Input")],
            Scope::Terminal => &[Some("Terminal")],
            Scope::Picture => &[Some(crate::image_view::KEY_CONTEXT)],
        }
    }

    /// "While you are in …".
    pub fn place(self) -> &'static str {
        match self {
            Scope::App => "the app",
            Scope::Browser => "the browser",
            Scope::Terminal => "a terminal",
            Scope::Picture => "a picture",
        }
    }

    /// Whether text is typed there: the keys of text fields are then not free.
    fn has_text(self) -> bool {
        matches!(self, Scope::App | Scope::Browser)
    }
}

/// Something with a shortcut.
pub struct Command {
    /// What the settings file knows it by: never change one.
    pub id: &'static str,
    pub name: &'static str,
    /// The card it is in on the settings page.
    pub group: &'static str,
    pub scope: Scope,
    /// The first one is shown in hints.
    pub defaults: &'static [&'static str],
    action: fn() -> Box<dyn Action>,
}

#[cfg(target_os = "macos")]
macro_rules! main_mod {
    ($key:literal) => {
        concat!("cmd-", $key)
    };
}
#[cfg(not(target_os = "macos"))]
macro_rules! main_mod {
    ($key:literal) => {
        concat!("ctrl-", $key)
    };
}

/// Cmd on macOS; Ctrl+Shift elsewhere, where a terminal needs Ctrl for the shell.
#[cfg(target_os = "macos")]
macro_rules! terminal_mod {
    ($key:literal) => {
        concat!("cmd-", $key)
    };
}
#[cfg(not(target_os = "macos"))]
macro_rules! terminal_mod {
    ($key:literal) => {
        concat!("ctrl-shift-", $key)
    };
}

macro_rules! command {
    ($group:literal, $scope:ident, $id:literal, $name:literal, [$($key:expr),*], $action:expr) => {
        Command { id: $id, name: $name, group: $group, scope: Scope::$scope, defaults: &[$($key),*], action: || Box::new($action) }
    };
}

/// Every command, in the order of the settings page.
pub static COMMANDS: &[Command] = &[
    command!("General", App, "save", "Save", [main_mod!("s")], crate::Save),
    command!("General", App, "new-chat", "New chat", [main_mod!("shift-n")], crate::NewChat),
    #[cfg(target_os = "macos")]
    command!("General", App, "dictate", "Dictate a prompt, or stop", ["cmd-shift-d"], crate::Dictate),
    command!("General", App, "new-file", "New file", [main_mod!("n")], crate::NewFile),
    #[cfg(target_os = "macos")]
    command!("General", App, "new-browser-tab", "New browser tab", ["cmd-shift-b"], crate::NewBrowserTab),
    command!("General", App, "close-tab", "Close tab", [main_mod!("w")], crate::CloseTab),
    command!("General", App, "reopen-tab", "Reopen closed tab", [main_mod!("shift-t")], crate::ReopenClosedTab),
    command!("General", App, "next-tab", "Next tab", ["ctrl-tab"], crate::NextTab),
    command!("General", App, "next-area", "Next part of the window", ["f6"], crate::NextArea),
    command!("General", App, "previous-area", "Previous part of the window", ["shift-f6"], crate::PreviousArea),
    command!("General", App, "toggle-terminal", "Show or hide the terminal", ["alt-f12", "ctrl-`"], crate::ToggleTerminal),
    command!("General", App, "open-folder", "Open folder", [], crate::OpenFolder),
    command!("General", App, "clone-repository", "Clone repository", [], crate::CloneRepository),
    command!("General", App, "settings", "Settings", [main_mod!(",")], crate::OpenSettings),
    command!("General", App, "quit", "Quit Tandom", [main_mod!("q")], crate::Quit),
    // Double Shift is PhpStorm's "Search Everywhere", with its "Go to file" next to it. Cmd+P is
    // left free and Cmd+Shift+F is the editor's Replace.
    command!("Search and code", App, "search", "Search files and text", ["shift shift", main_mod!("shift-o")], crate::FocusSearch),
    command!("Search and code", App, "recent-files", "Recent files", [main_mod!("e")], crate::RecentFiles),
    command!("Search and code", App, "go-to-definition", "Go to definition", [main_mod!("b")], crate::GoToSymbol),
    command!("Search and code", App, "find-usages", "Find usages", ["alt-f7"], crate::FindUsages),
    command!("Git", App, "git-commit", "Commit", [main_mod!("k")], crate::GitCommit),
    command!("Git", App, "git-push", "Push", [main_mod!("shift-k")], crate::GitPush),
    command!("Git", App, "git-update", "Update project", [main_mod!("t")], crate::GitPull),
    command!("Git", App, "git-blame", "Show or hide who changed each line", [], crate::ToggleBlame),
    command!("Zoom", App, "zoom-in", "Zoom in", [main_mod!("="), main_mod!("shift-=")], crate::ZoomInterfaceIn),
    command!("Zoom", App, "zoom-out", "Zoom out", [main_mod!("-")], crate::ZoomInterfaceOut),
    command!("Zoom", App, "zoom-reset", "Actual size", [main_mod!("0")], crate::ZoomInterfaceReset),
    #[cfg(target_os = "macos")]
    command!("Browser", Browser, "browser-reload", "Reload", ["cmd-r"], crate::browser_panel::Reload),
    #[cfg(target_os = "macos")]
    command!("Browser", Browser, "browser-hard-reload", "Reload without the cache", ["cmd-shift-r"], crate::browser_panel::HardReload),
    #[cfg(target_os = "macos")]
    command!("Browser", Browser, "browser-back", "Back", ["cmd-["], crate::browser_panel::GoBack),
    #[cfg(target_os = "macos")]
    command!("Browser", Browser, "browser-forward", "Forward", ["cmd-]"], crate::browser_panel::GoForward),
    #[cfg(target_os = "macos")]
    command!("Browser", Browser, "browser-address", "Go to the address bar", ["cmd-l"], crate::browser_panel::FocusAddress),
    #[cfg(target_os = "macos")]
    command!("Browser", Browser, "browser-find", "Find on page", ["cmd-f"], crate::browser_panel::FindOnPage),
    #[cfg(target_os = "macos")]
    command!("Browser", Browser, "browser-find-next", "Next match", ["cmd-g"], crate::browser_panel::FindNext),
    #[cfg(target_os = "macos")]
    command!("Browser", Browser, "browser-find-previous", "Previous match", ["cmd-shift-g"], crate::browser_panel::FindPrevious),
    #[cfg(target_os = "macos")]
    command!("Browser", Browser, "browser-zoom-in", "Zoom in on the page", ["cmd-=", "cmd-shift-="], crate::browser_panel::ZoomIn),
    #[cfg(target_os = "macos")]
    command!("Browser", Browser, "browser-zoom-out", "Zoom out of the page", ["cmd--"], crate::browser_panel::ZoomOut),
    #[cfg(target_os = "macos")]
    command!("Browser", Browser, "browser-zoom-reset", "Page at actual size", ["cmd-0"], crate::browser_panel::ZoomReset),
    #[cfg(target_os = "macos")]
    command!("Browser", Browser, "browser-developer-tools", "Developer tools", ["cmd-alt-i"], crate::browser_panel::ShowDevTools),
    #[cfg(target_os = "macos")]
    command!("Browser", Browser, "browser-fill-form", "Fill in the form with test data", ["cmd-shift-l"], crate::browser_panel::FillForm),
    // Works everywhere, so also from the Claude input. The key browsers inspect an element with.
    #[cfg(target_os = "macos")]
    command!("Browser", App, "point-at-element", "Point at an element for Claude", ["cmd-shift-c"], crate::PointAtElement),
    command!("Terminal", Terminal, "terminal-copy", "Copy", [terminal_mod!("c")], crate::terminal_view::Copy),
    command!("Terminal", Terminal, "terminal-paste", "Paste", [terminal_mod!("v")], crate::terminal_view::Paste),
    command!("Terminal", Terminal, "terminal-select-all", "Select all", [terminal_mod!("a")], crate::terminal_view::SelectAll),
    command!("Terminal", Terminal, "terminal-new-tab", "New terminal tab", [terminal_mod!("t")], crate::terminal_view::NewTerminalTab),
    command!("Terminal", Terminal, "terminal-close-tab", "Close terminal tab", [terminal_mod!("w")], crate::terminal_view::CloseTerminalTab),
    command!("Pictures", Picture, "picture-zoom-in", "Zoom in on the picture", [main_mod!("="), main_mod!("shift-=")], crate::image_view::ZoomIn),
    command!("Pictures", Picture, "picture-zoom-out", "Zoom out of the picture", [main_mod!("-")], crate::image_view::ZoomOut),
    command!("Pictures", Picture, "picture-zoom-fit", "Fit the picture", [main_mod!("0")], crate::image_view::ZoomToFit),
];

/// Keys that are not bindings but handled by the views themselves, so they can not be changed. A
/// command that gets one of them goes first.
pub const FIXED: &[(&str, &str)] = &[
    ("f7", "Next change in a diff"),
    ("shift-f7", "Previous change in a diff"),
    ("shift-f10", "Open the right-click menu"),
];

/// The keys of text fields nobody can do without.
const TEXT: [&str; 6] = [main_mod!("c"), main_mod!("x"), main_mod!("v"), main_mod!("a"), main_mod!("z"), main_mod!("shift-z")];

/// The command that has to work in a terminal whatever its keys: it is the way out of it.
const LEAVES_TERMINAL: &str = "toggle-terminal";

/// Keys the shell needs, besides Ctrl with a letter ([`shell_needs`]).
const SHELL: &[&str] = &["tab", "shift-tab", "escape", "ctrl-tab", "f6", "shift-f6"];

// ----- keys ------------------------------------------------------------------------------------------

const OS: OperatingSystem = if cfg!(target_os = "macos") { OperatingSystem::Mac } else { OperatingSystem::Linux };

fn parse(keys: &str) -> Option<Vec<Keystroke>> {
    let strokes: Vec<Keystroke> = keys.split_whitespace().map(|key| Keystroke::parse_with_os(key, OS)).collect::<Result<_, _>>().ok()?;
    (!strokes.is_empty()).then_some(strokes)
}

/// How a pressed key is written in the table and the settings file.
pub fn written(stroke: &Keystroke) -> String {
    let m = &stroke.modifiers;
    let mut text = String::new();
    for (on, name) in [(m.function, "fn-"), (m.control, "ctrl-"), (m.alt, "alt-"), (m.shift, "shift-"), (m.platform, "cmd-")] {
        if on {
            text.push_str(name);
        }
    }
    text + &stroke.key
}

/// One way of writing for keys that are the same press: "shift-cmd-k" and "cmd-shift-k", and
/// "cmd-+", which is what macOS reports for "cmd-shift-=".
fn canonical(keys: &str) -> Option<String> {
    let strokes = parse(keys)?.into_iter().map(|mut stroke| {
        if stroke.key == "+" {
            stroke.key = "=".into();
            stroke.modifiers.shift = true;
        }
        written(&stroke)
    });
    Some(strokes.collect::<Vec<_>>().join(" "))
}

pub fn same(a: &str, b: &str) -> bool {
    a == b || matches!((canonical(a), canonical(b)), (Some(a), Some(b)) if a == b)
}

fn is_function_key(key: &str) -> bool {
    key.strip_prefix('f').is_some_and(|n| n.parse::<u8>().is_ok_and(|n| (1..=35).contains(&n)))
}

/// Why `keys` can not be the keys of a command in `scope`, whatever else uses them.
pub fn check(scope: Scope, keys: &str) -> Result<(), &'static str> {
    const UNKNOWN: &str = "This key can not be used.";
    let strokes = parse(keys).ok_or(UNKNOWN)?;
    let [stroke] = strokes.as_slice() else {
        // twice the same modifier, as double Shift
        let twice = strokes.len() == 2 && strokes.iter().all(|stroke| matches!(stroke.key.as_str(), "shift" | "control") && !stroke.modifiers.modified());
        return if twice && strokes[0].key == strokes[1].key { Ok(()) } else { Err("Only one key press, or Shift or Control twice.") };
    };
    if stroke.key.is_empty() || stroke.is_modifier_key() {
        return Err(UNKNOWN);
    }
    let m = &stroke.modifiers;
    if !(m.control || m.platform || is_function_key(&stroke.key)) {
        return Err(if cfg!(target_os = "macos") { "Use it with ⌘ or ⌃: without one it types text or moves the cursor." } else { "Use it with Ctrl: without it, it types text or moves the cursor." });
    }
    if scope.has_text() && TEXT.iter().any(|text| same(text, keys)) {
        return Err("Text fields need it to copy, paste, select all or undo.");
    }
    Ok(())
}

/// Whether a program in a terminal expects these keys: Ctrl with a character.
fn shell_needs(keys: &str) -> bool {
    parse(keys).is_some_and(|strokes| {
        matches!(strokes.as_slice(), [stroke] if stroke.key.chars().count() == 1 && stroke.modifiers == Modifiers::control())
    }) || SHELL.iter().any(|key| same(key, keys))
}

/// The keys as people read them: "⇧⌘K" on macOS, "Ctrl+Shift+K" elsewhere, "Double ⇧".
pub fn shown(keys: &str) -> String {
    let Some(strokes) = parse(keys) else {
        return keys.to_string();
    };
    let mac = cfg!(target_os = "macos");
    if let [first, second] = strokes.as_slice() {
        if first == second && first.is_modifier_key() {
            return format!("Double {}", match (first.key.as_str(), mac) {
                ("shift", true) => "⇧",
                ("control", true) => "⌃",
                ("shift", false) => "Shift",
                _ => "Ctrl",
            });
        }
    }
    let one = |stroke: &Keystroke| {
        let m = &stroke.modifiers;
        let names = if mac { ["fn ", "⌃", "⌥", "⇧", "⌘"] } else { ["Fn+", "Ctrl+", "Alt+", "Shift+", "Super+"] };
        let mut text: String = [m.function, m.control, m.alt, m.shift, m.platform].into_iter().zip(names).filter(|(on, _)| *on).map(|(_, name)| name).collect();
        text.push_str(&match stroke.key.as_str() {
            "up" => "↑".into(),
            "down" => "↓".into(),
            "left" => "←".into(),
            "right" => "→".into(),
            "enter" if mac => "↩".into(),
            "tab" if mac => "⇥".into(),
            "backspace" if mac => "⌫".into(),
            "delete" if mac => "⌦".into(),
            "escape" => "Esc".into(),
            "pageup" => "Page Up".into(),
            "pagedown" => "Page Down".into(),
            "-" => "−".into(),
            key => {
                let mut chars = key.chars();
                chars.next().map(|first| first.to_uppercase().chain(chars).collect::<String>()).unwrap_or_default()
            }
        });
        text
    };
    strokes.iter().map(one).collect::<Vec<_>>().join(" ")
}

// ----- the user's keys over the defaults ---------------------------------------------------------------

fn command(id: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|command| command.id == id)
}

/// The keys of every command, in the order of [`COMMANDS`]. The file may say anything (it can be
/// edited by hand, or be of another version), so: keys that can not be used are skipped, a command
/// left with only such keys has its defaults, and no key is given out twice in a scope. The user's
/// keys go before defaults, so a default that comes with an update never takes a key of theirs.
pub fn effective(overrides: &Overrides) -> Vec<Vec<String>> {
    let own: Vec<Option<Vec<String>>> = COMMANDS
        .iter()
        .map(|command| {
            let keys = overrides.get(command.id)?;
            let usable: Vec<String> = keys.iter().filter(|key| check(command.scope, key).is_ok()).cloned().collect();
            (keys.is_empty() || !usable.is_empty()).then_some(usable)
        })
        .collect();
    let mut all = vec![Vec::new(); COMMANDS.len()];
    let mut give = |ix: usize, keys: Vec<String>| {
        for key in keys {
            let taken = COMMANDS.iter().zip(&all).any(|(other, keys): (&Command, &Vec<String>)| other.scope == COMMANDS[ix].scope && keys.iter().any(|k| same(k, &key)));
            if !taken {
                all[ix].push(key);
            }
        }
    };
    for (ix, keys) in own.iter().enumerate() {
        give(ix, keys.clone().unwrap_or_default());
    }
    for (ix, _) in own.iter().enumerate().filter(|(_, keys)| keys.is_none()) {
        give(ix, COMMANDS[ix].defaults.iter().map(|key| key.to_string()).collect());
    }
    all
}

/// The other commands of the same scope that have one of `keys`: they lose it when `id` gets it.
pub fn clashes(overrides: &Overrides, id: &str, keys: &[String]) -> Vec<&'static Command> {
    let Some(scope) = command(id).map(|command| command.scope) else {
        return Vec::new();
    };
    COMMANDS
        .iter()
        .zip(effective(overrides))
        .filter(|(other, theirs)| other.id != id && other.scope == scope && theirs.iter().any(|key| keys.iter().any(|k| same(k, key))))
        .map(|(other, _)| other)
        .collect()
}

/// Gives `id` these keys (none: no shortcut) and takes them from the user's keys of the other
/// commands in its scope. A default of another command gives way by itself ([`effective`]), and is
/// back once `id` has other keys.
pub fn assign(overrides: &mut Overrides, id: &str, keys: Vec<String>) {
    take(overrides, id, &keys);
    let default = command(id).is_some_and(|command| command.defaults.iter().copied().eq(keys.iter().map(String::as_str)));
    if default {
        overrides.remove(id);
    } else {
        overrides.insert(id.to_string(), keys);
    }
}

/// The keys `id` has from us.
pub fn defaults(id: &str) -> Vec<String> {
    command(id).map(|command| command.defaults.iter().map(|key| key.to_string()).collect()).unwrap_or_default()
}

fn take(overrides: &mut Overrides, id: &str, keys: &[String]) {
    let Some(scope) = command(id).map(|command| command.scope) else { return };
    for other in COMMANDS.iter().filter(|other| other.id != id && other.scope == scope) {
        if let Some(theirs) = overrides.get_mut(other.id) {
            theirs.retain(|key| !keys.iter().any(|k| same(k, key)));
        }
    }
}

/// What to know about `keys` for command `id` that is no conflict: who goes first where.
pub fn notes(overrides: &Overrides, id: &str, keys: &[String]) -> Vec<String> {
    let Some(this) = command(id) else { return Vec::new() };
    let mut notes = Vec::new();
    for (other, theirs) in COMMANDS.iter().zip(effective(overrides)) {
        let Some(key) = keys.iter().find(|key| theirs.iter().any(|k| same(k, key))).map(|key| shown(key)) else {
            continue;
        };
        if this.scope == Scope::App && other.scope != Scope::App {
            notes.push(format!("In {}, {key} is “{}”.", other.scope.place(), other.name));
        } else if this.scope != Scope::App && other.scope == Scope::App {
            notes.push(format!("Goes before “{}” while you are in {}.", other.name, this.scope.place()));
        }
    }
    if let Some(key) = keys.iter().find(|key| shell_needs(key)) {
        match this.scope {
            Scope::App if id != LEAVES_TERMINAL => notes.push(format!("In a terminal, {} goes to the shell.", shown(key))),
            Scope::Terminal => notes.push(format!("The shell no longer gets {}.", shown(key))),
            _ if id == LEAVES_TERMINAL => notes.push(format!("The shell no longer gets {}.", shown(key))),
            _ => {}
        }
    }
    notes
}

// ----- in the running app ------------------------------------------------------------------------------

/// The keys in use.
struct Keys {
    /// The bindings of the component library and the ones that are not in the table, put back every
    /// time the keys change: a keymap can only be cleared as a whole.
    base: Vec<KeyBinding>,
    overrides: Overrides,
    effective: Vec<Vec<String>>,
}

impl Global for Keys {}

/// Binds the default keys. Everything bound before this stays as it is; nothing may be bound after.
pub fn install(cx: &mut App) {
    let base = cx.key_bindings().borrow().bindings().cloned().collect();
    cx.set_global(Keys { base, overrides: Overrides::new(), effective: effective(&Overrides::new()) });
    bind(cx);
}

/// Uses the user's keys from now on: in the bindings, the menu bar and the hints.
pub fn set(overrides: &Overrides, cx: &mut App) {
    if !cx.has_global::<Keys>() || cx.global::<Keys>().overrides == *overrides {
        return;
    }
    let keys = cx.global_mut::<Keys>();
    keys.effective = effective(overrides);
    keys.overrides = overrides.clone();
    bind(cx);
}

fn bind(cx: &mut App) {
    let keys = cx.global::<Keys>();
    let mut bindings = keys.base.clone();
    let load = |key: &str, action: Box<dyn Action>, context: Option<&str>, bindings: &mut Vec<KeyBinding>| {
        let context = context.map(|context| KeyBindingContextPredicate::parse(context).expect("a context of this file").into());
        // the keys were parsed by `effective`
        if let Ok(binding) = KeyBinding::load(key, action, context, false, None, cx) {
            bindings.push(binding);
        }
    };
    let of = |scope: Scope| COMMANDS.iter().zip(&keys.effective).filter(move |(command, _)| command.scope == scope);
    // Of two bindings that fit, the one bound last wins: from wide to narrow.
    for (command, keys) in of(Scope::App) {
        for key in keys {
            // A text field's own binding of the key would win over one without a context.
            if text_use(key, cx).is_some() {
                load(key, (command.action)(), Some("Input"), &mut bindings);
            }
            load(key, (command.action)(), None, &mut bindings);
        }
    }
    let app_keys = of(Scope::App).filter(|(command, _)| command.id != LEAVES_TERMINAL).flat_map(|(_, keys)| keys.iter().cloned());
    let shell = SHELL.iter().copied().chain(shell_letters()).map(String::from).chain(app_keys.filter(|key| shell_needs(key)));
    for key in shell.collect::<Vec<String>>() {
        load(&key, Box::new(NoAction), Some("Terminal"), &mut bindings);
    }
    for (command, keys) in of(Scope::App).filter(|(command, _)| command.id == LEAVES_TERMINAL) {
        for key in keys {
            load(key, (command.action)(), Some("Terminal"), &mut bindings);
        }
    }
    for scope in [Scope::Terminal, Scope::Browser, Scope::Picture] {
        for (command, keys) in of(scope) {
            for context in scope.contexts() {
                // our menus show the last one
                for key in keys.iter().rev() {
                    load(key, (command.action)(), *context, &mut bindings);
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    let dictate = hint("dictate", cx);
    cx.clear_key_bindings();
    cx.bind_keys(bindings);
    #[cfg(target_os = "macos")]
    cx.set_global(crate::dictation::Key(dictate));
    // The menu bar shows the keys of the moment it is made.
    crate::set_menus(cx);
}

/// Off macOS the text inputs of the library use Ctrl with letters, which are the shell's in a
/// terminal; on macOS nothing takes them there.
fn shell_letters() -> impl Iterator<Item = &'static str> {
    let letters: &[&str] = if cfg!(target_os = "macos") {
        &[]
    } else {
        &[
            "ctrl-s", "ctrl-w", "ctrl-p", "ctrl-q", "ctrl-k", "ctrl-t", "ctrl-shift-k", "ctrl-,", "ctrl-a", "ctrl-e", "ctrl-c", "ctrl-v",
            "ctrl-z", "ctrl-y", "ctrl-x", "ctrl-d", "ctrl-u", "ctrl-l", "ctrl-r", "ctrl-f", "ctrl-b", "ctrl-n", "ctrl-h",
        ]
    };
    letters.iter().copied()
}

/// What the library's text fields and editors do with `keys`: "move to end".
fn text_use(keys: &str, cx: &App) -> Option<String> {
    let input = [KeyContext::try_from("Input").ok()?];
    let wanted = canonical(keys)?;
    let base = &cx.global::<Keys>().base;
    let binding = base.iter().rev().find(|binding| {
        binding.predicate().is_some_and(|predicate| predicate.eval(&input))
            && binding.keystrokes().iter().map(|stroke| written(stroke.inner())).collect::<Vec<_>>().join(" ") == wanted
    })?;
    let name = binding.action().name().rsplit("::").next().unwrap_or_default();
    let mut words = String::new();
    for c in name.chars() {
        if c.is_uppercase() && !words.is_empty() {
            words.push(' ');
        }
        words.extend(c.to_lowercase());
    }
    Some(words)
}

/// What would stop working if `id` got `keys`, besides other commands: asked about first.
pub fn warning(id: &str, keys: &str, cx: &App) -> Option<String> {
    let scope = command(id)?.scope;
    if let Some((_, what)) = FIXED.iter().find(|(key, _)| scope == Scope::App && same(key, keys)) {
        return Some(format!("{} is also “{what}”, which then stops working.", shown(keys)));
    }
    let what = text_use(keys, cx).filter(|_| scope.has_text())?;
    let place = if scope == Scope::App { "Text fields and the editor use" } else { "Text fields in the browser tab use" };
    Some(format!("{place} {} for “{what}”, which then stops working.", shown(keys)))
}

/// The keys of command `id`, the first one as shown in hints; empty when it has none.
pub fn hint(id: &str, cx: &App) -> SharedString {
    debug_assert!(command(id).is_some(), "no command {id}");
    let ix = COMMANDS.iter().position(|command| command.id == id);
    let first = ix.zip(cx.try_global::<Keys>()).and_then(|(ix, keys)| keys.effective[ix].first());
    first.map(|key| shown(key)).unwrap_or_default().into()
}

#[cfg(test)]
mod tests {
    use super::{assign, check, clashes, defaults, effective, notes, parse, same, shown, written, Overrides, Scope, COMMANDS, FIXED, TEXT};

    fn keys_of(overrides: &Overrides, id: &str) -> Vec<String> {
        effective(overrides)[COMMANDS.iter().position(|command| command.id == id).unwrap()].clone()
    }

    fn reset(overrides: &mut Overrides, id: &str) {
        assign(overrides, id, defaults(id));
    }

    fn one(key: &str) -> Vec<String> {
        vec![key.to_string()]
    }

    #[test]
    fn the_defaults_are_usable_and_do_not_clash() {
        for (ix, command) in COMMANDS.iter().enumerate() {
            assert!(COMMANDS[..ix].iter().all(|other| other.id != command.id), "{} is there twice", command.id);
            for key in command.defaults {
                assert_eq!(check(command.scope, key), Ok(()), "{} {key}", command.id);
            }
            // nothing was dropped as a double
            assert_eq!(keys_of(&Overrides::new(), command.id), command.defaults, "{}", command.id);
        }
        for (key, _) in FIXED {
            assert!(parse(key).is_some() && COMMANDS.iter().all(|command| !command.defaults.contains(key)));
        }
    }

    #[test]
    fn keys_that_type_or_that_text_fields_need_are_refused() {
        for key in ["a", "shift-a", "alt-l", "enter", "escape", "alt-left", "shift", "cmd-", "", "a b", "shift control", "nonsense-x"] {
            assert!(check(Scope::App, key).is_err(), "{key}");
        }
        for key in ["f5", "shift-f5", "ctrl-j", "cmd--", "cmd-+", "ctrl-alt-left", "shift shift", "control control"] {
            assert_eq!(check(Scope::App, key), Ok(()), "{key}");
        }
        assert!(check(Scope::App, TEXT[0]).is_err() && check(Scope::Browser, TEXT[2]).is_err());
        assert!(check(Scope::Terminal, TEXT[0]).is_ok());
    }

    #[test]
    fn the_same_press_is_recognised_however_it_is_written() {
        assert!(same("cmd-shift-k", "shift-cmd-k") && same("cmd-+", "cmd-shift-=") && same("cmd-K", "cmd-shift-k"));
        assert!(!same("cmd-k", "cmd-shift-k") && !same("bad-", "bad-x"));
        let stroke = parse("shift-cmd-alt--").unwrap().remove(0);
        assert!(same(&written(&stroke), "cmd-alt-shift--"));
    }

    #[test]
    fn a_taken_key_moves_and_comes_back() {
        let mut own = Overrides::new();
        let push = keys_of(&own, "git-push");
        assert_eq!(clashes(&own, "save", &push).iter().map(|c| c.id).collect::<Vec<_>>(), ["git-push"]);
        assign(&mut own, "save", push.clone());
        assert_eq!((keys_of(&own, "save"), keys_of(&own, "git-push")), (push.clone(), vec![]));
        // Save has its own key again: so has Push
        reset(&mut own, "save");
        assert!(own.is_empty() && keys_of(&own, "git-push") == push);
        // Push takes back its default from a user's key: that command has none left
        assign(&mut own, "save", push.clone());
        assert_eq!(clashes(&own, "git-push", &defaults("git-push"))[0].id, "save");
        reset(&mut own, "git-push");
        assert_eq!((keys_of(&own, "git-push"), keys_of(&own, "save")), (push, vec![]));
    }

    #[test]
    fn only_the_taken_key_of_several_is_lost() {
        let mut own = Overrides::new();
        assign(&mut own, "save", one("ctrl-`"));
        assert_eq!(keys_of(&own, "toggle-terminal"), ["alt-f12"]);
    }

    #[test]
    fn a_removed_shortcut_stays_removed() {
        let mut own = Overrides::new();
        assign(&mut own, "quit", vec![]);
        assert!(keys_of(&own, "quit").is_empty() && own.contains_key("quit"));
    }

    #[test]
    fn other_scopes_do_not_clash_but_are_told() {
        let mut own = Overrides::new();
        let copy = defaults("terminal-close-tab");
        assert!(clashes(&own, "terminal-copy", &defaults("git-commit")).is_empty());
        assert!(notes(&own, "terminal-copy", &defaults("git-commit")).iter().any(|note| note.contains("Commit")));
        assert_eq!(clashes(&own, "terminal-copy", &copy)[0].id, "terminal-close-tab");
        assign(&mut own, "save", one("ctrl-j"));
        assert!(notes(&own, "save", &one("ctrl-j")).iter().any(|note| note.contains("shell")));
        assert!(notes(&own, "toggle-terminal", &one("ctrl-g")).iter().any(|note| note.contains("no longer")));
    }

    #[test]
    fn a_broken_file_does_no_harm() {
        let mut own = Overrides::new();
        own.insert("gone".into(), one("cmd-s"));
        own.insert("save".into(), vec!["nonsense-x".into(), "a".into()]);
        own.insert("git-push".into(), one("ctrl-alt-p"));
        own.insert("git-commit".into(), vec!["ctrl-alt-p".into(), "bad-".into()]);
        assert_eq!(keys_of(&own, "save"), COMMANDS[0].defaults);
        // two commands with one key: the first of the table has it
        assert_eq!((keys_of(&own, "git-commit"), keys_of(&own, "git-push")), (one("ctrl-alt-p"), vec![]));
    }

    #[test]
    fn keys_are_shown_as_the_system_writes_them() {
        let (search, push) = (shown("shift shift"), shown(defaults("git-push")[0].as_str()));
        if cfg!(target_os = "macos") {
            assert_eq!((search.as_str(), push.as_str(), shown("alt-f12").as_str()), ("Double ⇧", "⇧⌘K", "⌥F12"));
        } else {
            assert_eq!((search.as_str(), push.as_str(), shown("alt-f12").as_str()), ("Double Shift", "Ctrl+Shift+K", "Alt+F12"));
        }
    }
}
