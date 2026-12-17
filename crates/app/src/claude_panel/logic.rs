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
    ToolLine { kind, verb: verb.to_string(), detail, repo }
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

/// The sound to play when a turn ends, if any. A turn in which a tool was denied asks for the
/// user's attention (the question sound, when that is on) however short it was; any other turn
/// plays the done sound when that is on, the turn was not stopped by the user and it took
/// longer than [`QUIET_TURN`].
pub fn sound_for_turn(settings: &ClaudeSettings, took: Duration, denied: bool, stopped: bool) -> Option<Sound> {
    if stopped {
        return None;
    }
    if denied && settings.sound_question {
        return Some(Sound::Question);
    }
    (settings.sound_done && took > QUIET_TURN).then_some(Sound::Done)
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

/// The label of a permission mode; an unknown one is shown as it is.
pub fn permission_label(id: &str) -> String {
    ws_core::api::claude_permission_modes()
        .into_iter()
        .find(|choice| choice.id == id)
        .map(|choice| choice.label.to_string())
        .unwrap_or_else(|| id.to_string())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use ws_core::api::{ClaudeSettings, Sound};

    use super::{ago, model_label, pasted_paths, permission_label, sound_for_turn, title_from_prompt, tool_line, ToolKind};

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

        let create = tool_line("Write", "/p/acme/main/frontend/pages/login.vue", &roots());
        assert_eq!((create.kind, create.verb.as_str()), (ToolKind::Create, "Create"));
        assert_eq!((create.detail.as_str(), create.repo.as_str()), ("pages/login.vue", "frontend"));

        // in the ticket folder but in no repo; outside everything; the root itself
        assert_eq!(tool_line("Read", "/p/acme/T-1/NOTES.md", &roots()).detail, "NOTES.md");
        assert_eq!(tool_line("Read", "/etc/hosts", &roots()).detail, "/etc/hosts");
        assert_eq!(tool_line("Read", "/p/acme/T-1/backend", &roots()).detail, "/p/acme/T-1/backend");

        let bash = tool_line("Bash", "php artisan test /p/acme/T-1/backend", &roots());
        assert_eq!((bash.verb.as_str(), bash.detail.as_str(), bash.repo.as_str()), ("Run", "php artisan test /p/acme/T-1/backend", ""));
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
        assert_eq!(sound_for_turn(&on, long, false, false), Some(Sound::Done));
        assert_eq!(sound_for_turn(&on, short, false, false), None);
        assert_eq!(sound_for_turn(&on, short, true, false), Some(Sound::Question));
        assert_eq!(sound_for_turn(&on, long, true, true), None);
        assert_eq!(sound_for_turn(&off, long, true, false), None);
        // question sound off: a long turn with a denial still says it is done
        let done_only = ClaudeSettings { sound_done: true, sound_question: false, ..Default::default() };
        assert_eq!(sound_for_turn(&done_only, long, true, false), Some(Sound::Done));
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
        assert_eq!(permission_label("odd"), "odd");
    }
}
