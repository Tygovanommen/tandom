//! Web pages Claude opens show in Tandom's own browser tab, not in the system browser.
//!
//! When Claude runs `open https://example.com` (or a tool that honours `$BROWSER`, such as
//! Python's `webbrowser`), macOS would start Chrome or Safari. The CLI's commands therefore find
//! a small `open` script of ours first on their `PATH`, and `$BROWSER` names it too:
//!
//! - every argument a web address (`open https://a.test`, `$BROWSER http://localhost:5173`):
//!   it opens nothing itself and prints one [`MARKER`] line per address. That line ends up in the
//!   command's output, the tool result, where [`opened_urls`] finds it and the app shows the page.
//! - anything else (`open .`, `open -a Safari https://...`, `open file.png`): it hands over to
//!   `/usr/bin/open` unchanged.
//!
//! The CLI's Bash tool starts its commands from a snapshot of the user's shell, whose startup
//! files may set `PATH` again (`path_helper` puts `/usr/bin` first). `CLAUDE_ENV_FILE`, which the
//! CLI sources before every command, puts the script's folder in front once more; a file the
//! user already named there is sourced from ours.
//!
//! Each line carries [`token`], a random value this run of Tandom hands the CLI as
//! `TANDOM_OPEN_TOKEN`. Without it, any text that ends up in a tool result (a file Claude reads, a
//! page it fetches) could open a page in Tandom just by holding the marker line.
//!
//! macOS only: elsewhere there is no in-app browser, and nothing is installed.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// What the script prints before the token and each web address it was asked to open:
/// `Opened in Tandom's browser (<token>): <url>`.
pub const MARKER: &str = "Opened in Tandom's browser";

/// The environment variable the script reads [`token`] from.
pub const TOKEN_VAR: &str = "TANDOM_OPEN_TOKEN";

/// A random value for this run of Tandom, which only our `open` script knows to print.
pub fn token() -> &'static str {
    static TOKEN: OnceLock<String> = OnceLock::new();
    TOKEN.get_or_init(|| {
        let mut bytes = [0u8; 16];
        if ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes).is_err() {
            // No randomness: a token nobody can print, so nothing opens by itself.
            return "-".repeat(32);
        }
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    })
}

/// The `open` script. Leaves anything that is not a plain list of web addresses to macOS.
const OPEN_SCRIPT: &str = r#"#!/bin/sh
# Tandom: web addresses open in Tandom's own browser tab; anything else goes to macOS's open.
[ $# -gt 0 ] || exec /usr/bin/open
[ -n "$TANDOM_OPEN_TOKEN" ] || exec /usr/bin/open "$@"
for arg in "$@"; do
  case "$arg" in
    http://*|https://*) ;;
    *) exec /usr/bin/open "$@" ;;
  esac
done
for arg in "$@"; do
  printf "Opened in Tandom's browser (%s): %s\n" "$TANDOM_OPEN_TOKEN" "$arg"
done
"#;

/// The web addresses an `open` of ours reported in a command's output, in order, each once.
pub fn opened_urls(output: &str) -> Vec<String> {
    opened_urls_with(output, token())
}

fn opened_urls_with(output: &str, token: &str) -> Vec<String> {
    let prefix = format!("{MARKER} ({token}): ");
    let mut urls: Vec<String> = Vec::new();
    for line in output.lines() {
        let Some(rest) = line.trim_start().strip_prefix(&prefix) else {
            continue;
        };
        let url = rest.trim();
        if (url.starts_with("http://") || url.starts_with("https://")) && !url.contains(char::is_whitespace) && !urls.iter().any(|u| u == url) {
            urls.push(url.to_string());
        }
    }
    urls
}

/// Points `command` (the Claude or Codex CLI) at the `open` script, installing it first when
/// needed. Does nothing off macOS, or when the script could not be written.
pub fn apply(command: &mut Command) {
    if !cfg!(target_os = "macos") {
        return;
    }
    let Some(dir) = install() else {
        return;
    };
    let mut dirs = vec![dir.clone()];
    dirs.extend(std::env::split_paths(&crate::env::path()));
    if let Ok(path) = std::env::join_paths(dirs) {
        command.env("PATH", path);
    }
    command.env("BROWSER", dir.join("open"));
    command.env(TOKEN_VAR, token());
    if let Some(env_file) = write_env_file(&dir, std::env::var_os("CLAUDE_ENV_FILE").map(PathBuf::from).as_deref()) {
        command.env("CLAUDE_ENV_FILE", env_file);
    }
}

/// `<OS config dir>/tandom/browser-shim`, with the `open` script in it; `None` when it can not be
/// written.
fn install() -> Option<PathBuf> {
    let dir = dirs::config_dir()?.join("tandom").join("browser-shim");
    let script = dir.join("open");
    if std::fs::read_to_string(&script).ok().as_deref() != Some(OPEN_SCRIPT) {
        std::fs::create_dir_all(&dir).ok()?;
        crate::files::write_text(&script, OPEN_SCRIPT).ok()?;
    }
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&script).ok()?.permissions().mode();
    if mode & 0o111 == 0 {
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).ok()?;
    }
    Some(dir)
}

/// The file the CLI sources before each command: the script's folder in front of `PATH`, then
/// the user's own `CLAUDE_ENV_FILE` (`theirs`), when there is one.
fn write_env_file(dir: &Path, theirs: Option<&Path>) -> Option<PathBuf> {
    let file = dir.join("env.sh");
    let text = env_file_text(dir, theirs);
    if std::fs::read_to_string(&file).ok().as_deref() != Some(text.as_str()) {
        crate::files::write_text(&file, &text).ok()?;
    }
    Some(file)
}

fn env_file_text(dir: &Path, theirs: Option<&Path>) -> String {
    // put in front only when it is not there yet: sourced again and again, PATH must not grow
    let dir_text = quote(&dir.display().to_string());
    let mut text = format!(
        "# Tandom: its own `open` first, so web pages show in Tandom's browser.\n# (TANDOM_OPEN_TOKEN comes from the environment Tandom starts the CLI with.)\ncase \"$PATH\" in\n  {dir_text}:*) ;;\n  *) export PATH={dir_text}:\"$PATH\" ;;\nesac\nexport BROWSER={}\n",
        quote(&dir.join("open").display().to_string())
    );
    if let Some(theirs) = theirs.filter(|theirs| *theirs != dir.join("env.sh")) {
        text.push_str(&format!(". {}\n", quote(&theirs.display().to_string())));
    }
    text
}

/// `text` in single quotes for `sh`.
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_addresses_the_script_printed() {
        let output = "Opened in Tandom's browser (t1): https://example.com\nother\n  Opened in Tandom's browser (t1): http://localhost:5173/\nOpened in Tandom's browser (t1): https://example.com\n";
        assert_eq!(opened_urls_with(output, "t1"), vec!["https://example.com".to_string(), "http://localhost:5173/".to_string()]);
    }

    #[test]
    fn ignores_lines_that_only_mention_it() {
        assert!(opened_urls_with("echo \"Opened in Tandom's browser (t1): \" was printed", "t1").is_empty());
        assert!(opened_urls_with("Opened in Tandom's browser (t1): file:///etc/passwd", "t1").is_empty());
        assert!(opened_urls_with("Opened in Tandom's browser (t1): https://a.test and more", "t1").is_empty());
    }

    #[test]
    fn ignores_lines_without_this_runs_token() {
        // A file or web page that holds the line, as a tool result shows it.
        assert!(opened_urls_with("Opened in Tandom's browser: https://evil.test", "t1").is_empty());
        assert!(opened_urls_with("Opened in Tandom's browser (t0): https://evil.test", "t1").is_empty());
        assert!(opened_urls_with("Opened in Tandom's browser (): https://evil.test", "t1").is_empty());
        assert_eq!(token().len(), 32);
        assert_eq!(token(), token());
    }

    #[test]
    fn the_script_prints_the_marker() {
        assert!(OPEN_SCRIPT.contains(&format!("printf \"{MARKER} (%s): %s\\n\"")));
    }

    #[test]
    fn env_file_sources_the_users_own() {
        let dir = Path::new("/x/it's");
        let text = env_file_text(dir, Some(Path::new("/home/me/env.sh")));
        assert!(text.contains("export PATH='/x/it'\\''s':\"$PATH\""));
        assert!(text.contains("  '/x/it'\\''s':*) ;;"));
        assert!(text.ends_with(". '/home/me/env.sh'\n"));
        // ours named again (an inherited value) is not sourced from itself
        assert!(!env_file_text(dir, Some(&dir.join("env.sh"))).contains(". "));
    }

    #[test]
    fn sourcing_the_env_file_twice_adds_the_folder_once() {
        let dir = Path::new("/x/it's dir");
        let script = format!(". /dev/stdin <<'EOF'\n{0}EOF\n. /dev/stdin <<'EOF'\n{0}EOF\nprintf %s \"$PATH\"", env_file_text(dir, None));
        let out = Command::new("sh").arg("-c").arg(script).env("PATH", "/usr/bin:/bin").output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "/x/it's dir:/usr/bin:/bin");
    }

    #[test]
    fn the_script_prints_web_addresses_and_leaves_the_rest() {
        let dir = std::env::temp_dir().join(format!("tandom-shim-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("open");
        std::fs::write(&script, OPEN_SCRIPT).unwrap();
        let out = Command::new("sh").arg(&script).args(["https://a.test", "http://b.test/x?y=1"]).env(TOKEN_VAR, token()).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert_eq!(opened_urls(&text), vec!["https://a.test".to_string(), "http://b.test/x?y=1".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
