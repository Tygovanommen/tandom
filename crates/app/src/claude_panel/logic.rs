//! The parts of the Claude panel that need no window: titles, tool rows, pasted paths, when to
//! play a sound. Kept free of GPUI so they can be unit tested.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tandom_core::api::{
    is_command_name, local_moment, AgentEntry, ClaudeSettings, LocalMoment, ModelChoice, PastSession, Provider, RateWindow, SlashCommand, Sound,
    default_claude_model,
};

/// The tab title of a session nothing was sent in yet.
pub const NEW_SESSION_TITLE: &str = "New session";

/// Longest session title, in characters (including the "…" of a cut one).
pub const TITLE_CHARS: usize = 40;

/// Longest [`full_title`], in characters.
pub const FULL_TITLE_CHARS: usize = 300;

/// A turn shorter than this ends without a sound: the user is still looking at it.
pub const QUIET_TURN: Duration = Duration::from_secs(3);

/// The session title for a first prompt: one line, at most [`TITLE_CHARS`] characters.
/// An empty prompt (only attachments) gives the name of the first attachment.
pub fn title_from_prompt(prompt: &str, first_attachment: Option<&str>) -> String {
    cut_title(prompt_line(prompt, first_attachment), TITLE_CHARS)
}

/// The same with room to read it (a tooltip): at most [`FULL_TITLE_CHARS`] characters. `None`
/// when [`title_from_prompt`] already has all of it.
pub fn full_title(prompt: &str, first_attachment: Option<&str>) -> Option<String> {
    let line = prompt_line(prompt, first_attachment);
    (line.chars().count() > TITLE_CHARS).then(|| cut_title(line, FULL_TITLE_CHARS))
}

fn prompt_line(prompt: &str, first_attachment: Option<&str>) -> String {
    let words: Vec<&str> = prompt.split_whitespace().collect();
    if words.is_empty() { first_attachment.unwrap_or(NEW_SESSION_TITLE).to_string() } else { words.join(" ") }
}

fn cut_title(line: String, most: usize) -> String {
    if line.chars().count() <= most {
        return line;
    }
    let mut cut: String = line.chars().take(most - 1).collect();
    cut.truncate(cut.trim_end().len());
    cut.push('…');
    cut
}

/// A sent prompt longer than this many lines, or [`PROMPT_PREVIEW_CHARS`] characters, is folded
/// in the conversation to a preview with a "Show more" toggle, so a long paste does not push the
/// rest of the talk off the screen.
pub const PROMPT_PREVIEW_LINES: usize = 10;
/// The character cap of a folded prompt's preview (see [`PROMPT_PREVIEW_LINES`]).
pub const PROMPT_PREVIEW_CHARS: usize = 700;

/// Whether a sent prompt is long enough to fold behind a "Show more" toggle.
pub fn prompt_is_long(text: &str) -> bool {
    text.lines().count() > PROMPT_PREVIEW_LINES || text.chars().count() > PROMPT_PREVIEW_CHARS
}

/// The preview of a folded prompt: its first [`PROMPT_PREVIEW_LINES`] lines, capped at
/// [`PROMPT_PREVIEW_CHARS`] characters, with a trailing "…". The text comes back unchanged when it
/// is not long (see [`prompt_is_long`]).
pub fn prompt_preview(text: &str) -> String {
    if !prompt_is_long(text) {
        return text.to_string();
    }
    let mut preview = String::new();
    for line in text.lines().take(PROMPT_PREVIEW_LINES) {
        if !preview.is_empty() {
            preview.push('\n');
        }
        preview.push_str(line);
    }
    if preview.chars().count() > PROMPT_PREVIEW_CHARS {
        preview = preview.chars().take(PROMPT_PREVIEW_CHARS).collect();
    }
    preview.truncate(preview.trim_end().len());
    preview.push('…');
    preview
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
    /// The file's full path, when the tool named an absolute one.
    pub path: Option<PathBuf>,
    /// The lines the call adds and removes, when it edits or writes a file (see
    /// `ClaudeEvent::ToolUse`); `None` for the rest.
    pub lines: Option<(u32, u32)>,
}

impl ToolLine {
    /// The picture this row's tool read or wrote, when it is one: clicking the row shows it.
    pub fn image(&self) -> Option<&Path> {
        self.path.as_deref().filter(|path| is_image(path))
    }

    /// The file this row's tool read or changed, when it is not a picture: clicking the row
    /// opens it in the editor.
    pub fn file(&self) -> Option<&Path> {
        self.path.as_deref().filter(|path| self.is_file && !is_image(path))
    }
}

/// Writes an attached picture that only lives in memory (pasted) to a file the viewer can read:
/// `<temp>/tandom-attachments/<hash>-<name>`, the same file for the same picture. Blocks (disk).
pub fn attachment_file(media_type: &str, data: &[u8], name: &str) -> Result<PathBuf, String> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    data.hash(&mut hasher);
    let extension = media_type.rsplit('/').next().unwrap_or("png");
    let stem: String = Path::new(name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
        .chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect();
    let dir = attachments_dir();
    let path = dir.join(format!("{:016x}-{}.{extension}", hasher.finish(), if stem.is_empty() { "image" } else { &stem }));
    if path.is_file() {
        return Ok(path);
    }
    std::fs::write(&path, data).map_err(|e| format!("Could not show the picture: {e}"))?;
    Ok(path)
}

/// Where attachments that only live in memory are written (pasted pictures, to show them; what
/// the browser and the terminal captured, for the agent to read): `<temp>/tandom-attachments`.
/// Every session may read it without asking (`--add-dir`), so it is made when it is not there.
pub fn attachments_dir() -> PathBuf {
    let dir = std::env::temp_dir().join("tandom-attachments");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Writes captured text (terminal output, a page's console) to a file the agent can read:
/// `<temp>/tandom-attachments/<hash>/<name>`, the same file for the same text. The hash is a
/// folder, so that the file (and its tab, when the user opens it) has a name that reads.
/// Blocks (disk).
pub fn text_attachment_file(name: &str, text: &str) -> Result<PathBuf, String> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    let safe: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '-' }).collect();
    let dir = attachments_dir().join(format!("{:016x}", hasher.finish()));
    let path = dir.join(if safe.is_empty() { "text.txt" } else { &safe });
    if path.is_file() {
        return Ok(path);
    }
    std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&path, text)).map_err(|e| format!("{name} could not be attached: {e}"))?;
    Ok(path)
}

/// `name`, or with " (2)", " (3)", ... before its extension when an attachment in the input is
/// called that already (the same page or terminal captured again, after something changed).
pub fn unique_attachment_name<'a>(name: &str, taken: impl Iterator<Item = &'a str> + Clone) -> String {
    let free = |candidate: &str| !taken.clone().any(|taken| taken == candidate);
    if free(name) {
        return name.to_string();
    }
    let (stem, extension) = match name.rfind('.').filter(|dot| *dot > 0) {
        Some(dot) => name.split_at(dot),
        None => (name, ""),
    };
    (2..).map(|n| format!("{stem} ({n}){extension}")).find(|candidate| free(candidate)).unwrap_or_else(|| name.to_string())
}

/// How a turn left a file, in the Changes card under its answer (the Commit view's words).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Modified,
    New,
    Deleted,
}

impl Change {
    pub fn word(self) -> &'static str {
        match self {
            Change::Modified => "modified",
            Change::New => "new",
            Change::Deleted => "deleted",
        }
    }
}

/// A file a turn changed: its full path, where it shows (relative to its repo) and how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    pub path: PathBuf,
    /// Relative to its repo, as in the tool rows.
    pub detail: String,
    /// The repo's label; empty outside the repos.
    pub repo: String,
    pub change: Change,
    /// The lines the turn's calls added to it and removed from it, all of them together.
    pub added: u32,
    pub removed: u32,
}

/// The files the calls in `lines` changed, each once, in the order they were first changed. Pass
/// only the calls that succeeded. A file made and then edited stays new; one deleted at the end
/// is deleted; one deleted and made again is modified.
pub fn changed_files<'a>(lines: impl IntoIterator<Item = &'a ToolLine>) -> Vec<ChangedFile> {
    let mut files: Vec<ChangedFile> = Vec::new();
    for line in lines {
        let Some(path) = line.path.as_ref() else {
            continue;
        };
        let change = match (line.kind, line.verb.as_str()) {
            (_, "Delete") => Change::Deleted,
            (ToolKind::Edit, _) => Change::Modified,
            (ToolKind::Create, _) => Change::New,
            (ToolKind::Other, _) => continue,
        };
        let (added, removed) = line.lines.unwrap_or_default();
        match files.iter_mut().find(|file| &file.path == path) {
            Some(file) => {
                file.change = match (file.change, change) {
                    (Change::New, Change::Modified) => Change::New,
                    (Change::Deleted, Change::New | Change::Modified) => Change::Modified,
                    (_, later) => later,
                };
                file.added += added;
                file.removed += removed;
            }
            None => files.push(ChangedFile { path: path.clone(), detail: line.detail.clone(), repo: line.repo.clone(), change, added, removed }),
        }
    }
    files
}

/// The lines all of `files` gained and lost: the Changes card's "+12 −3".
pub fn line_totals(files: &[ChangedFile]) -> (u32, u32) {
    files.iter().fold((0, 0), |(added, removed), file| (added + file.added, removed + file.removed))
}

/// What a call that waits for permission wants: "Claude wants to run a command in backend".
/// `place`: see [`place_of`].
pub fn permission_title(provider: &str, tool: &str, line: &ToolLine, place: Option<&str>) -> String {
    let what = match tool {
        "Bash" => "run a command".to_string(),
        "Edit" | "MultiEdit" | "NotebookEdit" => "edit a file".to_string(),
        "Write" => "write a file".to_string(),
        "Read" => "read a file".to_string(),
        "WebFetch" => "read a web page".to_string(),
        "WebSearch" => "search the web".to_string(),
        "" => "go on".to_string(),
        "mcp__tandom__terminal_run" => "run a command".to_string(),
        "mcp__tandom__terminal_input" => "answer a command".to_string(),
        "mcp__tandom__terminal_stop" => "stop a command".to_string(),
        "mcp__tandom__workspace_open" => "open a workspace".to_string(),
        "mcp__tandom__workspace_close" => "close a workspace".to_string(),
        "mcp__tandom__worktree_create" => "create a worktree".to_string(),
        "mcp__tandom__worktree_finish" => "finish a worktree".to_string(),
        other => format!("use {other}"),
    };
    match place.or(Some(line.repo.as_str()).filter(|repo| !repo.is_empty())) {
        None => format!("{provider} wants to {what}"),
        Some(place) => format!("{provider} wants to {what} in {place}"),
    }
}

/// Where a call of one of Tandom's own tools acts, when it names that: "acme/LOGIN-42", or the
/// workspace of a new worktree. The user must see it before they allow it (Chats can reach any).
pub fn place_of(tool: &str, input: &serde_json::Value) -> Option<String> {
    let tool = tool.strip_prefix("mcp__tandom__")?;
    let given = |name: &str| input.get(name).and_then(serde_json::Value::as_str).map(str::trim).filter(|text| !text.is_empty());
    let last = |path: &str, parts: usize| {
        let names: Vec<String> = Path::new(path).iter().map(|part| part.to_string_lossy().into_owned()).filter(|part| part != "/").collect();
        names[names.len().saturating_sub(parts)..].join("/")
    };
    match tool {
        // these are about what the row names
        "workspace_list" | "workspace_open" | "workspace_close" => None,
        "worktree_create" | "worktree_open" | "worktree_finish" => given("workspace").map(|workspace| last(workspace, 1)),
        _ => given("worktree").map(|worktree| last(worktree, 2)),
    }
}

/// The name of a tool there are no words for: "mcp__tandom__browser_open" as "Browser open".
fn tool_words(name: &str) -> String {
    let Some((_, tool)) = name.strip_prefix("mcp__").and_then(|rest| rest.split_once("__")) else {
        return name.to_string();
    };
    let words = tool.replace(['_', '-'], " ");
    let mut letters = words.chars();
    letters.next().map(|first| first.to_uppercase().chain(letters).collect()).unwrap_or_default()
}

/// The title of the Changes card: "3 files changed in 2 repos".
pub fn changes_title(files: &[ChangedFile]) -> String {
    let count = if files.len() == 1 { "1 file changed".to_string() } else { format!("{} files changed", files.len()) };
    let mut repos: Vec<&str> = files.iter().map(|file| file.repo.as_str()).filter(|repo| !repo.is_empty()).collect();
    repos.sort_unstable();
    repos.dedup();
    if repos.len() > 1 { format!("{count} in {} repos", repos.len()) } else { count }
}

/// The same title in a narrow panel, beside Undo and Review: "3 files changed", and "3 files"
/// once the card says that they were undone.
pub fn short_changes_title(files: &[ChangedFile], undone: bool) -> String {
    let count = if files.len() == 1 { "1 file".to_string() } else { format!("{} files", files.len()) };
    if undone { count } else { format!("{count} changed") }
}

/// "backend", "backend and frontend", "api, web and docs": the repos a session can edit.
pub fn repo_list(names: &[String]) -> String {
    match names {
        [] => "all of its repos".to_string(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// A file the image viewer can show, by its extension.
pub fn is_image(path: &Path) -> bool {
    let extension = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    matches!(extension.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg")
}

/// The file a link in Claude's answer points at, with its 1-based line: `file:///abs/a.rs`,
/// `/abs/a.rs`, or a path relative to one of `roots` (as for [`tool_line`]: the repos first,
/// then the ticket folder), each optionally followed by `:12`, `:12:5` or `#L12`. `None` when
/// it names no existing file (it then opens as before, through the system).
pub fn link_file(url: &str, roots: &[(PathBuf, String)]) -> Option<(PathBuf, Option<usize>)> {
    let text = url.strip_prefix("file://").unwrap_or(url);
    if text.is_empty() || text.contains("://") || text.starts_with("mailto:") {
        return None;
    }
    let text = text.replace("%20", " ");
    let (text, line) = split_line(&text);
    let path = Path::new(text);
    let candidates: Vec<PathBuf> =
        if path.is_absolute() { vec![path.to_path_buf()] } else { roots.iter().map(|(dir, _)| dir.join(path)).collect() };
    candidates.into_iter().find(|candidate| candidate.is_file()).map(|found| (found, line))
}

/// `a.rs:12:5` and `a.rs#L12` as the path and line 12; a path without a line as itself.
fn split_line(text: &str) -> (&str, Option<usize>) {
    if let Some((path, rest)) = text.rsplit_once("#L") {
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        return (path, digits.parse().ok());
    }
    let mut path = text;
    let mut numbers = Vec::new();
    for _ in 0..2 {
        match path.rsplit_once(':') {
            Some((rest, n)) if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => {
                numbers.push(n);
                path = rest;
            }
            _ => break,
        }
    }
    // the first number is the line; the one after it (pushed first) the column
    (path, numbers.last().and_then(|n| n.parse().ok()))
}

/// Turns a tool name and its one-line summary into a row. `roots` are the folders paths are
/// shown relative to, with the label for the last column: the repos first, then the ticket
/// folder with an empty label.
pub fn tool_line(name: &str, summary: &str, roots: &[(PathBuf, String)]) -> ToolLine {
    let (kind, verb) = match name {
        "Edit" | "MultiEdit" | "NotebookEdit" => (ToolKind::Edit, "Edit"),
        "Write" => (ToolKind::Create, "Create"),
        "Delete" => (ToolKind::Edit, "Delete"),
        "Bash" => (ToolKind::Other, "Run"),
        "Grep" | "Glob" => (ToolKind::Other, "Search"),
        "Task" | "Agent" => (ToolKind::Other, "Agent"),
        "AskUserQuestion" => (ToolKind::Other, "Ask"),
        "mcp__tandom__terminal_run" => (ToolKind::Other, "Run in terminal"),
        "mcp__tandom__terminal_input" => (ToolKind::Other, "Type in terminal"),
        "mcp__tandom__terminal_stop" => (ToolKind::Other, "Stop terminal"),
        "mcp__tandom__files_list" => (ToolKind::Other, "Look in files"),
        "mcp__tandom__files_reveal" => (ToolKind::Other, "Show in files"),
        "mcp__tandom__editor_open" => (ToolKind::Other, "Show file"),
        "mcp__tandom__diff_open" => (ToolKind::Other, "Show changes"),
        "mcp__tandom__workspace_list" => (ToolKind::Other, "List workspaces"),
        "mcp__tandom__workspace_open" => (ToolKind::Other, "Open workspace"),
        "mcp__tandom__workspace_close" => (ToolKind::Other, "Close workspace"),
        "mcp__tandom__worktree_open" => (ToolKind::Other, "Show worktree"),
        "mcp__tandom__worktree_create" => (ToolKind::Other, "Create worktree"),
        "mcp__tandom__worktree_finish" => (ToolKind::Other, "Finish worktree"),
        "" => (ToolKind::Other, "Tool"),
        other => (ToolKind::Other, other),
    };
    let verb = if verb == name { tool_words(name) } else { verb.to_string() };
    let has_path = matches!(name, "Read" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit" | "Delete");
    let (detail, repo) =
        if has_path { relative_to_roots(summary, roots) } else { (summary.to_string(), String::new()) };
    let path = Some(PathBuf::from(summary.trim())).filter(|path| has_path && path.is_absolute());
    ToolLine { kind, verb, detail, repo, is_file: has_path && !summary.trim().is_empty(), path, lines: None }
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
pub fn sound_for_turn(
    settings: &ClaudeSettings,
    took: Duration,
    attention: bool,
    stopped: bool,
    watched: bool,
) -> Option<Sound> {
    if stopped {
        return None;
    }
    if attention && settings.sound_question {
        return Some(Sound::Question);
    }
    let worth_it = attention || !watched || took > QUIET_TURN;
    (settings.sound_done && worth_it).then_some(Sound::Done)
}

/// A row of the history popover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryRow {
    Heading(&'static str),
    /// The index of the session in the list.
    Past(usize),
}

impl HistoryRow {
    pub fn past(&self) -> Option<usize> {
        match self {
            HistoryRow::Past(ix) => Some(*ix),
            HistoryRow::Heading(_) => None,
        }
    }
}

/// The sessions (newest first) that have every word of `query` in their prompts, under the day
/// they were last used.
pub fn history_rows(sessions: &[PastSession], query: &str, now_unix: u64) -> Vec<HistoryRow> {
    let query = query.to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    let today = local_moment(now_unix).day;
    let mut rows = Vec::new();
    let mut under = None;
    for (ix, past) in sessions.iter().enumerate() {
        if !words.iter().all(|word| past.search_text.contains(word)) {
            continue;
        }
        let heading = history_day(today, local_moment(past.modified_unix).day);
        if under != Some(heading) {
            under = Some(heading);
            rows.push(HistoryRow::Heading(heading));
        }
        rows.push(HistoryRow::Past(ix));
    }
    rows
}

/// What "Clear history" asks. `to_trash`: whether the sessions of an agent go to the Trash; else
/// they are deleted for good.
pub fn clear_history_text(past: &[PastSession], chat: bool, to_trash: impl Fn(Provider) -> bool) -> String {
    let what = |count: usize| match (count, chat) {
        (1, true) => "1 chat".to_string(),
        (1, false) => "1 earlier session of this worktree".to_string(),
        (_, true) => format!("{count} chats"),
        (_, false) => format!("{count} earlier sessions of this worktree"),
    };
    let lost: Vec<&PastSession> = past.iter().filter(|past| !to_trash(past.provider)).collect();
    let mut agents: Vec<&str> = Vec::new();
    for past in &lost {
        if !agents.contains(&past.provider.cli_name()) {
            agents.push(past.provider.cli_name());
        }
    }
    let first = match lost.len() {
        0 => format!("Move {} to the Trash?", what(past.len())),
        count if count == past.len() => format!("Delete {}? This can not be undone.", what(count)),
        count => format!("Clear {}? {count} of them, from {}, can not be undone; the rest goes to the Trash.", what(past.len()), agents.join(" and ")),
    };
    let also = match past.len() {
        1 => "It also goes from the agent's own list, so it can not be resumed in a terminal either.",
        _ => "They also go from the agent's own list, so they can not be resumed in a terminal either.",
    };
    format!("{first} {also} What is open stays.")
}

/// What to say when not everything could be taken out of the history.
pub fn not_forgotten_text(done: &tandom_core::forget::Forgotten) -> Option<String> {
    let in_use = match done.in_use {
        0 => None,
        1 => Some("1 session is still running somewhere else, so it was kept.".to_string()),
        count => Some(format!("{count} sessions are still running somewhere else, so they were kept.")),
    };
    // (a full disk fails for each file)
    let more = done.errors.len().saturating_sub(3);
    let lines: Vec<String> = in_use.into_iter().chain(done.errors.iter().take(3).cloned()).chain((more > 0).then(|| format!("And {more} more."))).collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn history_day(today: i64, day: i64) -> &'static str {
    match today - day {
        ..=0 => "Today",
        1 => "Yesterday",
        2..=6 => "Last 7 days",
        _ => "Older",
    }
}

/// When a session was last used, next to the heading that says the day: "now", "12 min", "09:22",
/// "Mon 14:05", "3 Dec", "3 Dec 2025".
pub fn history_when(now_unix: u64, then_unix: u64) -> String {
    match now_unix.saturating_sub(then_unix) {
        0..=59 => "now".to_string(),
        seconds @ 60..=3599 => format!("{} min", seconds / 60),
        _ => moment_label(local_moment(now_unix), local_moment(then_unix)),
    }
}

/// The days of the week from 1 January 1970, a Thursday.
const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];

fn moment_label(now: LocalMoment, then: LocalMoment) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let clock = format!("{:02}:{:02}", then.hour, then.minute);
    let month = MONTHS[(then.month as usize).clamp(1, 12) - 1];
    match now.day - then.day {
        ..=1 => clock,
        2..=6 => format!("{} {clock}", DAYS[then.day.rem_euclid(7) as usize]),
        _ if now.year == then.year => format!("{} {month}", then.date),
        _ => format!("{} {month} {}", then.date, then.year),
    }
}

/// The verb of a call that still runs: "Editing" for "Edit".
pub fn doing(verb: &str) -> &str {
    match verb {
        "Read" => "Reading",
        "Edit" => "Editing",
        "Create" => "Creating",
        "Run" => "Running",
        "Run in terminal" => "Starting in terminal",
        "Stop terminal" => "Stopping terminal",
        "Search" | "Find" => "Searching",
        "Agent" => "Subagent:",
        other => other,
    }
}

/// "5 min ago", "3 h ago", "2 days ago" for the resume starter and the usage limits.
pub fn ago(now_unix: u64, then_unix: u64) -> String {
    let seconds = now_unix.saturating_sub(then_unix);
    let plural = |n: u64, unit: &str| {
        if n == 1 {
            format!("1 {unit} ago")
        } else {
            format!("{n} {unit}s ago")
        }
    };
    match seconds {
        0..=59 => "just now".to_string(),
        60..=3599 => format!("{} min ago", seconds / 60),
        3600..=86_399 => format!("{} h ago", seconds / 3600),
        _ => plural(seconds / 86_400, "day"),
    }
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

/// The label of the model button: `chosen` is the session's model, `resolved` the model id the
/// CLI last reported, `models` the provider's picker list. A Claude session always runs on a
/// concrete model: with none chosen it is the CLI's default ([`default_claude_model`]). The others keep
/// a "Default", named once the CLI reports what it stands for.
pub fn picker_label(
    provider: Provider,
    models: &[ModelChoice],
    chosen: Option<&str>,
    resolved: Option<&str>,
) -> PickerLabel {
    let chosen = match (chosen, provider) {
        (None, Provider::Claude) => Some(default_claude_model()),
        (chosen, _) => chosen.map(String::from),
    };
    match chosen.as_deref() {
        Some(id) => {
            let listed = models.iter().find(|choice| choice.id.as_deref() == Some(id));
            let main = listed.map(|choice| choice.label.clone()).unwrap_or_else(|| friendly_model(id));
            PickerLabel { main, detail: None, hint: "Model for this session".to_string() }
        }
        None => {
            let resolved = resolved.map(str::trim).filter(|id| !id.is_empty());
            PickerLabel {
                main: "Default".to_string(),
                detail: resolved.map(friendly_model),
                hint: match resolved {
                    Some(id) => format!("{}'s default model, currently {id}", provider.cli_name()),
                    None => format!("{}'s own default model", provider.cli_name()),
                },
            }
        }
    }
}

/// What the shell is told when the CLI of `provider` says it is not signed in.
pub fn login_reason(provider: Provider) -> String {
    format!("{} is not logged in. {}", provider.cli_name(), provider.sign_in_hint())
}

/// Whether an error text of the CLI means that it is not signed in (or its key is refused), so
/// that the agent cannot go on without the user.
pub fn login_needed(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "not logged in",
        "needs an api key",
        "api key not valid",
        "/login",
        "codex login",
        "invalid api key",
        "authentication_failed",
        "authentication_error",
        "oauth token",
    ]
    .iter()
    .any(|sign| message.contains(sign))
}

/// The one line the shell is told when tools were denied: "Claude was not allowed to use Bash".
pub fn denied_reason(provider: Provider, tools: &[String]) -> String {
    let name = provider.name();
    match tools {
        [] => format!("{name} was not allowed to use a tool"),
        [one] => format!("{name} was not allowed to use {one}"),
        [first @ .., last] => format!("{name} was not allowed to use {} and {last}", first.join(", ")),
    }
}

/// How long a turn took, in whole seconds (rounded), for `TurnFinished`.
pub fn turn_seconds(took: Duration) -> u64 {
    (took.as_millis() as u64 + 500) / 1000
}

/// Every provider's permission modes. The same id means the same mode with each.
fn all_permission_modes() -> impl Iterator<Item = tandom_core::api::PermissionChoice> {
    Provider::ALL.into_iter().flat_map(tandom_core::api::permission_modes_for)
}

/// The label of a permission mode of any provider; an unknown one is shown as it is.
pub fn permission_label(id: &str) -> String {
    all_permission_modes()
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
    all_permission_modes().find(|choice| choice.id == id).map(|choice| choice.hint).unwrap_or("")
}

/// The permission mode a `provider` session runs with: its own choice when that is one of the
/// provider's modes, else the provider's default in the settings.
pub fn session_permission_mode(provider: Provider, own: Option<&str>, settings: &ClaudeSettings) -> String {
    own.map(str::trim)
        .filter(|mode| provider.knows_permission_mode(mode))
        .map(String::from)
        .unwrap_or_else(|| settings.permission_mode_for(provider))
}

/// What a family of Claude models is for, in the model picker; empty for one we do not know.
pub fn model_hint(family: &str) -> &'static str {
    match family {
        "Fable" => "For the hardest work",
        "Opus" => "For complex work",
        "Sonnet" => "Faster, for everyday work",
        "Haiku" => "Quickest answers",
        _ => "",
    }
}

/// The label of an effort level in the pickers ("Default" for none); an unknown one is shown as
/// it is.
pub fn effort_label(id: Option<&str>) -> String {
    tandom_core::api::claude_efforts()
        .into_iter()
        .find(|choice| choice.id.as_deref() == id)
        .map(|choice| choice.label)
        .unwrap_or_else(|| id.unwrap_or("Default").to_string())
}

/// The effort line of the model button's tooltip.
pub fn effort_hint(provider: Provider, id: Option<&str>) -> String {
    match id {
        None => format!("Effort for this session: {}'s default", provider.cli_name()),
        Some(_) => format!("Effort for this session: {}", effort_label(id)),
    }
}

/// What the permissions button of the input box says: short, so that three pickers fit.
pub fn permission_short(id: &str) -> String {
    match id {
        "acceptEdits" => "Edits".to_string(),
        "plan" => "Plan".to_string(),
        "workspace-write" => "Workspace".to_string(),
        other => permission_label(other),
    }
}

/// A token count, short: "840", "22.6k", "380k", "1M", "1.3M".
pub fn compact_tokens(tokens: u64) -> String {
    fn trim(value: f64, unit: &str) -> String {
        let text = if value < 99.95 { format!("{value:.1}") } else { format!("{value:.0}") };
        format!("{}{unit}", text.strip_suffix(".0").unwrap_or(&text))
    }
    match tokens {
        0..=999 => tokens.to_string(),
        1_000..=999_499 => trim(tokens as f64 / 1_000., "k"),
        _ => trim(tokens as f64 / 1_000_000., "M"),
    }
}

/// A duration as a clock, rounded down to the second: "0:07", "1:05", "1:02:09".
pub fn clock(took: Duration) -> String {
    let secs = took.as_secs();
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// What tokens a turn or a run of calls cost: "923.3k in / 1.1k out"; `None` when nothing
/// was reported.
pub fn tokens_line(input: u64, output: u64) -> Option<String> {
    (input > 0 || output > 0).then(|| format!("{} in / {} out", compact_tokens(input), compact_tokens(output)))
}

/// The context window of `model` among the ones the CLI reported (full model id to tokens).
/// The ids are compared without bracketed tags ("claude-opus-5-5[1m]" is "claude-opus-5-5"),
/// and when several match the largest window counts.
pub fn context_window(model: Option<&str>, windows: &[(String, u64)]) -> Option<u64> {
    let bare = |id: &str| id.split('[').next().unwrap_or(id).trim().to_string();
    let model = bare(model?);
    windows.iter().filter(|(id, _)| bare(id) == model).map(|(_, tokens)| *tokens).max()
}

/// How much of a whole `part` is, 0.0 to 1.0; `None` without a whole.
pub fn fraction(part: u64, whole: Option<u64>) -> Option<f64> {
    whole.filter(|w| *w > 0).map(|w| (part as f64 / w as f64).clamp(0., 1.))
}

/// A fraction as a whole percentage, "0%" to "100%". Anything above zero shows as at least 1%.
pub fn percent(fraction: f64) -> String {
    let value = (fraction.clamp(0., 1.) * 100.).round() as u64;
    format!("{}%", if value == 0 && fraction > 0. { 1 } else { value })
}

/// What is left of a limit of which `used` is used; adds up to 100% with [`percent`].
pub fn percent_left(used: f64) -> String {
    let used: u64 = percent(used).trim_end_matches('%').parse().unwrap_or(0);
    format!("{}%", 100 - used)
}

/// How worrying a filled fraction is: the meters turn amber, then red.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Normal,
    Warning,
    Critical,
}

pub fn level(fraction: f64) -> Level {
    if fraction >= 0.95 {
        Level::Critical
    } else if fraction >= 0.8 {
        Level::Warning
    } else {
        Level::Normal
    }
}

/// How worrying a used fraction of a usage limit is: orange from 75%, red from 90%, going by the
/// percentage that is shown.
pub fn limit_level(used: f64) -> Level {
    match (used * 100.).round() {
        percent if percent >= 90. => Level::Critical,
        percent if percent >= 75. => Level::Warning,
        _ => Level::Normal,
    }
}

/// From which percentage of a usage limit the user is warned that it is almost reached.
const LIMIT_WARNING: f64 = 95.;
/// Below this percentage a limit has started over, whatever its reset time said.
const LIMIT_STARTED_OVER: f64 = 50.;

/// The limits in `windows` to warn about now: 95% used or more, but not all of it (the
/// conversation itself says that a limit was hit). `warned` has the limits that were warned about, by
/// [`RateWindow::kind`], with when they start over (0 when unknown); each is warned about once
/// until then. Goes by the percentage that is shown.
pub fn limits_to_warn(windows: &[RateWindow], warned: &mut std::collections::BTreeMap<String, u64>, now_unix: u64) -> Vec<RateWindow> {
    let mut warn = Vec::new();
    for window in windows {
        let Some(percent) = window.utilization.map(|used| (used * 100.).round()) else {
            continue;
        };
        // what was heard before the limit started over says nothing about now
        if window.resets_at.is_some_and(|at| at <= now_unix) {
            continue;
        }
        if warned.get(&window.kind).is_some_and(|&at| percent < LIMIT_STARTED_OVER || (at > 0 && at <= now_unix)) {
            warned.remove(&window.kind);
        }
        if percent < LIMIT_WARNING || warned.contains_key(&window.kind) {
            continue;
        }
        warned.insert(window.kind.clone(), window.resets_at.unwrap_or(0));
        if percent < 100. {
            warn.push(window.clone());
        }
    }
    warn
}

/// The title and text of the warning about `limits` ([`limits_to_warn`]) of the agent `name`;
/// `None` without any.
pub fn limit_warning(name: &str, limits: &[RateWindow], now_unix: u64) -> Option<(String, String)> {
    let at = |limit: &RateWindow| format!("{} at {}", limit_label(&limit.kind), percent(limit.utilization.unwrap_or_default()));
    let resets = |limit: &RateWindow| limit.resets_at.map(|at| resets_in(now_unix, at));
    match limits {
        [] => None,
        [limit] => Some((format!("{name}: {}", at(limit)), capitalized(&resets(limit).unwrap_or_else(|| "almost reached".to_string())))),
        _ => {
            let lines: Vec<String> = limits
                .iter()
                .map(|limit| match resets(limit) {
                    Some(resets) => format!("{}, {resets}", at(limit)),
                    None => at(limit),
                })
                .collect();
            Some((format!("{name}: limits almost reached"), lines.join(" · ")))
        }
    }
}

const LIMIT_NAMES: [(&str, &str); 3] = [("five_hour", "5-hour limit"), ("seven_day", "Weekly limit"), ("month", "Monthly limit")];

/// The name of a usage limit as the CLI names it (`five_hour`, `seven_day`, `seven_day_opus`).
pub fn limit_label(kind: &str) -> String {
    for (known, label) in LIMIT_NAMES {
        match kind.strip_prefix(known) {
            Some("") => return label.to_string(),
            Some(rest) if rest.starts_with('_') => return format!("{label} ({})", capitalized(&rest[1..])),
            _ => {}
        }
    }
    capitalized(&kind.replace('_', " "))
}

/// The circle a usage limit is in: 0 the outer one, for hours; 1 the inner one, for a week or a
/// month. `None` for what is not a window of time.
pub fn limit_ring(kind: &str) -> Option<usize> {
    if kind.starts_with("five_hour") || kind.ends_with("-hour limit") {
        Some(0)
    } else if kind.starts_with("seven_day") || kind.starts_with("month") || kind.ends_with("-day limit") {
        Some(1)
    } else {
        None
    }
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// When a usage limit starts over, from now: "resets in 2 h 15 min", "resets in 3 days".
pub fn resets_in(now_unix: u64, at_unix: u64) -> String {
    let seconds = at_unix.saturating_sub(now_unix);
    let minutes = seconds.div_ceil(60);
    match minutes {
        0 => "resets now".to_string(),
        1..=59 => format!("resets in {minutes} min"),
        60..=1439 => match minutes % 60 {
            0 => format!("resets in {} h", minutes / 60),
            rest => format!("resets in {} h {rest} min", minutes / 60),
        },
        _ => {
            let hours = minutes / 60;
            let days = hours / 24;
            let day = if days == 1 { "1 day".to_string() } else { format!("{days} days") };
            match hours % 24 {
                0 => format!("resets in {day}"),
                rest => format!("resets in {day} {rest} h"),
            }
        }
    }
}

/// [`resets_in`] with the time on the user's clock: "resets in 2 h 15 min (18:30)", "resets in 3
/// days 4 h (Fri 09:00)".
pub fn resets_line(now_unix: u64, at_unix: u64) -> String {
    let line = resets_in(now_unix, at_unix);
    if at_unix <= now_unix {
        return line;
    }
    format!("{line} ({})", coming_label(local_moment(now_unix), local_moment(at_unix)))
}

/// When a usage limit starts over, on the user's clock: "18:30", "Fri 09:00".
pub fn reset_clock(now_unix: u64, at_unix: u64) -> String {
    coming_label(local_moment(now_unix), local_moment(at_unix))
}

/// The limit a turn failed on, going by the CLI's `message` ("You've hit your 5-hour limit ·
/// resets 12:30am (Europe/Amsterdam)", v2.1.357), with when it starts over. `None` for another
/// error, or when no window still to come fits: then there is no moment to wait for.
pub fn limit_hit(message: &str, windows: &[RateWindow], now_unix: u64) -> Option<(String, u64)> {
    let message = message.to_ascii_lowercase().replace('\u{2019}', "'");
    if !message.contains("you've hit your") || !message.contains("limit") {
        return None;
    }
    let coming = |window: &&RateWindow| window.resets_at.is_some_and(|at| at > now_unix);
    let named = |window: &&RateWindow| match window.kind.as_str() {
        "five_hour" => message.contains("5-hour"),
        "seven_day" => message.contains("weekly"),
        other => other.strip_prefix("seven_day_").is_some_and(|model| message.contains(model)),
    };
    // the week of one model goes before the week of all: "weekly" can be in both messages
    let window = windows
        .iter()
        .filter(named)
        .max_by_key(|window| window.kind.len())
        .or_else(|| windows.iter().filter(coming).filter(|window| window.status.as_deref() == Some("rejected")).max_by_key(|window| window.resets_at))
        .filter(coming)?;
    Some((limit_label(&window.kind), window.resets_at?))
}

/// A moment still to come: "18:30" today, "Fri 09:00" on another day.
fn coming_label(now: LocalMoment, at: LocalMoment) -> String {
    let clock = format!("{:02}:{:02}", at.hour, at.minute);
    if at.day == now.day { clock } else { format!("{} {clock}", DAYS[at.day.rem_euclid(7) as usize]) }
}

/// What the popup above the input completes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionKind {
    /// A file of the ticket, after an `@`.
    File,
    /// A skill or command, after a `/` that starts the prompt.
    Command,
}

/// The word at the cursor that the popup completes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trigger {
    pub kind: CompletionKind,
    /// Where its `@` or `/` is in the text, as a byte offset.
    pub start: usize,
    /// What was typed after it, up to the cursor.
    pub query: String,
}

/// What is being completed in `text` with the cursor at byte `cursor`: the word that ends at the
/// cursor, when it starts with an `@` (a file; the `@` must start a word, so an e-mail address
/// is none) or is a `/` word at the very start of the prompt (a command; only when `commands`,
/// and not a path like `/usr/bin`). `None` when the cursor is not at such a word.
pub fn completion_trigger(text: &str, cursor: usize, commands: bool) -> Option<Trigger> {
    let before = text.get(..cursor)?;
    let start = before.rfind(char::is_whitespace).map_or(0, |at| at + before[at..].chars().next().map_or(1, char::len_utf8));
    let word = &before[start..];
    if let Some(query) = word.strip_prefix('@') {
        return (!query.starts_with('"')).then(|| Trigger { kind: CompletionKind::File, start, query: query.to_string() });
    }
    let query = word.strip_prefix('/').filter(|query| commands && start == 0 && !query.contains('/'))?;
    Some(Trigger { kind: CompletionKind::Command, start, query: query.to_string() })
}

/// `file` as a prompt names it: relative to the ticket folder (the agent's working directory)
/// with `/` separators, or in full when it is somewhere else (a main clone attached to the
/// ticket).
pub fn mention_path(file: &Path, ticket_dir: &Path) -> String {
    match file.strip_prefix(ticket_dir) {
        Ok(rel) => rel.components().map(|part| part.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/"),
        Err(_) => file.to_string_lossy().into_owned(),
    }
}

/// What picking a file puts in the prompt: `@path` and a space to type on after; in quotes
/// when the path has a space, as the CLI writes it.
pub fn mention_text(path: &str) -> String {
    if path.contains(char::is_whitespace) {
        format!("@\"{path}\" ")
    } else {
        format!("@{path} ")
    }
}

/// Commands of the CLI that are not offered: the panel has its own control for what they do (a
/// new session, the model and effort pickers), and the CLI would change it behind the panel's
/// back; or they only do something in a terminal, or for Anthropic's own servers.
const HIDDEN_COMMANDS: &[&str] = &[
    "clear", "resume", "model", "effort", "doctor", "color", "focus", "reload-plugins", "heapdump", "workflow-launch-exec",
];

/// A command the panel carries out itself instead of sending it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelCommand {
    /// `/clear`: the tab starts over.
    Clear,
    /// `/resume`: the list of earlier sessions.
    Resume,
}

impl PanelCommand {
    /// The one called `name`, for a row of [`matching_commands`].
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "clear" => Some(PanelCommand::Clear),
            "resume" => Some(PanelCommand::Resume),
            _ => None,
        }
    }

    fn entries() -> [SlashCommand; 2] {
        let entry = |name: &str, description: &str, aliases: &[&str]| SlashCommand {
            name: name.to_string(),
            description: description.to_string(),
            hint: String::new(),
            aliases: aliases.iter().map(|alias| alias.to_string()).collect(),
        };
        [
            entry("clear", "Start a new session in this tab", &["new", "reset"]),
            entry("resume", "Open an earlier session", &["continue", "history"]),
        ]
    }
}

/// The commands to offer for what was typed after the `/`. `listed` are those the CLI describes
/// (in its order: the project's and the user's own first, its built-ins last), `reported` the
/// names a running session gave, which has those of MCP servers too, `found` what is on disk,
/// known before the CLI answered and with what was added since. The panel's own come last.
/// With an empty `query` all of them; else those whose name starts with it or that go by exactly
/// that name too (`/review` is `/code-review`), then those with a part (after a `:` or `-`) or another name that does, then those that contain it.
pub fn matching_commands(
    listed: &[SlashCommand],
    reported: Option<&[String]>,
    found: &[SlashCommand],
    query: &str,
) -> Vec<SlashCommand> {
    let mut all: Vec<SlashCommand> = listed.to_vec();
    for name in reported.unwrap_or_default() {
        if !all.iter().any(|known| &known.name == name) {
            all.push(SlashCommand { name: name.clone(), ..Default::default() });
        }
    }
    for command in found {
        match all.iter_mut().find(|known| known.name == command.name) {
            Some(known) if known.description.is_empty() => known.description = command.description.clone(),
            Some(_) => {}
            None => all.push(command.clone()),
        }
    }
    let gone = |c: &SlashCommand| c.description.starts_with("(removed)") || c.description.starts_with("Renamed to ");
    all.retain(|c| is_command_name(&c.name) && !c.name.starts_with("__") && !HIDDEN_COMMANDS.contains(&c.name.as_str()) && !gone(c));
    all.extend(PanelCommand::entries());

    let query = query.to_lowercase();
    let rank = |command: &SlashCommand| {
        let name = command.name.to_lowercase();
        if name.starts_with(&query) || command.aliases.iter().any(|alias| alias.to_lowercase() == query) {
            Some(0)
        } else if name.split([':', '-', '_']).any(|part| part.starts_with(&query))
            || command.aliases.iter().any(|alias| alias.to_lowercase().starts_with(&query))
        {
            Some(1)
        } else {
            name.contains(&query).then_some(2)
        }
    };
    let mut ranked: Vec<(u8, SlashCommand)> = all.into_iter().filter_map(|c| rank(&c).map(|rank| (rank, c))).collect();
    // a stable sort: within a rank the order above stays
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.into_iter().map(|(_, c)| c).collect()
}

/// The helpers an `@` can name: the user's `own` (from their files, so a new one is there at once)
/// before those the CLI lists, without the ones that are `off` in this workspace.
pub fn offered_agents(own: Vec<AgentEntry>, listed: &[AgentEntry], off: &[String]) -> Vec<AgentEntry> {
    let others: Vec<AgentEntry> = listed.iter().filter(|agent| !own.iter().any(|own| own.name == agent.name)).cloned().collect();
    own.into_iter().chain(others).filter(|agent| !off.contains(&agent.name)).collect()
}

/// The subagents to offer for what was typed after an `@`: all of them when nothing was, else
/// those whose name starts with it, with or without the `agent-` that a prompt names them by.
pub fn matching_agents(agents: &[AgentEntry], query: &str) -> Vec<AgentEntry> {
    let query = query.to_lowercase();
    let matches = |agent: &&AgentEntry| {
        let name = agent.name.to_lowercase();
        name.starts_with(&query) || format!("agent-{name}").starts_with(&query)
    };
    agents.iter().filter(matches).cloned().collect()
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use tandom_core::api::{claude_models, ClaudeSettings, LocalMoment, ModelChoice, PastSession, Provider, Sound};

    use super::{
        history_day, history_rows, history_when, moment_label, HistoryRow, link_file, split_line, ago, denied_reason, effort_hint, effort_label, friendly_model, login_needed,
        pasted_paths, permission_hint, permission_label, permission_short, picker_label, session_permission_mode,
        sound_for_turn, tab_strip_scroll_fix, full_title, title_from_prompt, tool_line, turn_seconds, ToolKind, clock, tokens_line,
        prompt_is_long, prompt_preview, PROMPT_PREVIEW_CHARS, PROMPT_PREVIEW_LINES,
    };
    use super::{coming_label, compact_tokens, context_window, fraction, level, limit_hit, limit_label, limit_level, limit_ring, limit_warning, limits_to_warn, percent, percent_left, resets_in, resets_line, Level, RateWindow};
    use super::{attachment_file, attachments_dir, text_attachment_file, unique_attachment_name, changed_files, changes_title, short_changes_title, line_totals, repo_list, Change, ToolLine};
    use super::{completion_trigger, matching_agents, matching_commands, offered_agents, PanelCommand, mention_path, mention_text, CompletionKind, Trigger};
    use tandom_core::api::{AgentEntry, SlashCommand};

    /// Chats can reach any project: the card says which one a call is for.
    #[test]
    fn a_tandom_tool_is_asked_about_with_its_place() {
        use super::{permission_title, place_of, tool_line};
        use serde_json::json;
        let title = |tool: &str, input: serde_json::Value| {
            let name = format!("mcp__tandom__{tool}");
            permission_title("Claude", &name, &tool_line(&name, "", &[]), place_of(&name, &input).as_deref())
        };
        assert_eq!(title("terminal_run", json!({ "worktree": "/p/acme/LOGIN-42" })), "Claude wants to run a command in acme/LOGIN-42");
        assert_eq!(title("worktree_create", json!({ "name": "SHOP-7", "workspace": "acme" })), "Claude wants to create a worktree in acme");
        assert_eq!(title("workspace_open", json!({ "workspace": "acme" })), "Claude wants to open a workspace");
        assert_eq!(title("terminal_run", json!({})), "Claude wants to run a command");
        assert_eq!(place_of("mcp__other__run", &json!({ "worktree": "/p/acme/main" })), None);
        assert_eq!(tool_line("mcp__tandom__browser_open", "", &[]).verb, "Browser open");
        assert_eq!(tool_line("WebSearch", "", &[]).verb, "WebSearch");
    }

    #[test]
    fn an_at_word_or_a_leading_slash_word_at_the_cursor_is_completed() {
        let file = |start, query: &str| Some(Trigger { kind: CompletionKind::File, start, query: query.into() });
        let command = |query: &str| Some(Trigger { kind: CompletionKind::Command, start: 0, query: query.into() });
        assert_eq!(completion_trigger("@", 1, true), file(0, ""));
        assert_eq!(completion_trigger("look at @src/Us", 15, true), file(8, "src/Us"));
        // only up to the cursor, and the word must end there
        assert_eq!(completion_trigger("look at @src/Us and more", 12, true), file(8, "src"));
        assert_eq!(completion_trigger("look at @src/Us and", 19, true), None);
        assert_eq!(completion_trigger("line one\n@ré", 13, true), file(9, "ré"));
        // an address is not a file, nor is a path already in quotes
        assert_eq!(completion_trigger("mail tygo@example.com", 21, true), None);
        assert_eq!(completion_trigger("@\"my fi", 4, true), None);

        assert_eq!(completion_trigger("/", 1, true), command(""));
        assert_eq!(completion_trigger("/code-rev", 9, true), command("code-rev"));
        assert_eq!(completion_trigger("/clock:cl", 9, true), command("clock:cl"));
        // not for Codex, not past the name, not in the middle of a prompt, not a path
        assert_eq!(completion_trigger("/code-rev", 9, false), None);
        assert_eq!(completion_trigger("/review the api", 15, true), None);
        assert_eq!(completion_trigger("run /review", 11, true), None);
        assert_eq!(completion_trigger(" /review", 8, true), None);
        assert_eq!(completion_trigger("/usr/bin", 8, true), None);
        // a cursor that is not on a character boundary, or past the end
        assert_eq!(completion_trigger("@ré", 3, true), None);
        assert_eq!(completion_trigger("@a", 9, true), None);
        assert_eq!(completion_trigger("", 0, true), None);
    }

    #[test]
    fn a_picked_file_is_named_from_the_ticket_folder() {
        let ticket = Path::new("/p/acme/LOGIN-42");
        assert_eq!(mention_path(Path::new("/p/acme/LOGIN-42/backend/app/User.php"), ticket), "backend/app/User.php");
        assert_eq!(mention_path(Path::new("/p/acme/main/backend/app/User.php"), ticket), "/p/acme/main/backend/app/User.php");
        assert_eq!(mention_text("backend/app/User.php"), "@backend/app/User.php ");
        assert_eq!(mention_text("docs/My notes.md"), "@\"docs/My notes.md\" ");
    }

    #[test]
    fn commands_are_the_listed_ones_then_the_rest_best_match_first() {
        let command = |name: &str, description: &str| SlashCommand { name: name.into(), description: description.into(), ..Default::default() };
        let found = [command("deploy", "Ship it"), command("review-api", "Check the routes"), command("two words", "")];
        let names = |list: Vec<SlashCommand>| list.into_iter().map(|c| c.name).collect::<Vec<_>>();
        // before the CLI said anything: what is on disk, and the panel's own
        assert_eq!(names(matching_commands(&[], None, &found, "")), ["deploy", "review-api", "clear", "resume"]);

        let review = SlashCommand { aliases: vec!["pr".into()], hint: "[low|high]".into(), ..command("code-review", "Review the diff") };
        let listed = [
            command("review-api", ""), command("clock:clock", "Time"), review.clone(), command("clear", "The CLI's"), command("model", "x"),
            command("compact", "Free up context"), command("__remote", "x"), command("agents", "(removed) x"), command("extra", "Renamed to /y"),
        ];
        let reported = ["code-review", "mcp__docs__ask"].map(String::from);
        let matching = |query: &str| matching_commands(&listed, Some(&reported), &found, query);
        let all = matching("");
        assert_eq!(all[0], found[1]);
        assert_eq!(all[2], review);
        // `/clear` is the panel's own; no `/model`, internal or removed names; the MCP prompt only
        // a session knows and `deploy`, which was added since, come after the listed ones
        assert_eq!(names(all), ["review-api", "clock:clock", "code-review", "compact", "mcp__docs__ask", "deploy", "clear", "resume"]);
        // a name that starts with it, then a part or another name that does, then one that contains it
        assert_eq!(names(matching("c")), ["clock:clock", "code-review", "compact", "clear", "resume", "mcp__docs__ask"]);
        assert_eq!(names(matching("RE")), ["review-api", "resume", "code-review", "clear"]);
        assert_eq!(names(matching("pr")), ["code-review"]);
        assert_eq!(names(matching("new")), ["clear"]);
        // another name typed in full counts as the name itself
        let listed = [command("design:pr-text", ""), review.clone()];
        assert_eq!(names(matching_commands(&listed, None, &[], "pr")), ["code-review", "design:pr-text"]);
        assert_eq!(names(matching("pi")), ["review-api"]);
        assert!(matching("zzz").is_empty());
        assert_eq!(PanelCommand::named("clear"), Some(PanelCommand::Clear));
        assert_eq!(PanelCommand::named("compact"), None);
    }

    #[test]
    fn subagents_are_offered_by_name() {
        let agents = ["Explore", "Plan", "design:critic"].map(|name| AgentEntry { name: name.into(), description: String::new() });
        let names = |query: &str| matching_agents(&agents, query).into_iter().map(|agent| agent.name).collect::<Vec<_>>();
        assert_eq!(names(""), ["Explore", "Plan", "design:critic"]);
        assert_eq!(names("p"), ["Plan"]);
        assert_eq!(names("pla"), ["Plan"]);
        assert_eq!(names("agent-ex"), ["Explore"]);
        assert_eq!(names("age"), ["Explore", "Plan", "design:critic"]);
        assert!(names("src/plan").is_empty());
    }

    #[test]
    fn the_users_own_helpers_come_first_and_those_that_are_off_not_at_all() {
        let entries = |names: &[&str]| names.iter().map(|name| AgentEntry { name: name.to_string(), description: String::new() }).collect::<Vec<_>>();
        let offered = offered_agents(entries(&["security", "tester"]), &entries(&["Explore", "security", "tester"]), &["security".to_string()]);
        assert_eq!(offered, entries(&["tester", "Explore"]));
    }

    #[test]
    fn a_turn_lists_each_changed_file_once() {
        let roots = vec![(PathBuf::from("/t/backend"), "backend".to_string()), (PathBuf::from("/t/frontend"), "frontend".to_string())];
        let counted = |name: &str, path: &str, lines: (u32, u32)| ToolLine { lines: Some(lines), ..tool_line(name, path, &roots) };
        let lines = [
            tool_line("Read", "/t/backend/routes/api.php", &roots),
            counted("Edit", "/t/backend/app/Login.php", (2, 1)),
            counted("Write", "/t/frontend/pages/login.vue", (10, 0)),
            counted("Edit", "/t/frontend/pages/login.vue", (1, 1)),
            counted("Edit", "/t/backend/app/Login.php", (3, 0)),
            tool_line("Bash", "php artisan test", &roots),
            tool_line("Delete", "/t/backend/old.php", &roots),
        ];
        let files = changed_files(&lines);
        let got: Vec<(&str, &str, Change)> = files.iter().map(|f| (f.detail.as_str(), f.repo.as_str(), f.change)).collect();
        assert_eq!(
            got,
            vec![
                ("app/Login.php", "backend", Change::Modified),
                ("pages/login.vue", "frontend", Change::New),
                ("old.php", "backend", Change::Deleted),
            ]
        );
        let counts: Vec<(u32, u32)> = files.iter().map(|f| (f.added, f.removed)).collect();
        assert_eq!(counts, vec![(5, 1), (11, 1), (0, 0)]);
        assert_eq!(line_totals(&files), (16, 2));
        assert_eq!(changes_title(&files), "3 files changed in 2 repos");
        assert_eq!(changes_title(&files[..1]), "1 file changed");
        assert_eq!(short_changes_title(&files, false), "3 files changed");
        assert_eq!(short_changes_title(&files[..1], true), "1 file");
        // deleted and written again: it was there before, so it is modified
        let again = [tool_line("Delete", "/t/backend/a.php", &roots), tool_line("Write", "/t/backend/a.php", &roots)];
        assert_eq!(changed_files(&again)[0].change, Change::Modified);
        // a path the tool gave relative (no full path) can not be opened, so it is left out
        assert!(changed_files(&[tool_line("Edit", "relative.php", &roots)]).is_empty());
    }

    #[test]
    fn repos_read_as_a_list() {
        assert_eq!(repo_list(&[]), "all of its repos");
        assert_eq!(repo_list(&["backend".into()]), "backend");
        assert_eq!(repo_list(&["backend".into(), "frontend".into()]), "backend and frontend");
        assert_eq!(repo_list(&["api".into(), "web".into(), "docs".into()]), "api, web and docs");
    }

    #[test]
    fn token_counts_are_short() {
        assert_eq!(compact_tokens(0), "0");
        assert_eq!(compact_tokens(840), "840");
        assert_eq!(compact_tokens(1_000), "1k");
        assert_eq!(compact_tokens(22_613), "22.6k");
        assert_eq!(compact_tokens(99_960), "100k");
        assert_eq!(compact_tokens(380_400), "380k");
        assert_eq!(compact_tokens(999_499), "999k");
        assert_eq!(compact_tokens(999_500), "1M");
        assert_eq!(compact_tokens(1_000_000), "1M");
        assert_eq!(compact_tokens(1_260_000), "1.3M");
    }

    #[test]
    fn context_window_matches_the_model_without_tags() {
        let windows = vec![("claude-haiku-5-5".to_string(), 200_000), ("claude-opus-5-5[1m]".to_string(), 1_000_000)];
        assert_eq!(context_window(Some("claude-haiku-5-5"), &windows), Some(200_000));
        assert_eq!(context_window(Some("claude-opus-5-5"), &windows), Some(1_000_000));
        assert_eq!(context_window(Some("claude-opus-5-5[1m]"), &windows), Some(1_000_000));
        assert_eq!(context_window(Some("claude-sonnet-5-5"), &windows), None);
        assert_eq!(context_window(None, &windows), None);
    }

    #[test]
    fn fractions_and_percentages() {
        assert_eq!(fraction(250, Some(1_000)), Some(0.25));
        assert_eq!(fraction(2_000, Some(1_000)), Some(1.0));
        assert_eq!(fraction(5, Some(0)), None);
        assert_eq!(fraction(5, None), None);
        assert_eq!(percent(0.0), "0%");
        assert_eq!(percent(0.001), "1%");
        assert_eq!(percent(0.384), "38%");
        assert_eq!(percent(1.7), "100%");
        assert_eq!(percent_left(0.0), "100%");
        assert_eq!(percent_left(0.001), "99%");
        assert_eq!(percent_left(0.384), "62%");
        assert_eq!(percent_left(1.7), "0%");
        assert_eq!(level(0.5), Level::Normal);
        assert_eq!(level(0.8), Level::Warning);
        assert_eq!(level(0.95), Level::Critical);
    }

    #[test]
    fn limit_names() {
        assert_eq!(limit_label("five_hour"), "5-hour limit");
        assert_eq!(limit_label("seven_day"), "Weekly limit");
        assert_eq!(limit_label("seven_day_opus"), "Weekly limit (Opus)");
        assert_eq!(limit_label("overage"), "Overage");
        assert_eq!(limit_label("month_premium requests"), "Monthly limit (Premium requests)");
        assert_eq!(limit_label("five_hour_Claude and GPT"), "5-hour limit (Claude and GPT)");
        assert_eq!(limit_label("2-day limit"), "2-day limit");
        assert_eq!(["five_hour_Gemini", "3-hour limit", "seven_day_opus", "month", "2-day limit"].map(limit_ring), [Some(0), Some(0), Some(1), Some(1), Some(1)]);
        assert_eq!(limit_ring("overage"), None);
    }

    #[test]
    fn warns_once_when_a_limit_is_almost_reached() {
        let window = |kind: &str, used, resets_at| RateWindow { kind: kind.into(), utilization: Some(used), resets_at, status: None };
        let mut warned = std::collections::BTreeMap::new();
        let mut warn = |windows: &[RateWindow], now| limits_to_warn(windows, &mut warned, now).len();
        assert_eq!(warn(&[window("five_hour", 0.944, Some(500))], 100), 0);
        assert_eq!(warn(&[window("five_hour", 0.95, Some(500))], 100), 1);
        // once, also when the reset time moves a little
        assert_eq!(warn(&[window("five_hour", 0.97, Some(503))], 110), 0);
        // old news after the reset, then the next window
        assert_eq!(warn(&[window("five_hour", 0.97, Some(500))], 500), 0);
        assert_eq!(warn(&[window("five_hour", 0.96, Some(900))], 510), 1);
        // started over early
        assert_eq!(warn(&[window("five_hour", 0.1, Some(950))], 520), 0);
        assert_eq!(warn(&[window("five_hour", 0.95, Some(950))], 530), 1);
        // straight to the limit: the conversation says so, and no warning after it
        assert_eq!(warn(&[window("seven_day", 1., Some(900))], 540), 0);
        assert_eq!(warn(&[window("seven_day", 0.99, Some(900))], 550), 0);
        // no reset time: again once it was well below
        assert_eq!(warn(&[window("month", 0.95, None)], 560), 1);
        assert_eq!(warn(&[window("month", 0.96, None)], 570), 0);
        assert_eq!(warn(&[window("month", 0.2, None)], 580), 0);
        assert_eq!(warn(&[window("month", 0.95, None)], 590), 1);
    }

    #[test]
    fn limit_warning_text() {
        let window = |kind: &str, used, resets_at| RateWindow { kind: kind.into(), utilization: Some(used), resets_at, status: None };
        let hours = window("five_hour", 0.95, Some(2_400));
        let week = window("seven_day", 0.96, None);
        assert_eq!(limit_warning("Claude", &[], 0), None);
        assert_eq!(limit_warning("Claude", std::slice::from_ref(&hours), 0), Some(("Claude: 5-hour limit at 95%".into(), "Resets in 40 min".into())));
        assert_eq!(limit_warning("Claude", std::slice::from_ref(&week), 0), Some(("Claude: Weekly limit at 96%".into(), "Almost reached".into())));
        assert_eq!(
            limit_warning("Claude", &[hours, week], 0),
            Some(("Claude: limits almost reached".into(), "5-hour limit at 95%, resets in 40 min · Weekly limit at 96%".into()))
        );
    }

    #[test]
    fn limit_colours() {
        assert_eq!([0., 0.5, 0.744].map(limit_level), [Level::Normal; 3]);
        assert_eq!([0.75, 0.8, 0.894].map(limit_level), [Level::Warning; 3]);
        assert_eq!([0.9, 1., 1.4].map(limit_level), [Level::Critical; 3]);
    }

    #[test]
    fn reset_times() {
        assert_eq!(resets_in(1_000, 900), "resets now");
        assert_eq!(resets_in(1_000, 1_000), "resets now");
        assert_eq!(resets_in(0, 1), "resets in 1 min");
        assert_eq!(resets_in(0, 59 * 60), "resets in 59 min");
        assert_eq!(resets_in(0, 3_600), "resets in 1 h");
        assert_eq!(resets_in(0, 2 * 3_600 + 15 * 60), "resets in 2 h 15 min");
        assert_eq!(resets_in(0, 24 * 3_600), "resets in 1 day");
        assert_eq!(resets_in(0, 3 * 86_400 + 4 * 3_600), "resets in 3 days 4 h");
        assert_eq!(resets_line(1_000, 900), "resets now");
        let at = |day, hour| LocalMoment { day, year: 1970, month: 1, date: 1, hour, minute: 5 };
        assert_eq!(coming_label(at(0, 9), at(0, 18)), "18:05");
        assert_eq!(coming_label(at(0, 22), at(1, 1)), "Fri 01:05");
    }

    #[test]
    fn limits_that_stop_a_turn() {
        let window = |kind: &str, resets_at, status: &str| RateWindow {
            kind: kind.into(),
            utilization: Some(1.),
            resets_at,
            status: Some(status.into()),
        };
        let five_hour = "You've hit your 5-hour limit · resets 12:30am (Europe/Amsterdam)";
        let known = [window("five_hour", Some(200), "allowed"), window("seven_day", Some(900), "rejected"), window("seven_day_opus", Some(800), "allowed")];
        // the one the message names, whatever the statuses say
        assert_eq!(limit_hit(five_hour, &known, 100), Some(("5-hour limit".into(), 200)));
        assert_eq!(limit_hit("You\u{2019}ve hit your weekly limit · resets Fri", &known, 100), Some(("Weekly limit".into(), 900)));
        assert_eq!(limit_hit("You've hit your Opus weekly limit", &known, 100), Some(("Weekly limit (Opus)".into(), 800)));
        // a name we do not know: the one that refused
        assert_eq!(limit_hit("You've hit your usage limit", &known, 100), Some(("Weekly limit".into(), 900)));
        // no moment to wait for
        assert_eq!(limit_hit(five_hour, &known, 200), None);
        assert_eq!(limit_hit(five_hour, &[window("five_hour", None, "rejected")], 100), None);
        assert_eq!(limit_hit(five_hour, &[], 100), None);
        // other errors
        assert_eq!(limit_hit("Not logged in · Please run /login", &known, 100), None);
        assert_eq!(limit_hit("Claude stopped: the turn limit was reached", &known, 100), None);
    }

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

        // all of it only when the title is cut
        assert_eq!(full_title("  Add a login\n endpoint ", None), None);
        assert_eq!(full_title(&"é".repeat(40), None), None);
        assert_eq!(
            full_title("Review every API route in the backend\nand list the ones without tests", None).as_deref(),
            Some("Review every API route in the backend and list the ones without tests")
        );
        assert_eq!(full_title(&"é".repeat(400), None).map(|title| title.chars().count()), Some(300));
        assert_eq!(full_title("", Some("a-screenshot-with-a-very-long-name-of-the-login.png")).as_deref(), Some("a-screenshot-with-a-very-long-name-of-the-login.png"));
    }

    #[test]
    fn long_prompts_fold_to_a_preview() {
        // short ones are left alone
        assert!(!prompt_is_long("Add a login endpoint"));
        assert_eq!(prompt_preview("Add a login endpoint"), "Add a login endpoint");

        // many lines: the preview keeps the first PROMPT_PREVIEW_LINES, then "…"
        let many = (0..PROMPT_PREVIEW_LINES + 5).map(|n| format!("line {n}")).collect::<Vec<_>>().join("\n");
        assert!(prompt_is_long(&many));
        let preview = prompt_preview(&many);
        assert_eq!(preview.lines().count(), PROMPT_PREVIEW_LINES);
        assert!(preview.ends_with('…'));
        assert!(preview.starts_with("line 0\nline 1\n"));
        assert!(!preview.contains(&format!("line {}", PROMPT_PREVIEW_LINES)));

        // one very long line: capped at the character budget, cut on a boundary, ellipsis added
        let wall = "é".repeat(PROMPT_PREVIEW_CHARS + 50);
        assert!(prompt_is_long(&wall));
        let preview = prompt_preview(&wall);
        assert_eq!(preview.chars().count(), PROMPT_PREVIEW_CHARS + 1);
        assert!(preview.ends_with('…'));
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
        assert_eq!(
            (bash.verb.as_str(), bash.detail.as_str(), bash.repo.as_str()),
            ("Run", "php artisan test /p/acme/T-1/backend", "")
        );
        assert!(!bash.is_file && !tool_line("Read", " ", &roots()).is_file);
        assert_eq!(tool_line("Grep", "TODO", &roots()).verb, "Search");
        assert_eq!(tool_line("WebFetch", "", &roots()).verb, "WebFetch");
        assert_eq!(tool_line("", "", &roots()).verb, "Tool");
        // Codex deletes files
        let delete = tool_line("Delete", "/p/acme/T-1/backend/old.php", &roots());
        assert_eq!(
            (delete.kind, delete.verb.as_str(), delete.detail.as_str(), delete.is_file),
            (ToolKind::Edit, "Delete", "old.php", true)
        );
    }

    #[test]
    fn rows_of_pictures_can_show_them() {
        let shot = tool_line("Read", "/tmp/shot.PNG", &roots());
        assert_eq!(shot.image(), Some(Path::new("/tmp/shot.PNG")));
        assert_eq!(tool_line("Write", "/p/acme/T-1/backend/logo.svg", &roots()).image(), Some(Path::new("/p/acme/T-1/backend/logo.svg")));
        // not a picture, not a file, or no full path to find it by
        assert_eq!(tool_line("Read", "/p/acme/T-1/NOTES.md", &roots()).image(), None);
        assert_eq!(tool_line("Bash", "open /tmp/shot.png", &roots()).image(), None);
        assert_eq!(tool_line("Read", "shot.png", &roots()).image(), None);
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
        // Claude always shows a concrete model+version; with none chosen it is the default
        let latest = picker_label(Provider::Claude, &claude_models(), None, None);
        assert_eq!((latest.main.as_str(), latest.detail.as_deref()), ("Opus 5.6", None));
        assert_eq!(latest.hint, "Model for this session");

        // a chosen version shows by its family-and-version label; a full id outside the list is
        // shown friendly, an unknown one as it is
        let chosen = picker_label(Provider::Claude, &claude_models(), Some("claude-sonnet-5-5"), None);
        assert_eq!((chosen.main.as_str(), chosen.detail.as_deref()), ("Sonnet 5.5", None));
        assert_eq!(picker_label(Provider::Claude, &claude_models(), Some("claude-fable-5-2"), None).main, "Fable 5.2");
        assert_eq!(picker_label(Provider::Claude, &claude_models(), Some("odd one"), None).main, "odd one");

        // Codex keeps its Default, named only once the CLI reports what it stands for
        let codex = [
            ModelChoice { id: None, label: "Default".into() },
            ModelChoice { id: Some("gpt-6-luna".into()), label: "GPT-6-Luna".into() },
        ];
        let default = picker_label(Provider::Codex, &codex, None, None);
        assert_eq!((default.main.as_str(), default.detail.as_deref(), default.hint.as_str()), ("Default", None, "Codex's own default model"));
        let resolved = picker_label(Provider::Codex, &codex, None, Some("gpt-6-luna"));
        assert_eq!((resolved.main.as_str(), resolved.detail.as_deref()), ("Default", Some("gpt-6-luna")));
        assert_eq!(picker_label(Provider::Codex, &codex, Some("gpt-6-luna"), None).main, "GPT-6-Luna");
        assert_eq!(picker_label(Provider::Codex, &codex, Some("gpt-x"), None).main, "gpt-x");
    }

    #[test]
    fn attention() {
        assert!(login_needed("Not logged in · Please run /login"));
        assert!(login_needed("Invalid API key · Please run /login"));
        assert!(login_needed("API Error: 401 authentication_error"));
        assert!(!login_needed("boom: the fake CLI crashed on purpose"));
        assert!(!login_needed("Overloaded"));
        assert_eq!(denied_reason(Provider::Claude, &["Bash".to_string()]), "Claude was not allowed to use Bash");
        assert_eq!(
            denied_reason(Provider::Claude, &["Bash".to_string(), "Write".to_string(), "WebFetch".to_string()]),
            "Claude was not allowed to use Bash, Write and WebFetch"
        );
        assert_eq!(denied_reason(Provider::Claude, &[]), "Claude was not allowed to use a tool");
        assert_eq!(denied_reason(Provider::Codex, &["Bash".to_string()]), "Codex was not allowed to use Bash");
        assert!(login_needed("Not logged in. Run codex login"));
        assert_eq!(turn_seconds(Duration::from_millis(0)), 0);
        assert_eq!(turn_seconds(Duration::from_millis(1499)), 1);
        assert_eq!(turn_seconds(Duration::from_millis(1500)), 2);
        assert_eq!(turn_seconds(Duration::from_secs(75)), 75);
    }

    #[test]
    fn clocks_and_token_lines() {
        assert_eq!(clock(Duration::from_millis(7_900)), "0:07");
        assert_eq!(clock(Duration::from_secs(65)), "1:05");
        assert_eq!(clock(Duration::from_secs(3_729)), "1:02:09");
        assert_eq!(tokens_line(0, 0), None);
        assert_eq!(tokens_line(923_300, 1_100).as_deref(), Some("923k in / 1.1k out"));
        assert_eq!(tokens_line(22_613, 4).as_deref(), Some("22.6k in / 4 out"));
        assert_eq!(tokens_line(12, 0).as_deref(), Some("12 in / 0 out"));
    }

    #[test]
    fn labels() {
        assert_eq!(ago(1000, 990), "just now");
        assert_eq!(ago(10_000, 10_000 - 300), "5 min ago");
        assert_eq!(ago(100_000, 100_000 - 7200), "2 h ago");
        assert_eq!(ago(1_000_000, 1_000_000 - 86_400), "1 day ago");
        assert_eq!(ago(1_000_000, 1_000_000 - 3 * 86_400), "3 days ago");
        assert_eq!(ago(5, 10), "just now");
        assert_eq!(permission_label("acceptEdits"), "Accept edits");
        assert_eq!(permission_label("bypassPermissions"), "Full access");
        assert_eq!(permission_label("odd"), "odd");
        assert!(permission_hint("bypassPermissions").contains("shell commands"));
        assert_eq!(permission_hint("odd"), "");
        assert_eq!(permission_short("acceptEdits"), "Edits");
        assert_eq!(permission_short("auto"), "Auto");
        assert_eq!(permission_short("bypassPermissions"), "Full access");
        assert_eq!(permission_label("danger-full-access"), "Full access");
        assert_eq!(permission_short("workspace-write"), "Workspace");
        assert!(permission_hint("read-only").contains("changes nothing"));
    }

    #[test]
    fn efforts_and_session_modes() {
        assert_eq!(effort_label(None), "Default");
        assert_eq!(effort_label(Some("xhigh")), "Extra high");
        assert_eq!(effort_label(Some("odd")), "odd");
        assert!(effort_hint(Provider::Claude, None).contains("Claude Code's default"));
        assert!(effort_hint(Provider::Codex, None).contains("Codex's default"));
        assert!(effort_hint(Provider::Claude, Some("low")).ends_with("Low"));

        // a mouse wheel (no dx) and a sideways swipe need nothing; a vertical swipe with a bit
        // of dx is made to scroll by its dy
        assert_eq!(tab_strip_scroll_fix(0., -30.), 0.);
        assert_eq!(tab_strip_scroll_fix(-25., 3.), 0.);
        assert_eq!(tab_strip_scroll_fix(10., 10.), 0.);
        assert_eq!(tab_strip_scroll_fix(0.5, -30.), -30.5);
        assert_eq!(0.5 + tab_strip_scroll_fix(0.5, -30.), -30.);

        let settings = ClaudeSettings { permission_mode: "plan".into(), ..Default::default() };
        assert_eq!(session_permission_mode(Provider::Claude, None, &settings), "plan");
        assert_eq!(session_permission_mode(Provider::Claude, Some(" "), &settings), "plan");
        assert_eq!(
            session_permission_mode(Provider::Claude, Some("bypassPermissions"), &settings),
            "bypassPermissions"
        );
        // another provider's mode is not taken over
        assert_eq!(session_permission_mode(Provider::Claude, Some("read-only"), &settings), "plan");
        assert_eq!(session_permission_mode(Provider::Codex, None, &settings), "workspace-write");
        assert_eq!(session_permission_mode(Provider::Codex, Some("plan"), &settings), "workspace-write");
        assert_eq!(session_permission_mode(Provider::Codex, Some("read-only"), &settings), "read-only");
    }

    #[test]
    fn link_lines() {
        assert_eq!(split_line("src/a.rs"), ("src/a.rs", None));
        assert_eq!(split_line("src/a.rs:12"), ("src/a.rs", Some(12)));
        assert_eq!(split_line("src/a.rs:12:5"), ("src/a.rs", Some(12)));
        assert_eq!(split_line("src/a.rs#L40"), ("src/a.rs", Some(40)));
        assert_eq!(split_line("C:/x"), ("C:/x", None));
    }

    #[test]
    fn links_to_files_of_the_ticket() {
        let dir = std::env::temp_dir().join(format!("tandom-link-file-{}", std::process::id()));
        let repo = dir.join("backend");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/a.rs"), "").unwrap();
        let roots = vec![(repo.clone(), "backend".to_string()), (dir.clone(), String::new())];
        assert_eq!(link_file("src/a.rs:3", &roots), Some((repo.join("src/a.rs"), Some(3))));
        assert_eq!(link_file("backend/src/a.rs", &roots), Some((dir.join("backend/src/a.rs"), None)));
        let absolute = format!("file://{}", repo.join("src/a.rs").display());
        assert_eq!(link_file(&absolute, &roots), Some((repo.join("src/a.rs"), None)));
        assert_eq!(link_file("src/missing.rs", &roots), None);
        assert_eq!(link_file("https://example.com", &roots), None);
        assert_eq!(link_file("mailto:a@b.c", &roots), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn captured_text_gets_one_file() {
        let first = text_attachment_file("Terminal back end.log", "$ npm test\nfailed\n").unwrap();
        assert_eq!(text_attachment_file("Terminal back end.log", "$ npm test\nfailed\n").unwrap(), first);
        assert_ne!(text_attachment_file("Terminal back end.log", "other").unwrap(), first);
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "$ npm test\nfailed\n");
        assert_eq!(first.file_name().unwrap(), "Terminal-back-end.log");
        assert_eq!(first.parent().and_then(Path::parent), Some(attachments_dir().as_path()));
    }

    #[test]
    fn a_second_capture_of_the_same_thing_gets_a_number() {
        let taken = ["localhost:5173.png", "localhost:5173 page.md", "localhost:5173 (2).png", "Makefile"];
        assert_eq!(unique_attachment_name("Terminal backend.log", taken.iter().copied()), "Terminal backend.log");
        assert_eq!(unique_attachment_name("localhost:5173 page.md", taken.iter().copied()), "localhost:5173 page (2).md");
        assert_eq!(unique_attachment_name("localhost:5173.png", taken.iter().copied()), "localhost:5173 (3).png");
        assert_eq!(unique_attachment_name("Makefile", taken.iter().copied()), "Makefile (2)");
    }

    #[test]
    fn a_pasted_picture_gets_one_file() {
        let data = b"\x89PNG not really".to_vec();
        let first = attachment_file("image/png", &data, "pasted 1.png").unwrap();
        assert_eq!(attachment_file("image/png", &data, "pasted 1.png").unwrap(), first);
        assert_eq!(std::fs::read(&first).unwrap(), data);
        let name = first.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.ends_with("-pasted-1.png"), "{name}");
    }

    #[test]
    fn history_times() {
        // Tuesday 22 December 2026, 10:00
        let now = LocalMoment { day: 20_809, year: 2026, month: 12, date: 22, hour: 10, minute: 0 };
        let at = |back: i64, year, month, date| LocalMoment { day: now.day - back, year, month, date, hour: 9, minute: 5 };
        assert_eq!(moment_label(now, at(0, 2026, 12, 22)), "09:05");
        assert_eq!(moment_label(now, at(1, 2026, 12, 21)), "09:05");
        assert_eq!(moment_label(now, at(2, 2026, 12, 20)), "Sun 09:05");
        assert_eq!(moment_label(now, at(6, 2026, 12, 16)), "Wed 09:05");
        assert_eq!(moment_label(now, at(7, 2026, 12, 15)), "15 Dec");
        assert_eq!(moment_label(now, at(365, 2025, 12, 22)), "22 Dec 2025");
        assert_eq!(history_when(1000, 990), "now");
        assert_eq!(history_when(1000, 1010), "now");
        assert_eq!(history_when(10_000, 10_000 - 750), "12 min");
        assert_eq!([0, 1, 2, 6, 7].map(|back| history_day(100, 100 - back)), ["Today", "Yesterday", "Last 7 days", "Last 7 days", "Older"]);
    }

    #[test]
    fn clearing_the_history_says_what_is_lost() {
        let past = |provider: Provider| PastSession {
            provider,
            id: "x".into(),
            title: String::new(),
            full_title: String::new(),
            last_prompt: None,
            search_text: String::new(),
            modified_unix: 0,
        };
        let text = |past: &[PastSession], chat: bool| super::clear_history_text(past, chat, |provider| provider != Provider::Kimi);
        let (claude, kimi) = (past(Provider::Claude), past(Provider::Kimi));
        assert!(text(std::slice::from_ref(&claude), true).starts_with("Move 1 chat to the Trash? It also goes"));
        assert!(text(&[claude.clone(), claude.clone()], false).starts_with("Move 2 earlier sessions of this worktree to the Trash? They also go"));
        assert!(text(&[kimi.clone(), kimi.clone()], true).starts_with("Delete 2 chats? This can not be undone."));
        let mixed = text(&[claude, kimi.clone(), kimi], true);
        assert!(mixed.starts_with(&format!("Clear 3 chats? 2 of them, from {}, can not be undone;", Provider::Kimi.cli_name())), "{mixed}");
    }

    #[test]
    fn what_could_not_be_forgotten() {
        use tandom_core::forget::Forgotten;
        assert_eq!(super::not_forgotten_text(&Forgotten::default()), None);
        let errors = ["a", "b", "c", "d", "e"].map(String::from).to_vec();
        let text = super::not_forgotten_text(&Forgotten { in_use: 2, errors }).unwrap();
        assert_eq!(text, "2 sessions are still running somewhere else, so they were kept.\na\nb\nc\nAnd 2 more.");
    }

    #[test]
    fn history_is_searched_and_grouped() {
        let now = 1_766_086_422;
        let past = |id: &str, text: &str, days: u64| PastSession {
            provider: Provider::Claude,
            id: id.into(),
            title: text.into(),
            full_title: text.into(),
            last_prompt: None,
            search_text: text.to_lowercase(),
            modified_unix: now - days * 86_400,
        };
        let all = [past("a", "Fix the login", 0), past("b", "Run dev", 0), past("c", "Login page\npush it", 30)];
        use HistoryRow::{Heading, Past};
        assert_eq!(history_rows(&all, " ", now), [Heading("Today"), Past(0), Past(1), Heading("Older"), Past(2)]);
        assert_eq!(history_rows(&all, "PUSH login", now), [Heading("Older"), Past(2)]);
        assert!(history_rows(&all, "nothing", now).is_empty());
        assert!(history_rows(&[], "", now).is_empty());
    }
}
