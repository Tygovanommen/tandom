//! A commit message written by Claude or Codex from the changes about to be committed (the
//! "Generate commit message" button of the Commit tool window, like PhpStorm's AI Assistant has).
//!
//! The ticked files of every repo are turned into one text: per repo its branch, the subjects of
//! its last commits (so the message follows the repo's style, for example `feat:` prefixes), a
//! `--stat` overview and the diff, cut off at [`MAX_CONTEXT`] characters. `system_prompt` (the
//! stored [`crate::api::ClaudeSettings::commit_message_instructions`], or [`SYSTEM_PROMPT`] when
//! that is empty) fully replaces the instructions below; it is not appended to them. That text
//! goes to whichever agent is configured, as a one-shot run:
//!
//! ```text
//! claude -p --output-format json --no-session-persistence --tools "" --strict-mcp-config
//!        --model haiku --system-prompt <system_prompt>      (the changes on stdin)
//!
//! codex exec --json --skip-git-repo-check -c approval_policy="never" -s read-only -
//!        (<system_prompt>, blank line, the changes, on stdin)
//! ```
//!
//! No tools and no MCP servers: the model only reads what it is given and cannot touch the
//! checkout. No session is saved, so these runs do not show up in the Claude or Codex panel's
//! history. `--bare` is not used for Claude: it would skip the CLI's own login (the subscription).
//!
//! `--output-format json` prints one object; `result` holds the text and `is_error` tells an
//! error (for example "not logged in") apart from an answer. The CLI's `claude --help`
//! (v2.1.332) lists every flag used here.
//!
//! `codex exec` has no `--system-prompt` equivalent (see the `codex` module docs), so
//! `system_prompt` is prepended to the prompt text instead, and the output is the same JSONL
//! [`crate::codex::Parser`] already knows how to read (its `agent_message` item's text is the
//! message). Not verified against a real `codex` CLI (none was installed where this was written).

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use wait_timeout::ChildExt;

use crate::api::{ClaudeConnection, ClaudeEvent, Provider};
use crate::{claude, env, git};

/// The model that writes the message: fast and cheap, and good enough for a summary.
pub const MODEL: &str = "haiku";

/// How long the CLI may take before it is stopped.
pub const TIMEOUT: Duration = Duration::from_secs(120);

/// The most characters of changes sent; the rest of a long diff is cut off (the `--stat`
/// overview before it still names every file).
pub const MAX_CONTEXT: usize = 60_000;

/// The most characters of one new (untracked) file.
const MAX_NEW_FILE: usize = 6_000;

/// How many earlier commit subjects show the repo's style.
const RECENT_SUBJECTS: &str = "10";

pub const SYSTEM_PROMPT: &str = "You write git commit messages. You get the changes that are about to be committed, \
possibly in several repositories that are committed together with the same message.

Reply with the commit message only: no preamble, no explanation, no quotes, no code fences.

- First line: a summary of at most 72 characters, in the imperative mood (\"Add\", \"Fix\", not \"Added\").
- Follow the style of the repository's recent commits. If they use a prefix such as `feat:`, `fix(scope):` or a \
ticket number, use the same kind of prefix.
- Add a body after one blank line only when the change is not obvious from the summary: say what changed and why, \
wrapped at 72 characters. Do not list the files.
- Describe the change itself, not that a commit is being made.";

/// The ticked files of one repo.
#[derive(Debug, Clone)]
pub struct RepoChanges {
    /// The repo's name, as the Commit tool window shows it.
    pub name: String,
    pub dir: PathBuf,
    /// The ticked paths, relative to `dir` (`FileChange::path`; a folder ends in `/`).
    pub paths: Vec<String>,
}

/// Writes a commit message for `repos` with `provider`'s CLI on the PATH. With `amend` the
/// message is for the last commit with the ticked changes added to it. `system_prompt`: the
/// stored instructions, or empty to use the built-in [`SYSTEM_PROMPT`].
pub fn generate(
    repos: &[RepoChanges],
    amend: bool,
    connection: ClaudeConnection,
    provider: Provider,
    system_prompt: &str,
) -> Result<String, String> {
    let program = match provider {
        Provider::Claude => env::find("claude").ok_or_else(|| claude::NOT_FOUND.to_string())?,
        Provider::Codex => crate::codex::find_program().ok_or_else(|| crate::codex::NOT_FOUND.to_string())?,
    };
    generate_with(&program, &[], repos, amend, connection, provider, system_prompt)
}

/// [`generate`] with the CLI at `program`, started with `pre_args` before the CLI's own
/// arguments (tests run a fake as `sh <script>`).
pub fn generate_with(
    program: &Path,
    pre_args: &[OsString],
    repos: &[RepoChanges],
    amend: bool,
    connection: ClaudeConnection,
    provider: Provider,
    system_prompt: &str,
) -> Result<String, String> {
    let repos: Vec<&RepoChanges> = repos.iter().filter(|r| !r.paths.is_empty()).collect();
    let Some(first) = repos.first() else {
        return Err(if amend { "Tick the files to add to the commit first." } else { "Tick the files to commit first." }.into());
    };
    let prompt = build_prompt(&repos, amend);
    let system_prompt = if system_prompt.trim().is_empty() { SYSTEM_PROMPT } else { system_prompt };
    match provider {
        Provider::Claude => {
            let out = run_cli(program, pre_args, &first.dir, &prompt, connection, system_prompt)?;
            parse_output(&out)
        }
        Provider::Codex => run_codex_cli(program, pre_args, &first.dir, &prompt, system_prompt),
    }
}

/// The changes as the user message.
fn build_prompt(repos: &[&RepoChanges], amend: bool) -> String {
    let mut text = String::new();
    if amend {
        text.push_str("The last commit is being amended: write the new message for that commit with these changes added to it.\n\n");
    }
    if repos.len() > 1 {
        text.push_str(&format!("These {} repositories are committed together with one message.\n\n", repos.len()));
    }
    for repo in repos {
        text.push_str(&repo_context(repo, amend));
        text.push('\n');
    }
    truncate(&mut text, MAX_CONTEXT, "\n[… the rest of the changes is cut off]\n");
    text
}

/// One repo's part of the prompt.
fn repo_context(repo: &RepoChanges, amend: bool) -> String {
    let dir = &repo.dir;
    let has_head = git::run(dir, &["rev-parse", "--verify", "--quiet", "HEAD"]).ok();
    let mut text = format!("# Repository {}\n", repo.name);
    let branch = git::run(dir, &["rev-parse", "--abbrev-ref", "HEAD"]);
    if branch.ok() && !branch.out().is_empty() && branch.out() != "HEAD" {
        text.push_str(&format!("Branch: {}\n", branch.out()));
    }
    if has_head {
        let recent = git::run(dir, &["log", "-n", RECENT_SUBJECTS, "--format=%s"]);
        if recent.ok() && !recent.out().is_empty() {
            text.push_str(&format!("\n## Recent commit subjects\n{}\n", recent.out()));
        }
    }
    if amend && has_head {
        let last = git::run(dir, &["show", "--stat", "--no-color", "--format=%B", "HEAD"]);
        if last.ok() {
            text.push_str(&format!("\n## The commit being amended (message and files)\n{}\n", last.out()));
        }
    }

    // Untracked files (also those inside a ticked untracked folder) have no diff against HEAD.
    let mut untracked_args = vec!["ls-files", "--others", "--exclude-standard", "-z", "--"];
    untracked_args.extend(repo.paths.iter().map(String::as_str));
    let listed = git::run(dir, &untracked_args);
    let untracked: Vec<&str> = if listed.ok() { listed.stdout.split('\0').filter(|p| !p.is_empty()).collect() } else { Vec::new() };
    let tracked: Vec<&str> =
        repo.paths.iter().map(String::as_str).filter(|p| !p.ends_with('/') && !untracked.contains(p)).collect();

    if !tracked.is_empty() {
        // Against HEAD: staged and unstaged changes alike, as the commit takes the files as they
        // are on disk. Without a commit yet, against the empty tree (asked from git: its id
        // differs between SHA-1 and SHA-256 repos; stdin is empty).
        let empty_tree = if has_head { String::new() } else { git::run(dir, &["hash-object", "-t", "tree", "--stdin"]).out() };
        let base = if has_head { "HEAD" } else { empty_tree.as_str() };
        let mut stat_args = vec!["diff", "--no-color", "--no-ext-diff", "--stat", base, "--"];
        stat_args.extend(&tracked);
        let stat = git::run(dir, &stat_args);
        if stat.ok() && !stat.out().is_empty() {
            text.push_str(&format!("\n## Changed files\n{}\n", stat.out()));
        }
        let mut diff_args = vec!["diff", "--no-color", "--no-ext-diff", "--find-renames", base, "--"];
        diff_args.extend(&tracked);
        let diff = git::run(dir, &diff_args);
        if diff.ok() && !diff.out().is_empty() {
            text.push_str(&format!("\n## Diff\n{}\n", diff.out()));
        }
    }
    if !untracked.is_empty() {
        text.push_str("\n## New files\n");
        for path in untracked {
            text.push_str(&format!("\n### {path}\n{}\n", new_file_text(&dir.join(path))));
        }
    }
    text
}

/// The start of a new file, or a note when it is binary or unreadable.
fn new_file_text(path: &Path) -> String {
    let Ok(bytes) = std::fs::read(path) else {
        return "(could not be read)".into();
    };
    if bytes.contains(&0) {
        return format!("(binary file, {} bytes)", bytes.len());
    }
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    truncate(&mut text, MAX_NEW_FILE, "\n[… cut off]");
    text
}

/// Cuts `text` to at most `max` bytes (on a character boundary) and appends `note` when it did.
fn truncate(text: &mut String, max: usize, note: &str) {
    if text.len() <= max {
        return;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push_str(note);
}

/// The CLI's arguments after `pre_args`.
fn cli_args(system_prompt: &str) -> Vec<OsString> {
    [
        "-p",
        "--output-format",
        "json",
        "--no-session-persistence",
        "--tools",
        "",
        "--strict-mcp-config",
        "--model",
        MODEL,
        "--system-prompt",
        system_prompt,
    ]
    .iter()
    .map(OsString::from)
    .collect()
}

/// Runs the CLI in `cwd` with `prompt` on stdin; its stdout on a clean exit.
fn run_cli(
    program: &Path,
    pre_args: &[OsString],
    cwd: &Path,
    prompt: &str,
    connection: ClaudeConnection,
    system_prompt: &str,
) -> Result<String, String> {
    let mut cmd = env::command(program);
    cmd.args(pre_args)
        .args(cli_args(system_prompt))
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in claude::env_to_remove(connection) {
        cmd.env_remove(name);
    }
    let mut child = cmd.spawn().map_err(|e| format!("Could not start Claude: {e}"))?;
    // Written from a thread: a prompt larger than the pipe buffer would otherwise block while
    // the CLI blocks on a full stdout.
    let mut stdin = child.stdin.take().expect("piped stdin");
    let prompt = prompt.to_string();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(prompt.as_bytes());
    });
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let out = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = stdout.read_to_end(&mut b);
        String::from_utf8_lossy(&b).into_owned()
    });
    let err = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = stderr.read_to_end(&mut b);
        String::from_utf8_lossy(&b).into_owned()
    });
    let status = match child.wait_timeout(TIMEOUT) {
        Ok(Some(status)) => status,
        Ok(None) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("Claude took longer than {} seconds; try again.", TIMEOUT.as_secs()));
        }
        Err(e) => return Err(format!("Claude failed: {e}")),
    };
    let _ = writer.join();
    let out = out.join().unwrap_or_default();
    let err = err.join().unwrap_or_default();
    // An error result (not logged in, unknown model, ...) is printed as JSON with a non-zero
    // exit: let `parse_output` read it.
    if status.success() || out.trim_start().starts_with('{') {
        return Ok(out);
    }
    let detail = [err.trim(), out.trim()].into_iter().find(|s| !s.is_empty()).map(str::to_string);
    Err(match detail {
        Some(detail) => format!("Claude failed: {detail}"),
        None => format!("Claude failed ({status})."),
    })
}

/// The message from the CLI's `--output-format json` output.
fn parse_output(out: &str) -> Result<String, String> {
    let value: serde_json::Value =
        serde_json::from_str(out.trim()).map_err(|_| format!("Claude gave an answer this app cannot read: {}", first_line(out)))?;
    let result = value.get("result").and_then(|r| r.as_str()).unwrap_or_default();
    let is_error = value.get("is_error").and_then(|e| e.as_bool()).unwrap_or(false)
        || value.get("subtype").and_then(|s| s.as_str()).is_some_and(|s| s != "success");
    if is_error {
        let reason = if result.trim().is_empty() { "unknown error" } else { result.trim() };
        return Err(format!("Claude failed: {reason}"));
    }
    let message = clean_message(result);
    if message.is_empty() {
        return Err("Claude returned an empty message.".into());
    }
    Ok(message)
}

/// `codex exec`'s arguments: read-only (nothing is ever written), no resume, no `--add-dir`, no
/// MCP servers — this never touches the checkout. The prompt goes on stdin (the trailing `-`).
fn codex_cli_args() -> Vec<OsString> {
    ["exec", "--json", "--skip-git-repo-check", "-c", "approval_policy=\"never\"", "-s", "read-only", "-"]
        .iter()
        .map(OsString::from)
        .collect()
}

/// Runs `codex exec` in `cwd` with `system_prompt` and `prompt` on stdin (joined, since `codex
/// exec` has no separate system-prompt channel), and parses its JSONL output.
fn run_codex_cli(program: &Path, pre_args: &[OsString], cwd: &Path, prompt: &str, system_prompt: &str) -> Result<String, String> {
    let mut cmd = env::command(program);
    cmd.args(pre_args)
        .args(codex_cli_args())
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            crate::codex::NOT_FOUND.to_string()
        } else {
            format!("Could not start Codex: {e}")
        }
    })?;
    // Written from a thread: a prompt larger than the pipe buffer would otherwise block while
    // the CLI blocks on a full stdout.
    let mut stdin = child.stdin.take().expect("piped stdin");
    let full_prompt = format!("{system_prompt}\n\n{prompt}");
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(full_prompt.as_bytes());
    });
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let out = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = stdout.read_to_end(&mut b);
        String::from_utf8_lossy(&b).into_owned()
    });
    let err = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = stderr.read_to_end(&mut b);
        String::from_utf8_lossy(&b).into_owned()
    });
    let status = match child.wait_timeout(TIMEOUT) {
        Ok(Some(status)) => status,
        Ok(None) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("Codex took longer than {} seconds; try again.", TIMEOUT.as_secs()));
        }
        Err(e) => return Err(format!("Codex failed: {e}")),
    };
    let _ = writer.join();
    let out = out.join().unwrap_or_default();
    let err = err.join().unwrap_or_default();
    parse_codex_output(&out, &err, status)
}

/// The message from `codex exec --json`'s JSONL output: the text of its `agent_message` item,
/// read with the same [`crate::codex::Parser`] the Codex panel uses, so the JSON shape is only
/// known in one place.
fn parse_codex_output(out: &str, stderr: &str, status: ExitStatus) -> Result<String, String> {
    let mut parser = crate::codex::Parser::default();
    let mut text = String::new();
    for line in out.lines() {
        for event in parser.line(line) {
            match event {
                ClaudeEvent::Text(t) => {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(&t);
                }
                ClaudeEvent::Error(message) => return Err(format!("Codex failed: {message}")),
                _ => {}
            }
        }
    }
    if !parser.finished {
        let detail = parser.last_error.clone().or_else(|| (!stderr.trim().is_empty()).then(|| stderr.trim().to_string()));
        return Err(match detail {
            Some(detail) => format!("Codex failed: {detail}"),
            None if status.success() => "Codex exited before finishing.".to_string(),
            None => format!("Codex exited unexpectedly ({status})."),
        });
    }
    let message = clean_message(&text);
    if message.is_empty() {
        return Err("Codex returned an empty message.".into());
    }
    Ok(message)
}

/// Takes away what a model sometimes wraps a message in: code fences, surrounding quotes,
/// trailing blanks on lines and blank lines at the start and end.
fn clean_message(text: &str) -> String {
    let mut text = text.trim();
    if text.starts_with("```") {
        let body = text.split_once('\n').map(|(_, rest)| rest).unwrap_or_default();
        text = body.trim_end().strip_suffix("```").unwrap_or(body).trim();
    }
    if text.len() >= 2 && ((text.starts_with('"') && text.ends_with('"')) || (text.starts_with('\'') && text.ends_with('\''))) {
        let inner = &text[1..text.len() - 1];
        if !inner.contains(text.chars().next().unwrap()) {
            text = inner.trim();
        }
    }
    text.lines().map(str::trim_end).collect::<Vec<_>>().join("\n").trim().to_string()
}

fn first_line(text: &str) -> &str {
    text.trim().lines().next().unwrap_or("(nothing)")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn git(dir: &Path, args: &[&str]) -> String {
        let r = git::run(dir, args);
        assert!(r.ok(), "git {args:?}: {}", r.message());
        r.out()
    }

    /// A repo with one commit (`a.txt`, `b.txt`), then `a.txt` changed and `new/c.txt` added.
    fn repo() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let dir = fs::canonicalize(tmp.path()).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["config", "user.name", "t"]);
        git(&dir, &["config", "user.email", "t@t"]);
        fs::write(dir.join("a.txt"), "one\n").unwrap();
        fs::write(dir.join("b.txt"), "b\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "feat: first thing"]);
        fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        fs::write(dir.join("b.txt"), "b changed\n").unwrap();
        fs::create_dir(dir.join("new")).unwrap();
        fs::write(dir.join("new/c.txt"), "brand new\n").unwrap();
        (tmp, dir)
    }

    fn changes(dir: &Path, paths: &[&str]) -> RepoChanges {
        RepoChanges { name: "api".into(), dir: dir.to_path_buf(), paths: paths.iter().map(|p| p.to_string()).collect() }
    }

    #[test]
    fn the_prompt_holds_only_the_ticked_changes() {
        let (_tmp, dir) = repo();
        let repo = changes(&dir, &["a.txt", "new/"]);
        let prompt = build_prompt(&[&repo], false);
        assert!(prompt.contains("# Repository api"));
        assert!(prompt.contains("Branch: main"));
        assert!(prompt.contains("feat: first thing"), "recent subjects show the style");
        assert!(prompt.contains("+two"), "the diff of a ticked file");
        assert!(prompt.contains("### new/c.txt\nbrand new"), "the files of a ticked new folder");
        assert!(!prompt.contains("b changed"), "an unticked file is left out");
        assert!(!prompt.contains("amended"));
    }

    #[test]
    fn amend_adds_the_last_commit() {
        let (_tmp, dir) = repo();
        let prompt = build_prompt(&[&changes(&dir, &["a.txt"])], true);
        assert!(prompt.starts_with("The last commit is being amended"));
        assert!(prompt.contains("## The commit being amended"));
    }

    #[test]
    fn a_repo_without_commits_still_shows_its_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = fs::canonicalize(tmp.path()).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        fs::write(dir.join("x.txt"), "hello\n").unwrap();
        fs::write(dir.join("staged.txt"), "in the index\n").unwrap();
        git(&dir, &["add", "staged.txt"]);
        let prompt = build_prompt(&[&changes(&dir, &["x.txt", "staged.txt"])], false);
        assert!(prompt.contains("### x.txt\nhello"));
        assert!(prompt.contains("+in the index"), "a staged file is diffed against the empty tree");
    }

    #[test]
    fn a_long_prompt_is_cut_off() {
        let (_tmp, dir) = repo();
        fs::write(dir.join("a.txt"), "é".repeat(MAX_CONTEXT)).unwrap();
        let prompt = build_prompt(&[&changes(&dir, &["a.txt"])], false);
        assert!(prompt.len() < MAX_CONTEXT + 100);
        assert!(prompt.ends_with("cut off]\n"));
    }

    #[test]
    fn output_is_parsed() {
        assert_eq!(parse_output(r#"{"type":"result","subtype":"success","is_error":false,"result":"Fix it\n"}"#).unwrap(), "Fix it");
        let err = parse_output(r#"{"type":"result","subtype":"success","is_error":true,"result":"Not logged in"}"#).unwrap_err();
        assert_eq!(err, "Claude failed: Not logged in");
        assert!(parse_output(r#"{"type":"result","subtype":"error_max_turns","is_error":false}"#).is_err());
        assert!(parse_output(r#"{"type":"result","subtype":"success","result":"  "}"#).is_err());
        assert!(parse_output("not json").unwrap_err().contains("not json"));
    }

    #[test]
    fn wrappers_are_taken_off() {
        assert_eq!(clean_message("```\nfeat: add x\n\nBody  \n```"), "feat: add x\n\nBody");
        assert_eq!(clean_message("```text\nfix: y\n```\n"), "fix: y");
        assert_eq!(clean_message("\"Add z\""), "Add z");
        assert_eq!(clean_message("Use \"x\" over \"y\""), "Use \"x\" over \"y\"");
        assert_eq!(clean_message("\n\nAdd z\n\n"), "Add z");
    }

    #[test]
    fn nothing_ticked_is_refused() {
        let err = generate_with(Path::new("/nonexistent"), &[], &[], false, ClaudeConnection::Login, Provider::Claude, "").unwrap_err();
        assert_eq!(err, "Tick the files to commit first.");
    }

    /// A fake CLI that checks its arguments and stdin, then answers like `--output-format json`.
    #[cfg(unix)]
    #[test]
    fn the_cli_gets_the_prompt_on_stdin() {
        let (_tmp, dir) = repo();
        let script_dir = tempfile::tempdir().unwrap();
        let script = script_dir.path().join("fake-claude.sh");
        fs::write(
            &script,
            r#"input=$(cat)
case "$*" in *"--tools  --strict-mcp-config --model haiku"*) ;; *) echo "bad args: $*" >&2; exit 2;; esac
case "$input" in *"+two"*) ;; *) echo "no diff on stdin" >&2; exit 3;; esac
if [ -n "$ANTHROPIC_API_KEY" ]; then echo "key leaked" >&2; exit 4; fi
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"feat: count to two"}'
"#,
        )
        .unwrap();
        let message = generate_with(
            Path::new("/bin/sh"),
            &[script.into()],
            &[changes(&dir, &["a.txt"])],
            false,
            ClaudeConnection::Login,
            Provider::Claude,
            "",
        )
        .unwrap();
        assert_eq!(message, "feat: count to two");
    }

    /// An empty (or blank) `system_prompt` falls back to the built-in default; a non-empty one
    /// fully replaces it (not appended).
    #[cfg(unix)]
    #[test]
    fn a_custom_system_prompt_replaces_the_default() {
        let (_tmp, dir) = repo();
        let script_dir = tempfile::tempdir().unwrap();
        let script = script_dir.path().join("fake-claude.sh");
        fs::write(
            &script,
            r#"cat >/dev/null
case "$*" in *"--system-prompt Always mention llamas."*) ;; *) echo "bad args: $*" >&2; exit 2;; esac
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"feat: llamas"}'
"#,
        )
        .unwrap();
        let message = generate_with(
            Path::new("/bin/sh"),
            &[script.into()],
            &[changes(&dir, &["a.txt"])],
            false,
            ClaudeConnection::Login,
            Provider::Claude,
            "Always mention llamas.",
        )
        .unwrap();
        assert_eq!(message, "feat: llamas");
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_cli_reports_its_error() {
        let (_tmp, dir) = repo();
        let script_dir = tempfile::tempdir().unwrap();
        let script = script_dir.path().join("fake-claude.sh");
        fs::write(&script, "cat >/dev/null; echo 'boom' >&2; exit 1\n").unwrap();
        let err = generate_with(
            Path::new("/bin/sh"),
            &[script.into()],
            &[changes(&dir, &["a.txt"])],
            false,
            ClaudeConnection::Login,
            Provider::Claude,
            "",
        )
        .unwrap_err();
        assert_eq!(err, "Claude failed: boom");
    }

    /// A fake `codex exec`: its JSONL output is read through [`crate::codex::Parser`], the same
    /// way the Codex panel reads it.
    #[cfg(unix)]
    #[test]
    fn codex_provider_runs_codex_exec_and_parses_its_jsonl() {
        let (_tmp, dir) = repo();
        let script_dir = tempfile::tempdir().unwrap();
        let script = script_dir.path().join("fake-codex.sh");
        fs::write(
            &script,
            r#"input=$(cat)
case "$*" in *"-s read-only"*) ;; *) echo "bad args: $*" >&2; exit 2;; esac
case "$input" in *"+two"*) ;; *) echo "no diff on stdin" >&2; exit 3;; esac
printf '%s\n' '{"type":"thread.started","thread_id":"t1"}'
printf '%s\n' '{"type":"item.completed","item":{"id":"i1","type":"agent_message","text":"feat: count to two"}}'
printf '%s\n' '{"type":"turn.completed"}'
"#,
        )
        .unwrap();
        let message = generate_with(
            Path::new("/bin/sh"),
            &[script.into()],
            &[changes(&dir, &["a.txt"])],
            false,
            ClaudeConnection::Login,
            Provider::Codex,
            "",
        )
        .unwrap();
        assert_eq!(message, "feat: count to two");
    }

    #[cfg(unix)]
    #[test]
    fn codex_turn_failed_reports_its_error() {
        let (_tmp, dir) = repo();
        let script_dir = tempfile::tempdir().unwrap();
        let script = script_dir.path().join("fake-codex.sh");
        fs::write(
            &script,
            r#"cat >/dev/null
printf '%s\n' '{"type":"turn.failed","error":{"message":"not logged in"}}'
"#,
        )
        .unwrap();
        let err = generate_with(
            Path::new("/bin/sh"),
            &[script.into()],
            &[changes(&dir, &["a.txt"])],
            false,
            ClaudeConnection::Login,
            Provider::Codex,
            "",
        )
        .unwrap_err();
        assert_eq!(err, "Codex failed: not logged in");
    }
}
