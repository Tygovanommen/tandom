//! Showing that a ticket works: running the tests of its repos ([`run`]), and the texts about the
//! results for a pull request ([`report`]) and for an agent ([`for_agent`]).
//!
//! Which command tests a repo is `check` in `.workspace.json`, else a guess from its files
//! ([`detect`]). Nothing runs by itself: a test suite can empty a database, so the user sees the
//! command first and starts it.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::scripts::{self, Manifest};

/// Tests that take longer are stopped.
const TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// The end of the output that is kept, in bytes: a test runner says at the end what failed.
const KEEP: usize = 64 * 1024;
/// The lines of it that go to an agent.
const AGENT_LINES: usize = 200;

/// How running the tests ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Passed,
    /// With the exit code; `None` when a signal ended it.
    Failed(Option<i32>),
    TimedOut,
    /// By the user.
    Stopped,
    /// It could not be started: why.
    NotStarted(String),
}

impl Outcome {
    pub fn words(&self) -> String {
        match self {
            Outcome::Passed => "Passed".into(),
            Outcome::Failed(Some(code)) => format!("Failed (exit code {code})"),
            Outcome::Failed(None) => "Failed (ended by a signal)".into(),
            Outcome::TimedOut => format!("Stopped after {} minutes", TIMEOUT.as_secs() / 60),
            Outcome::Stopped => "Stopped".into(),
            Outcome::NotStarted(why) => format!("Could not start: {why}"),
        }
    }
}

/// One run of the tests of a repo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckRun {
    pub command: String,
    pub outcome: Outcome,
    pub took: Duration,
    /// The end of what it printed, without colours.
    pub output: String,
}

/// What a page in the browser tab was like.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageCheck {
    pub url: String,
    pub title: String,
    /// Why it did not load.
    pub load_error: Option<String>,
    /// Errors in its console.
    pub errors: Vec<String>,
    /// Requests that failed.
    pub failed_requests: Vec<String>,
    /// Its console could be read; without it the two lists say nothing.
    pub console: bool,
}

impl PageCheck {
    pub fn ok(&self) -> bool {
        self.console && self.load_error.is_none() && self.errors.is_empty() && self.failed_requests.is_empty()
    }

    /// "2 console errors, 1 failed request".
    pub fn words(&self) -> String {
        if self.load_error.is_some() {
            return "The page did not load".into();
        }
        if !self.console {
            return "The console could not be read".into();
        }
        let count = |n: usize, one: &str| match n {
            0 => None,
            1 => Some(format!("1 {one}")),
            n => Some(format!("{n} {one}s")),
        };
        let parts: Vec<String> =
            [count(self.errors.len(), "console error"), count(self.failed_requests.len(), "failed request")].into_iter().flatten().collect();
        if parts.is_empty() { "No console errors or failed requests".into() } else { parts.join(", ") }
    }
}

/// The command that seems to test the repo at `dir`; `None` when nothing tells.
pub fn detect(dir: &Path) -> Option<String> {
    let has = |name: &str| dir.join(name).is_file();
    let script = |manifest: Manifest, file: &str| {
        let text = std::fs::read_to_string(dir.join(file)).ok()?;
        let test = scripts::scripts(manifest, &text)?.into_iter().find(|script| script.name == "test")?;
        // what `npm init` writes, which only fails
        (!test.about.contains("no test specified")).then(|| scripts::runner(manifest, &text, dir).command("test"))
    };
    script(Manifest::Composer, "composer.json")
        .or_else(|| has("artisan").then(|| "php artisan test".into()))
        .or_else(|| script(Manifest::Package, "package.json"))
        .or_else(|| has("Cargo.toml").then(|| "cargo test".into()))
        .or_else(|| has("go.mod").then(|| "go test ./...".into()))
        .or_else(|| (has("pytest.ini") || has("pyproject.toml")).then(|| "pytest".into()))
}

/// *blocking*. Runs `command` in a shell in `dir` until it ends, or `cancel` is set.
pub fn run(dir: &Path, command: &str, cancel: &AtomicBool) -> CheckRun {
    let started = Instant::now();
    let mut shell = crate::env::command("/bin/sh");
    // one stream, so the errors stand between the lines they belong to
    shell.current_dir(dir).arg("-c").arg(format!("exec 2>&1\n{command}"));
    // no watch mode, no questions
    shell.env("CI", "1").env("NO_COLOR", "1").envs(crate::isolate::variables(dir));
    let result = crate::proc::run_until(shell, None, TIMEOUT, Some(cancel));
    let took = started.elapsed();
    let (outcome, output) = match result {
        Err(e) => (Outcome::NotStarted(e.to_string()), String::new()),
        Ok(done) => {
            let outcome = match done.status {
                Some(status) if status.success() => Outcome::Passed,
                Some(status) => Outcome::Failed(status.code()),
                None if cancel.load(Ordering::Relaxed) => Outcome::Stopped,
                None => Outcome::TimedOut,
            };
            (outcome, tail(&done.stdout))
        }
    };
    CheckRun { command: command.to_string(), outcome, took, output }
}

/// The last [`KEEP`] bytes of `bytes` as text, from the start of a line.
fn tail(bytes: &[u8]) -> String {
    let cut = bytes.len().saturating_sub(KEEP);
    let text = String::from_utf8_lossy(&bytes[cut..]);
    let text = if cut > 0 { text.split_once('\n').map_or(&*text, |(_, rest)| rest) } else { &text };
    crate::dev_server::strip_ansi(text).replace('\r', "").trim_end().to_string()
}

/// "under a second", "12 s", "1 min 15 s".
pub fn duration(took: Duration) -> String {
    match took.as_secs() {
        0 => "under a second".into(),
        s @ 1..60 => format!("{s} s"),
        s => format!("{} min {} s", s / 60, s % 60),
    }
}

/// A one-line code span, whatever is in `text`.
fn code(text: &str) -> String {
    format!("`{}`", text.split_whitespace().collect::<Vec<_>>().join(" ").replace('`', "'"))
}

/// *blocking*. Which commit the checkout at `dir` is on, for [`report`]: " on `1a2b3c4`", and
/// whether what was tested has more in it than what the pull request shows.
pub fn tested_commit(dir: &Path) -> String {
    let status = crate::git::RepoStatus::read(dir);
    let Some(commit) = status.oid.as_deref().and_then(|oid| oid.get(..7)) else {
        return String::new();
    };
    let more = match (status.changed > 0, status.unpushed > 0) {
        (true, _) => ", with changes that are not committed",
        (false, true) => ", which is not pushed yet",
        (false, false) => "",
    };
    format!(" on `{commit}`{more}")
}

/// The results as a comment on a pull request; `on` is [`tested_commit`]. Only what ran and how it ended: output, console
/// texts and the query of the address can hold secrets, and a pull request can be public.
pub fn report(runs: &[(String, CheckRun)], page: Option<&PageCheck>, on: &str) -> String {
    let mut text = String::from("### Checks\n\n");
    for (repo, run) in runs {
        let mark = if run.outcome == Outcome::Passed { "✅" } else { "❌" };
        let _ = writeln!(text, "- {mark} **{repo}** {}: {} in {}", code(&run.command), run.outcome.words(), duration(run.took));
    }
    if let Some(page) = page {
        let mark = if page.ok() { "✅" } else { "❌" };
        let address = page.url.split(['?', '#']).next().unwrap_or_default();
        let _ = writeln!(text, "- {mark} **Page** {}: {}", code(address), page.words());
    }
    let _ = writeln!(text, "\nRun locally with Tandom{on}.");
    text
}

/// The results for an agent, with what failed, and what is asked of it.
pub fn for_agent(runs: &[(String, CheckRun)], page: Option<&PageCheck>) -> String {
    let mut text = String::from(
        "# Check this work\n\nCheck that the changes in this worktree do what was asked. Fix what fails below. \
         When the change shows on a page, open that page in the browser tab, try the change, and look at the console and the \
         failed requests. End with what you checked and what you saw; say so when something could not be checked.\n",
    );
    for (repo, run) in runs {
        let _ = write!(text, "\n## {repo}: {}\n\nCommand: {}\n", run.outcome.words(), code(&run.command));
        if run.outcome != Outcome::Passed && !run.output.is_empty() {
            let lines: Vec<&str> = run.output.lines().collect();
            let end = lines[lines.len().saturating_sub(AGENT_LINES)..].join("\n").replace("```", "'''");
            let _ = write!(text, "\nThe end of its output:\n\n```text\n{end}\n```\n");
        }
    }
    if let Some(page) = page {
        let _ = write!(text, "\n## Page {}\n\n{}\n", code(&page.url), page.words());
        for line in page.load_error.iter().chain(&page.errors).chain(&page.failed_requests) {
            let _ = writeln!(text, "- {}", code(line));
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::write;

    #[test]
    fn the_command_is_guessed_from_the_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(detect(root), None);
        write(&root.join("package.json"), r#"{"scripts":{"test":"echo \"Error: no test specified\" && exit 1"}}"#);
        assert_eq!(detect(root), None);
        write(&root.join("package.json"), r#"{"packageManager":"pnpm@9","scripts":{"test":"vitest"}}"#);
        assert_eq!(detect(root).as_deref(), Some("pnpm run test"));
        write(&root.join("artisan"), "");
        assert_eq!(detect(root).as_deref(), Some("php artisan test"));
        write(&root.join("composer.json"), r#"{"scripts":{"test":["@php artisan config:clear","@php artisan test"]}}"#);
        assert_eq!(detect(root).as_deref(), Some("composer run-script test"));
    }

    #[test]
    fn a_run_says_how_it_ended_and_what_it_printed() {
        let dir = tempfile::tempdir().unwrap();
        let go = AtomicBool::new(false);
        let run_it = |command: &str| run(dir.path(), command, &go);
        let passed = run_it("printf '\\033[32mok\\033[0m\\n'; pwd >/dev/null");
        assert_eq!((passed.outcome, passed.output.as_str()), (Outcome::Passed, "ok"));
        let failed = run_it("echo out; echo err >&2; exit 3");
        assert_eq!((failed.outcome, failed.output.as_str()), (Outcome::Failed(Some(3)), "out\nerr"));
        assert!(run_it("head -c 200000 /dev/zero | tr '\\0' 'a'; echo; echo end").output.ends_with("end"));
    }

    #[test]
    fn a_run_can_be_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let run = std::thread::scope(|scope| {
            let running = scope.spawn(|| run(dir.path(), "echo busy; sleep 30", &cancel));
            std::thread::sleep(Duration::from_millis(300));
            cancel.store(true, Ordering::Relaxed);
            running.join().unwrap()
        });
        assert_eq!((run.outcome, run.output.as_str()), (Outcome::Stopped, "busy"));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn the_report_for_a_pull_request_holds_no_output() {
        let run = CheckRun { command: "npm test".into(), outcome: Outcome::Failed(Some(1)), took: Duration::from_secs(75), output: "token=abc".into() };
        let page = PageCheck {
            url: "http://localhost:5173/login?token=abc".into(),
            errors: vec!["token=abc".into()],
            console: true,
            ..Default::default()
        };
        let runs = [("frontend".to_string(), run)];
        let text = report(&runs, Some(&page), " on `1a2b3c4`");
        assert!(!text.contains("abc"), "{text}");
        assert!(text.contains("❌ **frontend** `npm test`: Failed (exit code 1) in 1 min 15 s"), "{text}");
        assert!(text.contains("`http://localhost:5173/login`: 1 console error"), "{text}");
        assert!(for_agent(&runs, Some(&page)).contains("token=abc"));
    }
}
