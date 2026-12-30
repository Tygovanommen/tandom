//! Helpers for the tests: git in a scratch repo, files, a first commit.

use std::fs;
use std::path::Path;

/// Runs git in `dir` and returns its trimmed stdout; fails the test when git fails.
pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
    let r = crate::git::run(dir, args);
    assert!(r.ok(), "git {args:?} in {}: {}", dir.display(), r.message());
    r.out()
}

/// Writes a file, making the folders above it.
pub(crate) fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A new repo in `dir` (made when missing) on `branch`, with a user name and email.
pub(crate) fn init_repo(dir: &Path, branch: &str) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", branch]);
    git(dir, &["config", "user.name", "t"]);
    git(dir, &["config", "user.email", "t@t"]);
}

/// Commits everything in the work tree, also in a repo without a user name and email.
pub(crate) fn commit_all(dir: &Path, message: &str) {
    git(dir, &["add", "-A"]);
    git(dir, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", message]);
}

/// Writes a program that can be run at once. Another process writes it: a test that starts a program
/// at the same moment would give that one our file, still open for writing, and Linux refuses to run
/// such a file ("Text file busy").
#[cfg(unix)]
pub(crate) fn write_program(path: &Path, script: &str) {
    use std::io::Write as _;
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut writer = std::process::Command::new("/bin/sh")
        .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh"])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    writer.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
    assert!(writer.wait().unwrap().success(), "{}", path.display());
}
