//! Past Claude conversations of a folder, read from Claude Code's own transcript files.
//!
//! # What this relies on (checked 2026-12-17, CLI v2.1.351, read-only)
//!
//! - Verified on the build machine: the CLI keeps a folder per working directory under
//!   `~/.claude/projects/`, named after the directory's absolute path with `/` replaced by `-`
//!   (`/home/claude` is `-home-claude`).
//! - NOT verified (no transcript existed on that machine, and none of this is documented):
//!   that other characters of the path (`.`, `_`, spaces, `\` and `:` on Windows) also become
//!   `-`; that each conversation is `<session id>.jsonl` directly in that folder; that a prompt
//!   is a line `{"type":"user","message":{"role":"user","content": <string or blocks>}}` with
//!   optional `isMeta` / `isSidechain` flags; and that `CLAUDE_CONFIG_DIR` moves `~/.claude`.
//!   These are the long-standing shapes. If any is wrong the list is empty or the titles are
//!   missing; nothing fails.
//!
//! Only reads. Never writes to or deletes from Claude's folders.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_json::Value;

use crate::api::{PastSession, TranscriptItem};

/// Longest title, in characters (including the "…" of a cut one).
pub const TITLE_CHARS: usize = 60;

/// How many lines of a transcript are searched for the first prompt.
const TITLE_SEARCH_LINES: usize = 200;

/// Texts of `user` lines that the CLI wrote itself (commands, their output, reminders).
const NOT_A_PROMPT: &[&str] = &["<command-", "<local-command-", "<system-reminder>", "<bash-", "Caveat: "];

/// Where Claude Code keeps its transcripts: `$CLAUDE_CONFIG_DIR/projects`, else
/// `~/.claude/projects`.
pub fn projects_dir() -> PathBuf {
    let base = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".claude"));
    base.join("projects")
}

/// The name of the transcript folder for working directory `cwd`: the path with everything
/// that is not an ASCII letter or digit replaced by `-`.
pub fn folder_name(cwd: &Path) -> String {
    cwd.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// The conversations stored under `projects_dir` for working directory `cwd`, newest first.
/// See [`crate::api::list_past_sessions`]. A transcript without a prompt in its first
/// 200 lines is left out.
pub fn list_past_sessions_in(projects_dir: &Path, cwd: &Path) -> Vec<PastSession> {
    // The CLI may have recorded the folder by its real path (e.g. /private/var on macOS).
    let mut folders = vec![folder_name(&crate::links::normalize(cwd))];
    if let Ok(real) = std::fs::canonicalize(cwd) {
        let name = folder_name(&real);
        if !folders.contains(&name) {
            folders.push(name);
        }
    }
    let mut out: Vec<PastSession> = Vec::new();
    for folder in folders {
        let Ok(entries) = std::fs::read_dir(projects_dir.join(folder)) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(id) = path.file_stem().map(|s| s.to_string_lossy().into_owned()).filter(|s| !s.is_empty())
            else {
                continue;
            };
            if out.iter().any(|s| s.id == id) {
                continue;
            }
            let Some(title) = first_prompt(&path) else {
                continue;
            };
            let modified_unix = std::fs::metadata(&path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            out.push(PastSession { id, title, modified_unix, provider: crate::api::Provider::Claude });
        }
    }
    out.sort_by(|a, b| b.modified_unix.cmp(&a.modified_unix).then_with(|| a.id.cmp(&b.id)));
    out
}

/// At most this many items of a transcript are loaded (the newest ones).
pub const TRANSCRIPT_ITEMS: usize = 400;

/// Transcripts over this size are not loaded.
const TRANSCRIPT_BYTES: u64 = 30 * 1024 * 1024;

/// The stored conversation `id` of working directory `cwd`, oldest item first; see
/// [`crate::api::load_past_transcript`]. Empty when the file is missing, too large or has a
/// shape this does not know.
pub fn load_transcript_in(projects_dir: &Path, cwd: &Path, id: &str) -> Vec<TranscriptItem> {
    // an id is a file name here: never let it walk out of the folder
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Vec::new();
    }
    let mut folders = vec![folder_name(&crate::links::normalize(cwd))];
    if let Ok(real) = std::fs::canonicalize(cwd) {
        folders.push(folder_name(&real));
    }
    for folder in folders {
        let file = projects_dir.join(folder).join(format!("{id}.jsonl"));
        let small = std::fs::metadata(&file).map(|m| m.is_file() && m.len() <= TRANSCRIPT_BYTES).unwrap_or(false);
        if !small {
            continue;
        }
        let Ok(opened) = std::fs::File::open(&file) else {
            continue;
        };
        let mut items = Vec::new();
        let mut reader = BufReader::new(opened);
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => transcript_items(&String::from_utf8_lossy(&line), &mut items),
            }
        }
        if items.len() > TRANSCRIPT_ITEMS {
            items.drain(..items.len() - TRANSCRIPT_ITEMS);
        }
        return items;
    }
    Vec::new()
}

/// Adds what one transcript line holds to `items`.
fn transcript_items(line: &str, items: &mut Vec<TranscriptItem>) {
    let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
        return;
    };
    let flag = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
    if flag("isSidechain") {
        return;
    }
    let content = value.get("message").and_then(|m| m.get("content"));
    let blocks = content.and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let kind = |block: &Value| block.get("type").and_then(Value::as_str).map(str::to_string);
    match value.get("type").and_then(Value::as_str) {
        Some("user") => {
            for block in blocks.iter().filter(|b| kind(b).as_deref() == Some("tool_result")) {
                let failed = block.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                if let (true, Some(TranscriptItem::Tool { ok, .. })) = (failed, items.last_mut()) {
                    *ok = false;
                }
            }
            if flag("isMeta") {
                return;
            }
            let text = match content {
                Some(Value::String(text)) => text.clone(),
                _ => blocks
                    .iter()
                    .filter(|b| kind(b).as_deref() == Some("text"))
                    .filter_map(|b| b.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n"),
            };
            let text = text.trim();
            if !text.is_empty() && !NOT_A_PROMPT.iter().any(|prefix| text.starts_with(prefix)) {
                items.push(TranscriptItem::User(text.to_string()));
            }
        }
        Some("assistant") => {
            for block in blocks {
                match kind(block).as_deref() {
                    Some("text") => {
                        let text = block.get("text").and_then(Value::as_str).unwrap_or_default().trim();
                        if !text.is_empty() {
                            items.push(TranscriptItem::Assistant(text.to_string()));
                        }
                    }
                    Some("tool_use") => {
                        let name = block.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
                        let summary = crate::claude::tool_summary(&name, block.get("input").unwrap_or(&Value::Null));
                        items.push(TranscriptItem::Tool { name, summary, ok: true });
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

/// The first prompt in a transcript as a title; `None` when the file can not be read or has none.
fn first_prompt(file: &Path) -> Option<String> {
    let mut reader = BufReader::new(std::fs::File::open(file).ok()?);
    let mut line = Vec::new();
    for _ in 0..TITLE_SEARCH_LINES {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return None,
            Ok(_) => {}
        }
        if let Some(title) = prompt_title(&String::from_utf8_lossy(&line)) {
            return Some(title);
        }
    }
    None
}

/// The title for one transcript line, when it is a prompt the user typed.
fn prompt_title(line: &str) -> Option<String> {
    let value: Value = serde_json::from_str(line.trim()).ok()?;
    if value.get("type").and_then(Value::as_str) != Some("user") {
        return None;
    }
    let flag = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
    if flag("isMeta") || flag("isSidechain") {
        return None;
    }
    let content = value.get("message")?.get("content")?;
    let text = match content {
        Value::String(text) => text.as_str(),
        Value::Array(blocks) => blocks
            .iter()
            .find(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .and_then(|b| b.get("text"))
            .and_then(Value::as_str)?,
        _ => return None,
    };
    let text = text.trim();
    if text.is_empty() || NOT_A_PROMPT.iter().any(|prefix| text.starts_with(prefix)) {
        return None;
    }
    // the file list this app appends to a prompt is not part of the title
    let text = match text.find("\n\nAttached files:\n") {
        Some(at) if at > 0 => &text[..at],
        _ => text,
    };
    let title = crate::claude::one_line(text, TITLE_CHARS - 1);
    (!title.is_empty()).then_some(title)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, SystemTime};

    fn user(content_json: &str) -> String {
        format!(r#"{{"type":"user","message":{{"role":"user","content":{content_json}}},"sessionId":"s","uuid":"u"}}"#)
    }

    fn write(dir: &Path, id: &str, lines: &[String], age_secs: u64) {
        let file = dir.join(format!("{id}.jsonl"));
        fs::write(&file, lines.join("\n") + "\n").unwrap();
        let modified = SystemTime::now() - Duration::from_secs(age_secs);
        fs::File::options().write(true).open(&file).unwrap().set_modified(modified).unwrap();
    }

    #[test]
    fn folder_names() {
        assert_eq!(folder_name(Path::new("/home/claude")), "-home-claude");
        assert_eq!(folder_name(Path::new("/Users/t/PhpstormProjects/acme/LOGIN-42")), "-Users-t-PhpstormProjects-acme-LOGIN-42");
        assert_eq!(folder_name(Path::new("/p/my app/v1.2_x")), "-p-my-app-v1-2-x");
    }

    #[test]
    fn lists_sessions_newest_first_with_titles() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("acme/LOGIN-42");
        fs::create_dir_all(&cwd).unwrap();
        let projects = tmp.path().join("claude/projects");
        let dir = projects.join(folder_name(&fs::canonicalize(&cwd).unwrap()));
        fs::create_dir_all(&dir).unwrap();

        let long = "Why does the login form   lose its state\nwhen the page reloads? ".repeat(3);
        write(
            &dir,
            "old",
            &[
                r#"{"type":"summary","summary":"x"}"#.to_string(),
                "not json at all".to_string(),
                r#"{"type":"user","isMeta":true,"message":{"role":"user","content":"Caveat: ignore"}}"#.to_string(),
                user(r#""<command-name>/clear</command-name>""#),
                user(r#"[{"type":"tool_result","tool_use_id":"t","content":"x"}]"#),
                user(&serde_json::to_string(&long).unwrap()),
                user(r#""a later prompt""#),
            ],
            300,
        );
        write(
            &dir,
            "new",
            &[user(r#"[{"type":"image","source":{}},{"type":"text","text":"  Fix the héader 👍\n\nAttached files:\n- /p/a.php"}]"#)],
            10,
        );
        write(&dir, "sidechain", &[r#"{"type":"user","isSidechain":true,"message":{"content":"sub"}}"#.to_string()], 5);
        write(&dir, "no-prompt", &[r#"{"type":"assistant","message":{"content":[]}}"#.to_string()], 5);
        fs::write(dir.join("empty.jsonl"), "").unwrap();
        fs::write(dir.join("binary.jsonl"), [0xff, 0x00, 0xfe, b'\n']).unwrap();
        fs::write(dir.join("notes.txt"), user(r#""not a transcript""#)).unwrap();
        fs::create_dir(dir.join("folder.jsonl")).unwrap();

        let found = list_past_sessions_in(&projects, &cwd);
        assert_eq!(found.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["new", "old"]);
        assert_eq!(found[0].title, "Fix the héader 👍");
        assert_eq!(found[1].title, "Why does the login form lose its state when the page reload…");
        assert_eq!(found[1].title.chars().count(), TITLE_CHARS);
        assert!(found[0].modified_unix > found[1].modified_unix);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        assert!((now - 20..=now).contains(&found[0].modified_unix), "{}", found[0].modified_unix);
    }

    #[test]
    fn loads_a_transcript() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("acme/LOGIN-42");
        fs::create_dir_all(&cwd).unwrap();
        let projects = tmp.path().join("claude/projects");
        let dir = projects.join(folder_name(&fs::canonicalize(&cwd).unwrap()));
        fs::create_dir_all(&dir).unwrap();
        let assistant = |content: &str| format!(r#"{{"type":"assistant","message":{{"role":"assistant","content":{content}}}}}"#);
        write(
            &dir,
            "abc-1",
            &[
                "not json".to_string(),
                user(r#""Add a login endpoint""#),
                r#"{"type":"user","isMeta":true,"message":{"role":"user","content":"Caveat: ignore"}}"#.to_string(),
                assistant(r#"[{"type":"thinking","thinking":"hm"},{"type":"text","text":"I will add it."}]"#),
                assistant(r#"[{"type":"tool_use","id":"t1","name":"Edit","input":{"file_path":"/p/a.php"}}]"#),
                user(r#"[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]"#),
                assistant(r#"[{"type":"tool_use","id":"t2","name":"Bash","input":{"command":"php artisan test"}}]"#),
                user(r#"[{"type":"tool_result","tool_use_id":"t2","is_error":true,"content":"denied"}]"#),
                r#"{"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"sub"}]}}"#.to_string(),
                assistant(r#"[{"type":"text","text":"Done."}]"#),
            ],
            0,
        );
        let tool = |name: &str, summary: &str, ok: bool| TranscriptItem::Tool { name: name.into(), summary: summary.into(), ok };
        assert_eq!(
            load_transcript_in(&projects, &cwd, "abc-1"),
            [
                TranscriptItem::User("Add a login endpoint".into()),
                TranscriptItem::Assistant("I will add it.".into()),
                tool("Edit", "/p/a.php", true),
                tool("Bash", "php artisan test", false),
                TranscriptItem::Assistant("Done.".into()),
            ]
        );
        assert!(load_transcript_in(&projects, &cwd, "missing").is_empty());
        assert!(load_transcript_in(&projects, &cwd, "../abc-1").is_empty());
        assert!(load_transcript_in(&projects, &cwd, "").is_empty());
    }

    #[test]
    fn nothing_stored_gives_an_empty_list() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(list_past_sessions_in(&tmp.path().join("no/projects"), tmp.path()).is_empty());
        assert!(list_past_sessions_in(tmp.path(), &tmp.path().join("gone")).is_empty());
        fs::create_dir(tmp.path().join(folder_name(tmp.path()))).unwrap();
        assert!(list_past_sessions_in(tmp.path(), tmp.path()).is_empty());
        assert!(projects_dir().ends_with("projects"));
    }

    #[test]
    fn a_prompt_past_the_search_window_is_not_found() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(folder_name(&fs::canonicalize(tmp.path()).unwrap()));
        fs::create_dir(&dir).unwrap();
        let mut lines = vec![r#"{"type":"system"}"#.to_string(); TITLE_SEARCH_LINES];
        lines.push(user(r#""late""#));
        write(&dir, "late", &lines, 0);
        lines.remove(0);
        write(&dir, "in-time", &lines, 0);
        let found = list_past_sessions_in(tmp.path(), tmp.path());
        assert_eq!(found.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["in-time"]);
    }
}
