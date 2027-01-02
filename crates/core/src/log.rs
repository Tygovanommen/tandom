//! A small log file, a crash report when the app panics, and the diagnostics text that Settings
//! copies for a bug report.
//!
//! Everything goes to `<OS config dir>/tandom/logs/tandom.log` (one line per entry, local time).
//! Past 1 MB the file moves to `tandom.log.1` (the one before that is dropped), so the folder
//! never grows past about 2 MB. A panic also writes `crash.txt` next to it, with the message,
//! where it happened and a backtrace; the next start sees that file and says so
//! ([`take_crash_report`]). Crashes that are no panic come from macOS's own reports
//! ([`crate::crash`]). A release has no function names in it: `scripts/symbolicate.py` finds them.
//!
//! Secrets are taken out of every entry before it is written ([`hide_secrets`]): passwords in
//! URLs, API keys and tokens. The log ends up in bug reports.
//!
//! Logging never fails loudly: when the folder can not be written, entries go to stderr only.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use regex::Regex;
use std::time::{SystemTime, UNIX_EPOCH};

/// The size at which `tandom.log` moves aside.
const MAX_LOG_BYTES: u64 = 1_000_000;
/// The name of the crash report in the log folder.
const CRASH_FILE: &str = "crash.txt";
const LOG_FILE: &str = "tandom.log";
/// The crash report that was shown last.
const LAST_CRASH_FILE: &str = "crash-last.txt";
/// Up to when macOS's crash reports were looked at.
const REPORTS_SEEN_FILE: &str = "crash-reports-seen";

/// The log folder, set by [`init`]; `None` before that (entries then only go to stderr).
static DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    fn label(self) -> &'static str {
        match self {
            Level::Info => "INFO",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
        }
    }
}

/// `<OS config dir>/tandom/logs`.
pub fn default_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_default().join("tandom").join("logs")
}

/// The folder the log is written to: the one given to [`init`], else the default.
pub fn dir() -> PathBuf {
    DIR.lock().ok().and_then(|dir| dir.clone()).unwrap_or_else(default_dir)
}

/// The log file.
pub fn file() -> PathBuf {
    dir().join(LOG_FILE)
}

/// Starts logging to `dir` and installs the panic hook that writes the crash report. The
/// earlier hook (Rust's own message on stderr) still runs after ours. Call once, at start.
pub fn init(dir: &Path) {
    let _ = fs::create_dir_all(dir);
    if let Ok(mut slot) = DIR.lock() {
        *slot = Some(dir.to_path_buf());
    }
    write(Level::Info, &format!("Tandom {} started on {}", crate::update::CURRENT, platform()));
    let earlier = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let place = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_else(|| "unknown place".into());
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "(no message)".into());
        let thread = std::thread::current().name().unwrap_or("unnamed").to_string();
        let backtrace = std::backtrace::Backtrace::force_capture();
        write(Level::Error, &format!("panic in thread '{thread}' at {place}: {message}"));
        // the app goes on after a diagram that could not be drawn
        if thread != crate::mermaid::THREAD {
            let report = crash_report(&message, &place, &thread, &format!("{backtrace:#}"));
            let _ = fs::write(self::dir().join(CRASH_FILE), hide_secrets(&report));
        }
        earlier(info);
    }));
}

/// The UUID the linker gave the running program; the symbols of a release carry the same one.
pub fn build_id() -> Option<String> {
    crate::crash::process_lines().lines().find_map(|line| line.strip_prefix("Build: ").map(String::from))
}

/// The text of `crash.txt`.
fn crash_report(message: &str, place: &str, thread: &str, backtrace: &str) -> String {
    format!(
        "Tandom {} crashed at {} on {}.\n{}\nPanic in thread '{thread}' at {place}:\n{message}\n\nBacktrace:\n{backtrace}\n",
        crate::update::CURRENT,
        timestamp(SystemTime::now()),
        platform(),
        crate::crash::process_lines(),
    )
}

pub fn info(message: &str) {
    write(Level::Info, message);
}

pub fn warn(message: &str) {
    write(Level::Warn, message);
}

pub fn error(message: &str) {
    write(Level::Error, message);
}

/// Appends one entry to the log (and stderr). Line breaks in `message` are indented, so every
/// entry starts with its time.
pub fn write(level: Level, message: &str) {
    let message = hide_secrets(message.trim_end());
    let line = format!("{} {:5} {}\n", timestamp(SystemTime::now()), level.label(), message.replace('\n', "\n    "));
    // never `eprint!`: it panics when stderr is gone (the terminal that started the app closed)
    let _ = std::io::stderr().write_all(line.as_bytes());
    let Some(dir) = DIR.lock().ok().and_then(|dir| dir.clone()) else {
        return;
    };
    append(&dir, &line);
}

fn append(dir: &Path, line: &str) {
    let path = dir.join(LOG_FILE);
    if fs::metadata(&path).is_ok_and(|meta| meta.len() > MAX_LOG_BYTES) {
        let _ = fs::rename(&path, dir.join(format!("{LOG_FILE}.1")));
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = file.write_all(line.as_bytes());
    }
}

/// *blocking*. The crash report the last run left, if any: ours of a panic, else the one of macOS.
/// It is given once, and stays in `crash-last.txt` for [`diagnostics`].
pub fn take_crash_report() -> Option<String> {
    let dir = dir();
    let (path, last, seen) = (dir.join(CRASH_FILE), dir.join(LAST_CRASH_FILE), dir.join(REPORTS_SEEN_FILE));
    if let Ok(text) = fs::read_to_string(&path) {
        let _ = fs::rename(&path, last);
        // macOS reports the same crash, with less to go on.
        crate::crash::skip_report_of(&text, &seen);
        return Some(text);
    }
    let text = hide_secrets(&crate::crash::system_report(&seen)?);
    let _ = fs::write(last, &text);
    Some(text)
}

/// The last `lines` lines of the log (both files, oldest first).
pub fn tail(lines: usize) -> String {
    let dir = dir();
    let mut text = fs::read_to_string(dir.join(format!("{LOG_FILE}.1"))).unwrap_or_default();
    text.push_str(&fs::read_to_string(dir.join(LOG_FILE)).unwrap_or_default());
    last_lines(&text, lines)
}

fn first_lines(text: &str, lines: usize) -> String {
    text.lines().take(lines).collect::<Vec<_>>().join("\n")
}

fn last_lines(text: &str, lines: usize) -> String {
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

/// "macOS 15.2 (aarch64)", "windows (x86_64)".
pub fn platform() -> String {
    let os = os_version().unwrap_or_else(|| std::env::consts::OS.to_string());
    format!("{os} ({})", std::env::consts::ARCH)
}

fn os_version() -> Option<String> {
    if cfg!(target_os = "macos") {
        let out = std::process::Command::new("sw_vers").arg("-productVersion").output().ok()?;
        let version = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!version.is_empty()).then(|| format!("macOS {version}"))
    } else {
        None
    }
}

/// *blocking* (runs `git --version` and finds the agent CLIs). What a bug report needs: the
/// version, the system, which tools were found, and the end of the log. It ends up in a public
/// issue, so the home folder is shown as `~` (it holds the user name); the paths of the user's
/// projects below it stay, and the first line asks to check them before posting.
pub fn diagnostics(whisper: &str) -> String {
    // where each agent's CLI is and its version: the panel reads what it prints, and that
    // changes between versions
    let cli = |provider| crate::cli::describe(&crate::cli::installed(provider));
    let git_version = crate::env::find("git")
        .and_then(|git| crate::env::command(git).arg("--version").output().ok())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "not found".into());
    let last_crash = fs::read_to_string(dir().join(LAST_CRASH_FILE)).ok();
    let agents: String = crate::agent::Provider::ALL.into_iter().filter(|p| *p != crate::agent::Provider::DeepSeek).map(|p| format!("{} CLI: {}\n", p.name(), cli(p))).collect();
    let mut out = format!(
        "(Check this for project or client names you do not want public before you post it.)\n\nTandom {}\nSystem: {}\nGit: {git_version}\n{agents}Dictation: whisper.cpp {whisper}, speech model {}\nLog: {}\n",
        crate::update::CURRENT,
        platform(),
        if crate::dictation::models().is_some() { "downloaded" } else { "not downloaded" },
        file().display(),
    );
    if let Some(crash) = last_crash {
        out.push_str("\n--- last crash ---\n");
        // what happened and the innermost frames come first
        out.push_str(&first_lines(&crash, 90));
        out.push('\n');
    }
    out.push_str("\n--- end of the log ---\n");
    out.push_str(&tail(200));
    out.push('\n');
    hide_secrets(&hide_home(&out, dirs::home_dir().as_deref()))
}

/// What stands in for a secret.
const HIDDEN: &str = "[hidden]";

/// `text` without the secrets a log line or bug report may pick up: the password in a URL
/// (`https://me:pw@host`), a token used as the user of an https URL, API keys and tokens by their
/// well-known prefixes (`sk-ant-…`, `ghp_…`, `glpat-…`, …), and the value of `NAME=value` or
/// `NAME: value` when the name says it is a key, token, secret or password.
pub fn hide_secrets(text: &str) -> String {
    static URL_PASSWORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b([a-z][a-z0-9+.-]*://[^/\s@:]+):[^/\s@]+@").unwrap());
    static URL_TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(https?://)[^/\s@:]{16,}@").unwrap());
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(?:sk-ant-[A-Za-z0-9_-]{8,}|sk-(?:proj-)?[A-Za-z0-9_-]{20,}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|glpat-[A-Za-z0-9_-]{20,}|xox[abpr]-[A-Za-z0-9-]{10,}|AKIA[0-9A-Z]{16})").unwrap()
    });
    static NAMED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)\b([a-z0-9_]*(?:api[_-]?key|token|secret|password|passwd)[a-z0-9_]*)("?\s*[=:]\s*)("[^"]*"|'[^']*'|[^\s,;&"']+)"#).unwrap()
    });
    let text = URL_PASSWORD.replace_all(text, format!("${{1}}:{HIDDEN}@"));
    let text = URL_TOKEN.replace_all(&text, format!("${{1}}{HIDDEN}@"));
    let text = TOKEN.replace_all(&text, HIDDEN);
    NAMED.replace_all(&text, format!("${{1}}${{2}}{HIDDEN}")).into_owned()
}

/// `text` with every `home` path in it written as `~`: `/Users/jan/x` becomes `~/x`. Only a whole
/// folder name counts, so `/Users/jane` stays when `home` is `/Users/jan`.
fn hide_home(text: &str, home: Option<&Path>) -> String {
    let Some(home) = home.and_then(Path::to_str).map(|home| home.trim_end_matches('/')).filter(|home| !home.is_empty()) else {
        return text.to_string();
    };
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(home) {
        let after = &rest[at + home.len()..];
        let whole = !after.starts_with(|c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'));
        out.push_str(&rest[..at]);
        out.push_str(if whole { "~" } else { home });
        rest = after;
    }
    out.push_str(rest);
    out
}

/// `2026-12-18 19:33:42` in local time (the offset comes from libc on Unix), else UTC with a `Z`.
pub(crate) fn timestamp(time: SystemTime) -> String {
    let secs = time.duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (offset, suffix) = match local_offset(secs) {
        Some(offset) => (offset, ""),
        None => (0, "Z"),
    };
    let (y, mo, d, h, mi, s) = civil(secs + offset);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}{suffix}")
}

/// `unix` (seconds since 1970) on the user's calendar and clock; UTC when the offset is not known.
pub(crate) fn local_moment(unix: u64) -> crate::api::LocalMoment {
    let secs = unix as i64;
    let local = secs + local_offset(secs).unwrap_or(0);
    let (year, month, date, hour, minute, _) = civil(local);
    crate::api::LocalMoment { day: local.div_euclid(86_400), year, month, date, hour, minute }
}

/// Seconds east of UTC at `secs`, from libc's `localtime_r`.
fn local_offset(secs: i64) -> Option<i64> {
    // `struct tm` with the BSD/glibc `tm_gmtoff` field; both macOS and Linux have it.
    #[repr(C)]
    struct Tm {
        tm_sec: i32,
        tm_min: i32,
        tm_hour: i32,
        tm_mday: i32,
        tm_mon: i32,
        tm_year: i32,
        tm_wday: i32,
        tm_yday: i32,
        tm_isdst: i32,
        tm_gmtoff: std::os::raw::c_long,
        tm_zone: *const std::os::raw::c_char,
    }
    extern "C" {
        fn localtime_r(time: *const i64, result: *mut Tm) -> *mut Tm;
    }
    let mut tm = std::mem::MaybeUninit::<Tm>::zeroed();
    // SAFETY: `localtime_r` only writes into the `tm` we own; a null result means it failed.
    let done = unsafe { localtime_r(&secs, tm.as_mut_ptr()) };
    if done.is_null() {
        return None;
    }
    // SAFETY: filled in by the successful call above.
    #[allow(clippy::unnecessary_cast)] // `c_long` is 32 bits on some Unix targets
    Some(unsafe { tm.assume_init() }.tm_gmtoff as i64)
}

/// The day of a Unix time, in UTC: `2026-12-27`.
pub(crate) fn date(secs: i64) -> String {
    let (y, m, d, ..) = civil(secs);
    format!("{y:04}-{m:02}-{d:02}")
}

/// (year, month, day, hour, minute, second) of a Unix time (days-from-civil, Howard Hinnant).
fn civil(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let rest = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d, (rest / 3600) as u32, (rest % 3600 / 60) as u32, (rest % 60) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates() {
        assert_eq!(civil(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(civil(1_766_086_422), (2025, 12, 18, 19, 33, 42));
        assert_eq!(civil(951_782_400), (2000, 2, 29, 0, 0, 0));
        assert_eq!(civil(-1), (1969, 12, 31, 23, 59, 59));
    }

    #[test]
    fn secrets_are_hidden() {
        assert_eq!(hide_secrets("clone https://me:hunter2@git.test/a.git failed"), "clone https://me:[hidden]@git.test/a.git failed");
        assert_eq!(hide_secrets("https://ghp_abcdefghijklmnopqrstu@github.com/o/r"), "https://[hidden]@github.com/o/r");
        assert_eq!(hide_secrets("git@github.com:o/r.git and ssh://git@host:22/r"), "git@github.com:o/r.git and ssh://git@host:22/r");
        assert_eq!(hide_secrets("key sk-ant-api03-AbCdEf_123456 used"), "key [hidden] used");
        assert_eq!(hide_secrets("token glpat-abcdefghijklmnopqrst1"), "token [hidden]");
        assert_eq!(hide_secrets("ANTHROPIC_API_KEY=abc123 next"), "ANTHROPIC_API_KEY=[hidden] next");
        assert_eq!(hide_secrets("{\"password\": \"pw x\", \"user\": \"me\"}"), "{\"password\": [hidden], \"user\": \"me\"}");
        assert_eq!(hide_secrets("DB_PASSWORD: 'p w'"), "DB_PASSWORD: [hidden]");
        assert_eq!(hide_secrets("Saved /x/y.rs (12 lines)"), "Saved /x/y.rs (12 lines)");
    }

    #[test]
    fn the_home_folder_is_hidden() {
        let home = Some(Path::new("/Users/jan"));
        assert_eq!(hide_home("Log: /Users/jan/Library/x.log\nin /Users/jan", home), "Log: ~/Library/x.log\nin ~");
        assert_eq!(hide_home("/Users/jane/x and /Users/jan.old", home), "/Users/jane/x and /Users/jan.old");
        assert_eq!(hide_home("/Users/jan/a", Some(Path::new("/Users/jan/"))), "~/a");
        assert_eq!(hide_home("/x", Some(Path::new("/"))), "/x");
        assert_eq!(hide_home("/x", None), "/x");
    }

    #[test]
    fn keeps_the_last_lines() {
        assert_eq!(last_lines("a\nb\nc\n", 2), "b\nc");
        assert_eq!(last_lines("a", 5), "a");
        assert_eq!(last_lines("", 5), "");
        assert_eq!(first_lines("a\nb\nc\n", 2), "a\nb");
        assert_eq!(first_lines("a", 5), "a");
    }

    #[test]
    fn log_moves_aside_when_full_and_crash_report_has_the_details() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(LOG_FILE), "x".repeat(MAX_LOG_BYTES as usize + 1)).unwrap();
        append(dir.path(), "new line\n");
        assert_eq!(fs::read_to_string(dir.path().join(LOG_FILE)).unwrap(), "new line\n");
        assert!(fs::metadata(dir.path().join(format!("{LOG_FILE}.1"))).unwrap().len() > MAX_LOG_BYTES);

        let report = crash_report("boom", "src/x.rs:3", "main", "frames");
        assert!(report.contains("boom") && report.contains("src/x.rs:3") && report.contains("frames"));
    }
}
