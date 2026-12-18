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
