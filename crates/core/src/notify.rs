//! Native desktop notifications, sent with what the operating system already has: no
//! notification library. [`send`] starts a small program and returns at once; when nothing can
//! be started, nothing happens.
//!
//! - macOS: `osascript -e 'display notification "…" with title "…"'`. The text is put into the
//!   AppleScript source as string literals with `\` and `"` escaped; the script is one argument
//!   of `osascript` and never passes through a shell.
//! - Windows: PowerShell showing a tray balloon (`System.Windows.Forms.NotifyIcon`), started
//!   hidden and without a console window. The text travels in environment variables, so it is
//!   never part of the script.
//! - Linux: `notify-send` when it is installed.
//!
//! Only the building of the commands ([`command_for`]) is unit tested; no notification was seen
//! on macOS or Windows.

use std::process::Stdio;

pub use crate::sound::Os;

/// The name notifications are sent under.
pub const APP_NAME: &str = "Tandom";

/// The environment variables the Windows script reads the text from.
pub const ENV_TITLE: &str = "WS_NOTIFY_TITLE";
pub const ENV_BODY: &str = "WS_NOTIFY_BODY";

/// A program, its arguments and extra environment variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotifyCommand {
    pub program: &'static str,
    pub args: Vec<String>,
    pub env: Vec<(&'static str, String)>,
}

/// One line of at most `max` characters: line breaks and control characters become spaces.
fn one_line(text: &str, max: usize) -> String {
    let flat: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let flat = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max {
        let mut cut: String = flat.chars().take(max.saturating_sub(1)).collect();
        cut.push('…');
        cut
    } else {
        flat
    }
}

/// `text` as an AppleScript string literal, quotes included. AppleScript knows two escapes
/// inside a string: `\\` and `\"`.
pub fn applescript_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

const WINDOWS_SCRIPT: &str = "Add-Type -AssemblyName System.Windows.Forms; Add-Type -AssemblyName System.Drawing; \
$n = New-Object System.Windows.Forms.NotifyIcon; $n.Icon = [System.Drawing.SystemIcons]::Information; $n.Visible = $true; \
$n.ShowBalloonTip(6000, $env:WS_NOTIFY_TITLE, $env:WS_NOTIFY_BODY, [System.Windows.Forms.ToolTipIcon]::None); \
Start-Sleep -Seconds 7; $n.Dispose()";

/// The commands that show a notification on `os`, in the order to try them.
pub fn command_for(os: Os, title: &str, body: &str) -> Vec<NotifyCommand> {
    let title = one_line(title, 120);
    let body = one_line(body, 300);
    match os {
        Os::MacOs => vec![NotifyCommand {
            program: "osascript",
            args: vec![
                "-e".to_string(),
                format!("display notification {} with title {}", applescript_string(&body), applescript_string(&title)),
            ],
            env: Vec::new(),
        }],
        Os::Windows => vec![NotifyCommand {
            program: "powershell",
            args: ["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", WINDOWS_SCRIPT]
                .iter()
                .map(|arg| arg.to_string())
                .collect(),
            env: vec![(ENV_TITLE, title), (ENV_BODY, body)],
        }],
        Os::Linux => vec![NotifyCommand {
            program: "notify-send",
            // "--" so that a title starting with a dash is not read as an option.
            args: vec!["-a".to_string(), APP_NAME.to_string(), "--".to_string(), title, body],
            env: Vec::new(),
        }],
    }
}

/// Shows a notification in the background and returns at once. Never panics and never blocks;
/// when no notifier can be started nothing happens.
pub fn send(title: &str, body: &str) {
    let commands = command_for(Os::current(), title, body);
    // A thread, so that finding and starting the program (and reaping it) never holds up the UI.
    let _ = std::thread::Builder::new().name("notify".into()).spawn(move || {
        for candidate in commands {
            let mut command = crate::env::command(candidate.program);
            command.args(&candidate.args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            for (name, value) in &candidate.env {
                command.env(name, value);
            }
            if let Ok(mut child) = command.spawn() {
                // Wait so that no zombie process is left behind.
                let _ = child.wait();
                return;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applescript_strings_escape_quotes_and_backslashes() {
        assert_eq!(applescript_string("plain"), r#""plain""#);
        assert_eq!(applescript_string(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(applescript_string(r"C:\dir\file"), r#""C:\\dir\\file""#);
        // A backslash before a quote must not end up escaping the escape.
        assert_eq!(applescript_string(r#"\""#), r#""\\\"""#);
        assert_eq!(applescript_string(""), r#""""#);
    }

    #[test]
    fn mac_command_is_one_script_argument_with_escaped_text() {
        let commands = command_for(Os::MacOs, r#"Claude "finished""#, "acme · LOGIN-42 · Fix \\ the\n\"tests\"; do shell script \"rm -rf ~\"");
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].program, "osascript");
        assert_eq!(commands[0].args.len(), 2);
        assert_eq!(commands[0].args[0], "-e");
        assert_eq!(
            commands[0].args[1],
            r#"display notification "acme · LOGIN-42 · Fix \\ the \"tests\"; do shell script \"rm -rf ~\"" with title "Claude \"finished\"""#
        );
        // Every quote inside the two literals is escaped: the script has exactly four bare quotes.
        let script = &commands[0].args[1];
        let bare = script.replace("\\\\", "").replace("\\\"", "").matches('"').count();
        assert_eq!(bare, 4, "{script}");
        assert!(commands[0].env.is_empty());
    }

    #[test]
    fn windows_text_travels_in_the_environment_not_in_the_script() {
        let commands = command_for(Os::Windows, "Claude finished", "it's $(Remove-Item x) `done` \"now\"");
        assert_eq!(commands[0].program, "powershell");
        assert_eq!(commands[0].args[..5], ["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command"]);
        let script = &commands[0].args[5];
        assert!(script.contains("$env:WS_NOTIFY_TITLE") && script.contains("$env:WS_NOTIFY_BODY"));
        assert!(!script.contains("Remove-Item") && !script.contains("Claude finished"));
        assert_eq!(
            commands[0].env,
            [(ENV_TITLE, "Claude finished".to_string()), (ENV_BODY, "it's $(Remove-Item x) `done` \"now\"".to_string())]
        );
    }

    #[test]
    fn linux_uses_notify_send_with_separate_arguments() {
        let commands = command_for(Os::Linux, "-rf title", "body\nsecond line");
        assert_eq!(commands[0].program, "notify-send");
        assert_eq!(commands[0].args, ["-a", "Tandom", "--", "-rf title", "body second line"]);
    }

    #[test]
    fn long_text_is_cut_to_one_line() {
        let commands = command_for(Os::Linux, &"t".repeat(500), &"b".repeat(500));
        assert_eq!(commands[0].args[3].chars().count(), 120);
        assert_eq!(commands[0].args[4].chars().count(), 300);
        assert!(commands[0].args[4].ends_with('…'));
        assert_eq!(one_line("a\tb\r\nc\u{7}d", 50), "a b c d");
    }

    #[test]
    fn sending_never_panics() {
        // No notifier may be installed on the build machine; this only has to return.
        send("Claude finished", "acme · LOGIN-42");
    }
}
