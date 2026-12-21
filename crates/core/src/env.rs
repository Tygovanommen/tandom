//! Finding programs (git, claude, zed) the way a terminal would.
//!
//! An app started from the Dock or Start menu gets a minimal PATH, without Homebrew, Herd, nvm or
//! ~/.local/bin. On macOS and Linux we ask the user's login shell for its PATH once and use that for
//! every child process.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use wait_timeout::ChildExt;

static PATH: OnceLock<OsString> = OnceLock::new();

/// The PATH child processes get: the login shell's PATH plus the usual install folders.
pub fn path() -> &'static OsString {
    PATH.get_or_init(|| {
        let mut dirs: Vec<PathBuf> = Vec::new();
        if let Some(shell_path) = shell_path() {
            dirs.extend(std::env::split_paths(&shell_path));
        }
        if let Some(current) = std::env::var_os("PATH") {
            dirs.extend(std::env::split_paths(&current));
        }
        dirs.extend(extra_dirs());
        let mut seen = std::collections::HashSet::new();
        dirs.retain(|d| !d.as_os_str().is_empty() && seen.insert(d.clone()));
        std::env::join_paths(dirs).unwrap_or_default()
    })
}

fn extra_dirs() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(home) = dirs::home_dir() {
        out.push(home.join(".local/bin"));
        out.push(home.join(".claude/local"));
        out.push(home.join(".npm-global/bin"));
    }
    if cfg!(target_os = "macos") {
        out.push("/opt/homebrew/bin".into());
        out.push("/usr/local/bin".into());
    }
    out
}

/// PATH as an interactive login shell sees it (so .zshrc additions like Herd's are included).
fn shell_path() -> Option<OsString> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    // not `command`: that one asks for the PATH this is working out
    let mut cmd = Command::new(shell);
    unblock_signals(&mut cmd);
    let mut child = cmd
        .args(["-ilc", "printf '__WS_PATH__%s__WS_PATH__' \"$PATH\""])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = std::io::Read::read_to_string(&mut stdout, &mut s);
        s
    });
    match child.wait_timeout(Duration::from_secs(5)).ok()? {
        Some(_) => {}
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
    }
    let out = reader.join().ok()?;
    let start = out.find("__WS_PATH__")? + "__WS_PATH__".len();
    let end = out[start..].find("__WS_PATH__")? + start;
    Some(OsString::from(&out[start..end]))
}

/// Full path of a program on the PATH above, e.g. `find("claude")`.
pub fn find(name: &str) -> Option<PathBuf> {
    std::env::split_paths(path()).map(|dir| dir.join(name)).find(|candidate| is_executable(candidate))
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.is_file() && p.metadata().map(|m| m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

/// A Command for `program` with our PATH, started the way a terminal would start it.
pub fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(program);
    cmd.env("PATH", path());
    unblock_signals(&mut cmd);
    cmd
}

/// Gives the child an empty signal mask.
///
/// Threads of this app run with signals blocked, and a child keeps that mask through exec, where
/// nothing ever unblocks it again. Programs that drive helper processes rely on signalling them:
/// when `git fetch` fails ("couldn't find remote ref", which is the normal answer when the
/// ticket's branch is not on the remote yet) it sends SIGTERM to the `git-upload-pack` it
/// started and then waits for it. With SIGTERM blocked that signal is only ever pending, the
/// helper stays in its read forever, and git waits for it until [`crate::git::FETCH_TIMEOUT`]
/// kills the pair — turning a fetch that should fail in milliseconds into two silent minutes,
/// per repo.
#[cfg(unix)]
fn unblock_signals(cmd: &mut Command) {
    use std::os::unix::process::CommandExt as _;
    // SAFETY: between fork and exec only async-signal-safe calls are allowed, and
    // `pthread_sigmask` is one of them. It allocates nothing and takes no lock.
    unsafe {
        cmd.pre_exec(|| {
            let mut empty: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut empty);
            libc::pthread_sigmask(libc::SIG_SETMASK, &empty, std::ptr::null_mut());
            Ok(())
        });
    }
}

#[cfg(not(unix))]
fn unblock_signals(_cmd: &mut Command) {}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_child_inherits_no_blocked_signal() {
        let mask = |how| unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::sigaddset(&mut set, libc::SIGTERM);
            libc::pthread_sigmask(how, &set, std::ptr::null_mut());
        };
        // not `command`: that one spawns a login shell to learn the PATH, which is far too much
        // work to do beside tests that time themselves
        let mut cmd = Command::new("/bin/sh");
        unblock_signals(&mut cmd);

        mask(libc::SIG_BLOCK);
        // sh dies on the SIGTERM it sends itself; it only reaches the echo when SIGTERM is
        // blocked for it too, which is what git's helpers used to inherit
        let out = cmd.args(["-c", "kill -TERM $$; echo still-here"]).output();
        mask(libc::SIG_UNBLOCK);

        let out = out.expect("sh ran");
        let said = String::from_utf8_lossy(&out.stdout).trim().to_string();
        assert_eq!(said, "", "the child kept this thread's blocked SIGTERM");
    }
}
