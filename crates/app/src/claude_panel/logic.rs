//! The parts of the Claude panel that need no window: titles, tool rows, pasted paths, when to
//! play a sound. Kept free of GPUI so they can be unit tested.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ws_core::api::{ClaudeSettings, Sound};

/// The tab title of a session nothing was sent in yet.
pub const NEW_SESSION_TITLE: &str = "New session";

/// Longest session title, in characters (including the "…" of a cut one).
pub const TITLE_CHARS: usize = 40;

/// A turn shorter than this ends without a sound: the user is still looking at it.
#[allow(dead_code)] // used by the shell (through `sound_for_turn`), not by claude_demo
pub const QUIET_TURN: Duration = Duration::from_secs(3);

/// The session title for a first prompt: one line, at most [`TITLE_CHARS`] characters.
/// An empty prompt (only attachments) gives the name of the first attachment.
pub fn title_from_prompt(prompt: &str, first_attachment: Option<&str>) -> String {
    let words: Vec<&str> = prompt.split_whitespace().collect();
    let line = words.join(" ");
    let line = if line.is_empty() { first_attachment.unwrap_or(NEW_SESSION_TITLE).to_string() } else { line };
    if line.chars().count() <= TITLE_CHARS {
        return line;
    }
    let mut cut: String = line.chars().take(TITLE_CHARS - 1).collect();
    cut.truncate(cut.trim_end().len());
    cut.push('…');
    cut
}

/// How a tool call is coloured in its row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    /// Changes a file.
    Edit,
    /// Makes a file.
    Create,
    /// Anything else: reading, searching, commands.
    Other,
}

/// One tool call as the conversation shows it: "Edit  routes/api.php  backend".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolLine {
    pub kind: ToolKind,
    /// The verb in the first column.
    pub verb: String,
    /// The file path (relative to its repo when it is in one) or the command; can be empty.
    pub detail: String,
    /// The repo the file is in; empty when it is in none or the tool has no file.
    pub repo: String,
    /// `detail` is the path of a file (it gets a file-type icon).
    pub is_file: bool,
}

/// Turns a tool name and its one-line summary into a row. `roots` are the folders paths are
/// shown relative to, with the label for the last column: the repos first, then the ticket
/// folder with an empty label.
pub fn tool_line(name: &str, summary: &str, roots: &[(PathBuf, String)]) -> ToolLine {
    let (kind, verb) = match name {
        "Edit" | "MultiEdit" | "NotebookEdit" => (ToolKind::Edit, "Edit"),
        "Write" => (ToolKind::Create, "Create"),
        "Bash" => (ToolKind::Other, "Run"),
        "Grep" | "Glob" => (ToolKind::Other, "Search"),
        "Task" | "Agent" => (ToolKind::Other, "Agent"),
        "" => (ToolKind::Other, "Tool"),
        other => (ToolKind::Other, other),
    };
    let has_path = matches!(name, "Read" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit");
    let (detail, repo) = if has_path { relative_to_roots(summary, roots) } else { (summary.to_string(), String::new()) };
    ToolLine { kind, verb: verb.to_string(), detail, repo, is_file: has_path && !summary.trim().is_empty() }
}

/// `path` relative to the longest root that contains it, with that root's label.
fn relative_to_roots(path: &str, roots: &[(PathBuf, String)]) -> (String, String) {
    let full = Path::new(path);
    let mut best: Option<(&Path, &str, usize)> = None;
    for (root, label) in roots {
        if let Ok(rest) = full.strip_prefix(root) {
            let depth = root.components().count();
            if best.is_none_or(|(_, _, found)| depth > found) {
                best = Some((rest, label.as_str(), depth));
            }
        }
    }
    match best {
        Some((rest, label, _)) if !rest.as_os_str().is_empty() => {
            (rest.to_string_lossy().replace('\\', "/"), label.to_string())
        }
        _ => (path.to_string(), String::new()),
    }
}

/// The paths in a pasted text, when the text is nothing but paths: every non-empty line is an
/// absolute path (optionally a `file://` URL, optionally in quotes) for which `exists` is true.
/// `None` when the text is anything else, so it is pasted as text.
pub fn pasted_paths(text: &str, exists: impl Fn(&Path) -> bool) -> Option<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let line = line.strip_prefix("file://").unwrap_or(line);
        let line = line
            .strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
            .or_else(|| line.strip_prefix('\'').and_then(|rest| rest.strip_suffix('\'')))
            .unwrap_or(line);
        let path = PathBuf::from(line);
        if !path.is_absolute() || !exists(&path) {
            return None;
        }
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    (!paths.is_empty() && paths.len() <= 50).then_some(paths)
}

/// The sound to play when a turn ends, if any. `attention`: Claude cannot go on without the
/// user (a tool was denied, the CLI needs a login); `watched`: the session is on screen in the
/// active window.
///
/// - Stopped by the user: none.
/// - Needs the user: the question sound when that is on, else the done sound when that is on,
///   however short the turn was.
/// - Otherwise the done sound when that is on, unless the user watched a turn that took no
///   longer than [`QUIET_TURN`] (a quick answer in view needs no sound; one in another session,
///   ticket or app does).
#[allow(dead_code)] // for the shell; claude_demo has no use for it
pub fn sound_for_turn(settings: &ClaudeSettings, took: Duration, attention: bool, stopped: bool, watched: bool) -> Option<Sound> {
    if stopped {
        return None;
    }
    if attention && settings.sound_question {
        return Some(Sound::Question);
    }
    let worth_it = attention || !watched || took > QUIET_TURN;
    (settings.sound_done && worth_it).then_some(Sound::Done)
}

/// "5 min ago", "3 h ago", "2 days ago" for the history list.
pub fn ago(now_unix: u64, then_unix: u64) -> String {
    let seconds = now_unix.saturating_sub(then_unix);
    let plural = |n: u64, unit: &str| if n == 1 { format!("1 {unit} ago") } else { format!("{n} {unit}s ago") };
    match seconds {
        0..=59 => "just now".to_string(),
        60..=3599 => format!("{} min ago", seconds / 60),
        3600..=86_399 => format!("{} h ago", seconds / 3600),
        _ => plural(seconds / 86_400, "day"),
    }
}

/// The label of a model id in the picker; an id that is not listed is shown as it is.
pub fn model_label(id: Option<&str>) -> String {
    ws_core::api::claude_models()
        .into_iter()
        .find(|choice| choice.id.as_deref() == id)
        .map(|choice| choice.label)
        .unwrap_or_else(|| id.unwrap_or("Default").to_string())
}

/// A short name for the model id the CLI reports: `claude-opus-5-5` gives "Opus 5.5",
/// `claude-sonnet-5` "Sonnet 5", `claude-3-5-sonnet-20241022` "Sonnet 3.5". Dates
/// (`-20251101`, `@20251101`), `-latest`, a Bedrock version (`-v1:0`), a provider prefix
/// (`us.anthropic.`, `anthropic/`) and bracketed tags (`[1m]`) are left out. An id that is not
/// built like this is shown as it is (without tags and surrounding spaces).
pub fn friendly_model(id: &str) -> String {
    // without "[1m]" and the like
    let mut plain = String::new();
    let mut depth = 0usize;
    for c in id.chars() {
        match c {
            '[' => depth += 1,
            ']' => depth = depth.saturating_sub(1),
            c if depth == 0 => plain.push(c),
            _ => {}
        }
    }
    let plain = plain.trim();
    let lower = plain.to_ascii_lowercase();
    let known = ["fable", "opus", "sonnet", "haiku"];
    // "us.anthropic.claude-…", "anthropic/claude-…"
    let core = match lower.find("claude-") {
        Some(at) if at == 0 || lower[..at].ends_with(['.', '/']) => &lower[at + "claude-".len()..],
        _ if known.contains(&lower.as_str()) => lower.as_str(),
        _ => return plain.to_string(),
    };
    let core = core.split('@').next().unwrap_or(core);
    let mut words: Vec<&str> = Vec::new();
    let mut numbers: Vec<&str> = Vec::new();
    for part in core.split('-') {
        let digits = !part.is_empty() && part.chars().all(|c| c.is_ascii_digit());
        if digits && part.len() <= 2 {
            numbers.push(part);
        } else if (digits && part.len() == 8) || part == "latest" || is_version_suffix(part) {
            // a date or a deployment version: not part of the name
        } else if !part.is_empty() && part.chars().all(|c| c.is_ascii_alphabetic()) {
            words.push(part);
        } else {
            return plain.to_string();
        }
    }
    if words.is_empty() {
        return plain.to_string();
    }
    let mut label = words
        .iter()
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map(|first| first.to_ascii_uppercase().to_string() + chars.as_str()).unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ");
    if !numbers.is_empty() {
        label.push(' ');
        label.push_str(&numbers.join("."));
    }
    label
}

/// "v1:0", "v2": the version Bedrock appends to a model id.
fn is_version_suffix(part: &str) -> bool {
    part.strip_prefix('v').is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit() || c == ':'))
}

/// What the model button of a session shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerLabel {
    /// "Default", or the chosen model.
    pub main: String,
    /// With "Default": the model actually in use, once the CLI named it. Shown muted.
    pub detail: Option<String>,
    /// The tooltip.
    pub hint: String,
}

/// The tooltip of the model button while nobody knows what "Default" stands for.
pub const DEFAULT_MODEL_HINT: &str = "Set by Claude Code; shown after the first reply";

/// The label of the model button: `chosen` is the session's model (`None` = Default),
/// `resolved` the model id the CLI last reported while the session was on Default.
pub fn picker_label(chosen: Option<&str>, resolved: Option<&str>) -> PickerLabel {
    match chosen {
        Some(id) => {
            let listed = ws_core::api::claude_models().into_iter().find(|choice| choice.id.as_deref() == Some(id));
            let main = listed.map(|choice| choice.label).unwrap_or_else(|| friendly_model(id));
            PickerLabel { main, detail: None, hint: "Model for this session".to_string() }
        }
        None => {
            let resolved = resolved.map(str::trim).filter(|id| !id.is_empty());
            PickerLabel {
                main: "Default".to_string(),
                detail: resolved.map(friendly_model),
                hint: match resolved {
                    Some(id) => format!("Claude Code's default model, currently {id}"),
                    None => DEFAULT_MODEL_HINT.to_string(),
                },
            }
        }
    }
}

/// What the shell is told when the CLI says it is not signed in.
pub const LOGIN_REASON: &str = "Claude Code is not logged in. Run claude in a terminal and use /login.";

/// Whether an error text of the CLI means that it is not signed in (or its key is refused), so
/// that Claude cannot go on without the user.
pub fn login_needed(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    ["not logged in", "/login", "invalid api key", "authentication_failed", "authentication_error", "oauth token"]
        .iter()
        .any(|sign| message.contains(sign))
}

/// The one line the shell is told when tools were denied: "Claude was not allowed to use Bash".
pub fn denied_reason(tools: &[String]) -> String {
    match tools {
        [] => "Claude was not allowed to use a tool".to_string(),
        [one] => format!("Claude was not allowed to use {one}"),
        [first @ .., last] => format!("Claude was not allowed to use {} and {last}", first.join(", ")),
    }
}

/// How long a turn took, in whole seconds (rounded), for `TurnFinished`.
pub fn turn_seconds(took: Duration) -> u64 {
    (took.as_millis() as u64 + 500) / 1000
}

/// The label of a permission mode; an unknown one is shown as it is.
pub fn permission_label(id: &str) -> String {
    ws_core::api::claude_permission_modes()
        .into_iter()
        .find(|choice| choice.id == id)
        .map(|choice| choice.label.to_string())
        .unwrap_or_else(|| id.to_string())
}

/// What to add to GPUI's own sideways scroll of the session tabs for one wheel or trackpad
/// event with the pixel deltas `dx`, `dy`.
///
/// A container that scrolls only sideways moves by `dx` when it is not zero and by `dy`
/// otherwise (gpui 0.3 `paint_scroll_listener`). A vertical swipe on a trackpad nearly always
/// carries a little `dx` as well, so the strip crawled by that bit instead of following the
/// swipe. When the event is mostly vertical this returns `dy - dx`, which makes the total `dy`.
pub fn tab_strip_scroll_fix(dx: f32, dy: f32) -> f32 {
    if dx != 0. && dy.abs() > dx.abs() {
        dy - dx
    } else {
        0.
    }
}

/// The one-line explanation of a permission mode; empty for an unknown one.
pub fn permission_hint(id: &str) -> &'static str {
    ws_core::api::claude_permission_modes().into_iter().find(|choice| choice.id == id).map(|choice| choice.hint).unwrap_or("")
}

/// The permission mode a session runs with: its own choice, else the one of the settings.
pub fn session_permission_mode<'a>(own: Option<&'a str>, settings: &'a ClaudeSettings) -> &'a str {
    own.map(str::trim).filter(|mode| !mode.is_empty()).unwrap_or(&settings.permission_mode)
}

/// The label of an effort level in the pickers ("Default" for none); an unknown one is shown as
/// it is.
pub fn effort_label(id: Option<&str>) -> String {
    ws_core::api::claude_efforts()
        .into_iter()
        .find(|choice| choice.id.as_deref() == id)
        .map(|choice| choice.label)
        .unwrap_or_else(|| id.unwrap_or("Default").to_string())
}

/// The effort as the model button shows it: the level, short, or "Effort" for the CLI's
/// default (which the button leaves out).
pub fn effort_short(id: Option<&str>) -> String {
    match id {
        None => "Effort".to_string(),
        Some("xhigh") => "XHigh".to_string(),
        Some(other) => effort_label(Some(other)),
    }
}

/// The effort line of the model button's tooltip.
pub fn effort_hint(id: Option<&str>) -> String {
    match id {
        None => "Effort for this session: Claude Code's default".to_string(),
        Some(_) => format!("Effort for this session: {}", effort_label(id)),
    }
}

/// What the permissions button of the input box says: short, so that three pickers fit.
pub fn permission_short(id: &str) -> String {
    match id {
        "acceptEdits" => "Edits".to_string(),
        "plan" => "Plan".to_string(),
        other => permission_label(other),
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use ws_core::api::{ClaudeSettings, Sound};

    use super::{
        ago, denied_reason, effort_hint, effort_label, effort_short, friendly_model, login_needed, model_label,
        pasted_paths, permission_hint, permission_label, permission_short, picker_label, session_permission_mode,
        sound_for_turn, tab_strip_scroll_fix, title_from_prompt, tool_line, turn_seconds, ToolKind, DEFAULT_MODEL_HINT,
    };

    #[test]
    fn titles() {
        assert_eq!(title_from_prompt("  Add a login\n endpoint ", None), "Add a login endpoint");
        let long = title_from_prompt("Review every API route in the backend and list the ones without tests", None);
        assert_eq!(long, "Review every API route in the backend a…");
        assert_eq!(long.chars().count(), 40);
        assert_eq!(title_from_prompt("  ", Some("design.png")), "design.png");
        assert_eq!(title_from_prompt("", None), "New session");
        // cut on a character boundary
        assert_eq!(title_from_prompt(&"é".repeat(60), None).chars().count(), 40);
    }

    fn roots() -> Vec<(PathBuf, String)> {
        vec![
            (PathBuf::from("/p/acme/T-1/backend"), "backend".to_string()),
            (PathBuf::from("/p/acme/main/frontend"), "frontend".to_string()),
            (PathBuf::from("/p/acme/T-1"), String::new()),
        ]
    }

    #[test]
    fn tool_rows() {
        let edit = tool_line("Edit", "/p/acme/T-1/backend/routes/api.php", &roots());
        assert_eq!((edit.kind, edit.verb.as_str()), (ToolKind::Edit, "Edit"));
        assert_eq!((edit.detail.as_str(), edit.repo.as_str()), ("routes/api.php", "backend"));
        assert!(edit.is_file);

        let create = tool_line("Write", "/p/acme/main/frontend/pages/login.vue", &roots());
        assert_eq!((create.kind, create.verb.as_str()), (ToolKind::Create, "Create"));
        assert_eq!((create.detail.as_str(), create.repo.as_str()), ("pages/login.vue", "frontend"));

        // in the ticket folder but in no repo; outside everything; the root itself
        assert_eq!(tool_line("Read", "/p/acme/T-1/NOTES.md", &roots()).detail, "NOTES.md");
        assert_eq!(tool_line("Read", "/etc/hosts", &roots()).detail, "/etc/hosts");
        assert_eq!(tool_line("Read", "/p/acme/T-1/backend", &roots()).detail, "/p/acme/T-1/backend");

        let bash = tool_line("Bash", "php artisan test /p/acme/T-1/backend", &roots());
        assert_eq!((bash.verb.as_str(), bash.detail.as_str(), bash.repo.as_str()), ("Run", "php artisan test /p/acme/T-1/backend", ""));
        assert!(!bash.is_file && !tool_line("Read", " ", &roots()).is_file);
        assert_eq!(tool_line("Grep", "TODO", &roots()).verb, "Search");
        assert_eq!(tool_line("WebFetch", "", &roots()).verb, "WebFetch");
        assert_eq!(tool_line("", "", &roots()).verb, "Tool");
    }

    #[test]
    fn pasted_text_that_is_only_paths() {
        let exists = |path: &Path| ["/real/a.php", "/real/b c.png"].iter().any(|real| path == Path::new(real));
        assert_eq!(
            pasted_paths("/real/a.php\n\n  file:///real/b c.png \n\"/real/a.php\"\n", exists),
            Some(vec![PathBuf::from("/real/a.php"), PathBuf::from("/real/b c.png")])
        );
        assert_eq!(pasted_paths("/real/a.php and some words", exists), None);
        assert_eq!(pasted_paths("/real/a.php\n/gone/b.php", exists), None);
        assert_eq!(pasted_paths("relative/a.php", |_| true), None);
        assert_eq!(pasted_paths("  \n", exists), None);
        assert_eq!(pasted_paths("Fix the header", exists), None);
    }

    #[test]
    fn sounds() {
        let on = ClaudeSettings { sound_done: true, sound_question: true, ..Default::default() };
        let off = ClaudeSettings { sound_done: false, sound_question: false, ..Default::default() };
        let long = Duration::from_secs(10);
        let short = Duration::from_secs(1);
        assert_eq!(sound_for_turn(&on, long, false, false, true), Some(Sound::Done));
        // a quick answer in view is quiet, one out of view is not
        assert_eq!(sound_for_turn(&on, short, false, false, true), None);
        assert_eq!(sound_for_turn(&on, short, false, false, false), Some(Sound::Done));
        assert_eq!(sound_for_turn(&on, short, true, false, true), Some(Sound::Question));
        assert_eq!(sound_for_turn(&on, long, true, true, false), None);
        assert_eq!(sound_for_turn(&off, long, true, false, false), None);
        // question sound off: a turn that needs the user still makes the done sound
        let done_only = ClaudeSettings { sound_done: true, sound_question: false, ..Default::default() };
        assert_eq!(sound_for_turn(&done_only, long, true, false, true), Some(Sound::Done));
        assert_eq!(sound_for_turn(&done_only, short, true, false, true), Some(Sound::Done));
    }

    #[test]
    fn friendly_model_names() {
        for (id, label) in [
            ("claude-opus-5-5", "Opus 5.5"),
            ("claude-sonnet-5", "Sonnet 5"),
            ("claude-fable-5-2", "Fable 5.2"),
            ("claude-opus-4-5-20251101", "Opus 4.5"),
            ("claude-sonnet-5[1m]", "Sonnet 5"),
            (" claude-opus-5-5-20261002[1m] ", "Opus 5.5"),
            ("claude-haiku-4-5@20251001", "Haiku 4.5"),
            ("claude-sonnet-4-latest", "Sonnet 4"),
            ("claude-3-5-sonnet-20241022", "Sonnet 3.5"),
            ("claude-3-opus", "Opus 3"),
            ("us.anthropic.claude-opus-4-5-20251101-v1:0", "Opus 4.5"),
            ("anthropic/claude-sonnet-5", "Sonnet 5"),
            ("Claude-Opus-5-5", "Opus 5.5"),
            ("claude-fake-1", "Fake 1"),
            ("opus", "Opus"),
            ("sonnet[1m]", "Sonnet"),
            // not built like a Claude model id: shown as it is
            ("gpt-x", "gpt-x"),
            ("my-proxy/model_7", "my-proxy/model_7"),
            ("claude-opus-5.5", "claude-opus-5.5"),
            ("claude-5", "claude-5"),
            ("claude-", "claude-"),
            ("notclaude-opus-5", "notclaude-opus-5"),
            ("custom[beta]", "custom"),
            ("", ""),
        ] {
            assert_eq!(friendly_model(id), label, "{id}");
        }
    }

    #[test]
    fn model_button() {
        let unknown = picker_label(None, None);
        assert_eq!((unknown.main.as_str(), unknown.detail.as_deref(), unknown.hint.as_str()), ("Default", None, DEFAULT_MODEL_HINT));
        assert_eq!(picker_label(None, Some("  ")), unknown);

        let known = picker_label(None, Some("claude-opus-5-5[1m]"));
        assert_eq!((known.main.as_str(), known.detail.as_deref()), ("Default", Some("Opus 5.5")));
        assert!(known.hint.contains("claude-opus-5-5[1m]"), "{}", known.hint);

        // a chosen model is shown alone, whatever the default was
        let chosen = picker_label(Some("sonnet"), Some("claude-opus-5-5"));
        assert_eq!((chosen.main.as_str(), chosen.detail.as_deref()), ("Sonnet", None));
        assert_eq!(picker_label(Some("claude-fable-5-2"), None).main, "Fable 5.2");
        assert_eq!(picker_label(Some("odd one"), None).main, "odd one");
    }

    #[test]
    fn attention() {
        assert!(login_needed("Not logged in · Please run /login"));
        assert!(login_needed("Invalid API key · Please run /login"));
        assert!(login_needed("API Error: 401 authentication_error"));
        assert!(!login_needed("boom: the fake CLI crashed on purpose"));
        assert!(!login_needed("Overloaded"));
        assert_eq!(denied_reason(&["Bash".to_string()]), "Claude was not allowed to use Bash");
        assert_eq!(
            denied_reason(&["Bash".to_string(), "Write".to_string(), "WebFetch".to_string()]),
            "Claude was not allowed to use Bash, Write and WebFetch"
        );
        assert_eq!(denied_reason(&[]), "Claude was not allowed to use a tool");
        assert_eq!(turn_seconds(Duration::from_millis(0)), 0);
        assert_eq!(turn_seconds(Duration::from_millis(1499)), 1);
        assert_eq!(turn_seconds(Duration::from_millis(1500)), 2);
        assert_eq!(turn_seconds(Duration::from_secs(75)), 75);
    }

    #[test]
    fn labels() {
        assert_eq!(ago(1000, 990), "just now");
        assert_eq!(ago(10_000, 10_000 - 300), "5 min ago");
        assert_eq!(ago(100_000, 100_000 - 7200), "2 h ago");
        assert_eq!(ago(1_000_000, 1_000_000 - 86_400), "1 day ago");
        assert_eq!(ago(1_000_000, 1_000_000 - 3 * 86_400), "3 days ago");
        assert_eq!(ago(5, 10), "just now");
        assert_eq!(model_label(None), "Default");
        assert_eq!(model_label(Some("opus")), "Opus");
        assert_eq!(model_label(Some("claude-x-1")), "claude-x-1");
        assert_eq!(permission_label("acceptEdits"), "Accept edits");
        assert_eq!(permission_label("bypassPermissions"), "Full access");
        assert_eq!(permission_label("odd"), "odd");
        assert!(permission_hint("bypassPermissions").contains("shell commands"));
        assert_eq!(permission_hint("odd"), "");
        assert_eq!(permission_short("acceptEdits"), "Edits");
        assert_eq!(permission_short("auto"), "Auto");
        assert_eq!(permission_short("bypassPermissions"), "Full access");
    }

    #[test]
    fn efforts_and_session_modes() {
        assert_eq!(effort_label(None), "Default");
        assert_eq!(effort_label(Some("xhigh")), "Extra high");
        assert_eq!(effort_label(Some("odd")), "odd");
        assert_eq!(effort_short(None), "Effort");
        assert_eq!(effort_short(Some("xhigh")), "XHigh");
        assert_eq!(effort_short(Some("max")), "Max");
        assert!(effort_hint(None).contains("default"));
        assert!(effort_hint(Some("low")).ends_with("Low"));

        // a mouse wheel (no dx) and a sideways swipe need nothing; a vertical swipe with a bit
        // of dx is made to scroll by its dy
        assert_eq!(tab_strip_scroll_fix(0., -30.), 0.);
        assert_eq!(tab_strip_scroll_fix(-25., 3.), 0.);
        assert_eq!(tab_strip_scroll_fix(10., 10.), 0.);
        assert_eq!(tab_strip_scroll_fix(0.5, -30.), -30.5);
        assert_eq!(0.5 + tab_strip_scroll_fix(0.5, -30.), -30.);

        let settings = ClaudeSettings { permission_mode: "plan".into(), ..Default::default() };
        assert_eq!(session_permission_mode(None, &settings), "plan");
        assert_eq!(session_permission_mode(Some(" "), &settings), "plan");
        assert_eq!(session_permission_mode(Some("bypassPermissions"), &settings), "bypassPermissions");
    }
}
