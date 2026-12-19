//! Merge conflicts, as PhpStorm resolves them: a merge, rebase, cherry-pick or revert that stops
//! on conflicts is left in progress ([`gitops`](crate::gitops) no longer aborts it when there
//! are conflicted files), and this module reads that state and finishes it:
//!
//! - [`state`]: what is in progress, the names of the two sides and the conflicted files;
//! - [`versions`]: the base, yours and theirs of a file, for the merge window ([`crate::merge3`]);
//! - [`accept`]: a whole file as one side has it; [`resolve`]: a file as merged by hand;
//! - [`finish`]: continue (commit the merge, the next step of a rebase); [`abort`]: put
//!   everything back as before it started.
//!
//! Merges and rebases only start without uncommitted changes, so aborting loses nothing that
//! was not part of the operation. "Yours" is git's stage 2 (`--ours`), "theirs" stage 3; during
//! a rebase that means the branch rebased onto, and your commit being replayed.
//!
//! All functions block: call them from a background thread.

use std::path::Path;

use serde::Serialize;

use crate::git::{self, FETCH_TIMEOUT};
use crate::gitops::{self, GitDone, GitError, GitErrorKind, Version};
pub use crate::merge3::Side;

/// What stopped half-way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Operation {
    Merge,
    Rebase,
    CherryPick,
    Revert,
}

impl Operation {
    /// The git command, for `--continue` and `--abort`.
    fn command(self) -> &'static str {
        match self {
            Operation::Merge => "merge",
            Operation::Rebase => "rebase",
            Operation::CherryPick => "cherry-pick",
            Operation::Revert => "revert",
        }
    }

    /// "merge", "rebase", "cherry-pick", "revert", for sentences.
    pub fn noun(self) -> &'static str {
        self.command()
    }
}

/// How one side left a conflicted file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SideState {
    Modified,
    /// Not in the base, so both sides added it (or this side did).
    Added,
    Deleted,
}

impl SideState {
    pub fn word(self) -> &'static str {
        match self {
            SideState::Modified => "modified",
            SideState::Added => "added",
            SideState::Deleted => "deleted",
        }
    }
}

/// A file with a conflict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictFile {
    /// Inside the repo, with `/`.
    pub path: String,
    pub ours: SideState,
    pub theirs: SideState,
}

impl ConflictFile {
    /// Both sides have the file, so it can be merged line by line (if it is text).
    pub fn mergeable(&self) -> bool {
        self.ours != SideState::Deleted && self.theirs != SideState::Deleted
    }
}

/// A merge, rebase, cherry-pick or revert in progress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InProgress {
    pub operation: Operation,
    /// "Merging feature/x into main", "Rebasing main onto origin/main (2 of 3)".
    pub title: String,
    /// The left side: "Yours · main", or during a rebase "Already on origin/main".
    pub ours_label: String,
    /// The right side: "Theirs · feature/x", or during a rebase "Your commit abc1234 · Subject".
    pub theirs_label: String,
    /// The files that still have conflicts; empty when they are all resolved.
    pub files: Vec<ConflictFile>,
}

/// The three versions of a conflicted file; `None` where it does not exist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Versions {
    pub base: Option<String>,
    pub ours: Option<String>,
    pub theirs: Option<String>,
}

fn git_path(repo: &Path, name: &str) -> std::path::PathBuf {
    let result = git::run(repo, &["rev-parse", "--git-path", name]);
    repo.join(result.out())
}

fn read_git_file(repo: &Path, name: &str) -> Option<String> {
    std::fs::read_to_string(git_path(repo, name)).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// What is in progress in `repo`, if anything: one git call (and file checks).
pub fn operation(repo: &Path) -> Option<Operation> {
    let names = ["rebase-merge", "rebase-apply", "MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD"];
    let mut args = vec!["rev-parse"];
    for name in names {
        args.extend(["--git-path", name]);
    }
    let result = git::run(repo, &args);
    if !result.ok() {
        return None;
    }
    let found: Vec<bool> = result.stdout.lines().map(|line| repo.join(line.trim()).exists()).collect();
    let at = |ix: usize| found.get(ix).copied().unwrap_or(false);
    // `git am` uses rebase-apply too, with an `applying` file
    let am = at(1) && git_path(repo, "rebase-apply/applying").exists();
    if at(0) || (at(1) && !am) {
        Some(Operation::Rebase)
    } else if at(2) {
        Some(Operation::Merge)
    } else if at(3) {
        Some(Operation::CherryPick)
    } else if at(4) {
        Some(Operation::Revert)
    } else {
        None
    }
}

/// The conflicted files (`git status`), sorted by path.
pub fn conflicted(repo: &Path) -> Vec<ConflictFile> {
    let result = git::run(repo, &["-c", "core.quotePath=false", "status", "--porcelain=v2", "-z", "--untracked-files=no"]);
    if !result.ok() {
        return Vec::new();
    }
    parse_conflicts(&result.stdout)
}

/// The `u` entries of `git status --porcelain=v2 -z`:
/// `u <XY> <sub> <m1> <m2> <m3> <mW> <h1> <h2> <h3> <path>`, where a mode of 0 is a stage that
/// is not there (1 base, 2 yours, 3 theirs).
fn parse_conflicts(out: &str) -> Vec<ConflictFile> {
    let mut files: Vec<ConflictFile> = out
        .split('\0')
        .filter_map(|entry| entry.strip_prefix("u "))
        .filter_map(|rest| {
            let fields: Vec<&str> = rest.splitn(10, ' ').collect();
            let [_, _, base, ours, theirs, _, _, _, _, path] = fields.as_slice() else { return None };
            let gone = |mode: &str| mode.chars().all(|c| c == '0');
            let state = |mode: &str| {
                if gone(mode) {
                    SideState::Deleted
                } else if gone(base) {
                    SideState::Added
                } else {
                    SideState::Modified
                }
            };
            Some(ConflictFile { path: path.to_string(), ours: state(ours), theirs: state(theirs) })
        })
        .collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

fn short(hash: &str) -> &str {
    &hash[..hash.len().min(7)]
}

fn subject(repo: &Path, rev: &str) -> String {
    let text = git::run(repo, &["show", "-s", "--format=%s", rev]).out();
    if text.chars().count() > 60 {
        format!("{}…", text.chars().take(59).collect::<String>())
    } else {
        text
    }
}

/// A commit for people: `abc1234 · Subject`.
fn commit_label(repo: &Path, rev_file: &str) -> Option<(String, String)> {
    let hash = read_git_file(repo, rev_file)?;
    Some((short(&hash).to_string(), format!("{} · {}", short(&hash), subject(repo, &hash))))
}

/// A name for a commit: a branch pointing at it, else its short hash.
fn name_of(repo: &Path, hash: &str) -> String {
    for args in [
        &["for-each-ref", "--format=%(refname:short)", "--points-at", hash, "refs/heads"][..],
        &["for-each-ref", "--format=%(refname:short)", "--points-at", hash, "refs/remotes"][..],
    ] {
        if let Some(name) = git::run(repo, args).out().lines().find(|l| !l.ends_with("/HEAD")) {
            return name.to_string();
        }
    }
    short(hash).to_string()
}

/// The branch merged in, from `MERGE_MSG` ("Merge branch 'x'", "Merge remote-tracking branch
/// 'origin/x'"), else the short hash of `MERGE_HEAD`.
fn merged_name(repo: &Path) -> String {
    let from_message = read_git_file(repo, "MERGE_MSG").and_then(|msg| {
        let first = msg.lines().next()?.to_string();
        let start = first.find('\'')? + 1;
        let end = start + first[start..].find('\'')?;
        Some(first[start..end].to_string())
    });
    from_message.or_else(|| read_git_file(repo, "MERGE_HEAD").map(|h| short(&h).to_string())).unwrap_or_else(|| "the other branch".into())
}

/// What is in progress in `repo` and its conflicted files; `None` when nothing is.
pub fn state(repo: &Path) -> Option<InProgress> {
    let operation = operation(repo)?;
    let branch = git::current_branch(repo).unwrap_or_else(|| "HEAD".into());
    let (title, ours_label, theirs_label) = match operation {
        Operation::Merge => {
            let other = merged_name(repo);
            (format!("Merging {other} into {branch}"), format!("Yours · {branch}"), format!("Theirs · {other}"))
        }
        Operation::Rebase => {
            let dir = if git_path(repo, "rebase-merge").exists() { "rebase-merge" } else { "rebase-apply" };
            let rebased = read_git_file(repo, &format!("{dir}/head-name"))
                .map(|r| r.strip_prefix("refs/heads/").unwrap_or(&r).to_string())
                .unwrap_or_else(|| branch.clone());
            let onto = read_git_file(repo, &format!("{dir}/onto")).map(|h| name_of(repo, &h)).unwrap_or_else(|| "the new base".into());
            let (step, total) = if dir == "rebase-merge" { ("msgnum", "end") } else { ("next", "last") };
            let progress = match (read_git_file(repo, &format!("{dir}/{step}")), read_git_file(repo, &format!("{dir}/{total}"))) {
                (Some(n), Some(of)) => format!(" (commit {n} of {of})"),
                _ => String::new(),
            };
            let theirs = commit_label(repo, "REBASE_HEAD").map(|(_, label)| format!("Your commit {label}")).unwrap_or_else(|| "Your commit".into());
            (format!("Rebasing {rebased} onto {onto}{progress}"), format!("Already on {onto}"), theirs)
        }
        Operation::CherryPick => {
            let (hash, label) = commit_label(repo, "CHERRY_PICK_HEAD").unwrap_or_default();
            (format!("Cherry-picking {hash} into {branch}"), format!("Yours · {branch}"), format!("Cherry-picked {label}"))
        }
        Operation::Revert => {
            let (hash, label) = commit_label(repo, "REVERT_HEAD").unwrap_or_default();
            (format!("Reverting {hash} on {branch}"), format!("Yours · {branch}"), format!("Revert of {label}"))
        }
    };
    Some(InProgress { operation, title, ours_label, theirs_label, files: conflicted(repo) })
}

/// The message for an operation that stopped on conflicts and was left in progress.
pub fn stopped_message(repo: &Path, doing: &str) -> String {
    let files = conflicted(repo).len();
    let what = if files == 1 { "1 file".to_string() } else { format!("{files} files") };
    format!("{doing} stopped on conflicts in {what}. Resolve them, then continue; or abort, which puts everything back as it was.")
}

fn check_path(path: &str) -> Result<(), GitError> {
    if gitops::inside(path) {
        Ok(())
    } else {
        Err(GitError::new(GitErrorKind::Invalid, format!("{path} is not a path inside the repository.")))
    }
}

fn find(repo: &Path, path: &str) -> Result<ConflictFile, GitError> {
    check_path(path)?;
    conflicted(repo)
        .into_iter()
        .find(|f| f.path == path)
        .ok_or_else(|| GitError::new(GitErrorKind::Invalid, format!("{path} has no conflict (any more).")))
}

/// The base, yours and theirs of conflicted `path`. Binary and very large files are an error.
pub fn versions(repo: &Path, path: &str) -> Result<Versions, GitError> {
    find(repo, path)?;
    let stage = |n: &str| gitops::file_text(repo, path, &Version::Rev(format!(":{n}")));
    Ok(Versions { base: stage("1")?, ours: stage("2")?, theirs: stage("3")? })
}

/// Resolves `path` as `side` has it: that version of the file, or the file deleted when that
/// side deleted it. Replaces what is in the file now (the conflict markers, or a half-done
/// merge): only after the user picked it.
pub fn accept(repo: &Path, path: &str, side: Side) -> GitDone {
    let file = find(repo, path)?;
    let (state, flag, name) = match side {
        Side::Ours => (file.ours, "--ours", "yours"),
        Side::Theirs => (file.theirs, "--theirs", "theirs"),
    };
    if state == SideState::Deleted {
        let removed = git::run(repo, &["rm", "--quiet", "--", path]);
        if !removed.ok() {
            return Err(gitops::failure(&removed, "rm", repo));
        }
        return Ok(format!("Resolved {path}: deleted, as in {name}."));
    }
    let checked_out = git::run(repo, &["checkout", flag, "--", path]);
    if !checked_out.ok() {
        return Err(gitops::failure(&checked_out, "checkout", repo));
    }
    add(repo, path)?;
    Ok(format!("Resolved {path} as {name}."))
}

fn add(repo: &Path, path: &str) -> Result<(), GitError> {
    let added = git::run(repo, &["add", "--", path]);
    if added.ok() {
        Ok(())
    } else {
        Err(gitops::failure(&added, "add", repo))
    }
}

/// Writes `text` as the merged `path` and marks it resolved (`git add`).
pub fn resolve(repo: &Path, path: &str, text: &str) -> GitDone {
    find(repo, path)?;
    let full = repo.join(path);
    if std::fs::symlink_metadata(&full).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(GitError::new(GitErrorKind::Invalid, format!("{path} is a link; resolve it in a terminal.")));
    }
    crate::files::write_text(&full, text).map_err(|e| GitError::new(GitErrorKind::Other, e))?;
    add(repo, path)?;
    Ok(format!("Resolved {path}."))
}

/// Continues what is in progress once every conflict is resolved: commits the merge, or goes
/// on with the rebase (cherry-pick, revert). A rebase can stop again on the conflicts of a later
/// commit ([`GitErrorKind::Conflict`], left in progress). A step that the resolution left empty
/// (its changes were there already) is skipped, as git suggests.
pub fn finish(repo: &Path) -> GitDone {
    let Some(operation) = operation(repo) else {
        return Err(GitError::new(GitErrorKind::Invalid, "No merge, rebase, cherry-pick or revert is in progress here."));
    };
    let left = conflicted(repo).len();
    if left > 0 {
        let what = if left == 1 { "1 file still has".to_string() } else { format!("{left} files still have") };
        return Err(GitError::new(GitErrorKind::Invalid, format!("{what} conflicts. Resolve them first.")));
    }
    let title = state(repo).map(|s| s.title).unwrap_or_default();
    let env = [("GIT_EDITOR", "true")];
    let mut skipped = 0;
    let mut args: Vec<&str> = match operation {
        Operation::Merge => vec!["commit", "--no-edit"],
        _ => vec!["-c", "core.editor=true", operation.command(), "--continue"],
    };
    // a rebase can have several empty steps in a row; each round handles one
    for _ in 0..1000 {
        let result = git::run_with_env(repo, FETCH_TIMEOUT, &args, &env);
        if result.ok() && self::operation(repo).is_none() {
            let done = match operation {
                Operation::Merge => "Merge committed.".to_string(),
                Operation::Rebase => "Rebase finished.".to_string(),
                Operation::CherryPick => "Cherry-pick committed.".to_string(),
                Operation::Revert => "Revert committed.".to_string(),
            };
            return Ok(if skipped > 0 { format!("{done} {skipped} step(s) that changed nothing were skipped.") } else { done });
        }
        if self::operation(repo).is_none() {
            return Err(gitops::failure(&result, operation.command(), repo));
        }
        if !conflicted(repo).is_empty() {
            return Err(GitError::new(GitErrorKind::Conflict, stopped_message(repo, &title)));
        }
        let output = format!("{}\n{}", result.stderr, result.stdout).to_lowercase();
        let empty = output.contains("nothing to commit") || output.contains("nothing left to stage") || output.contains("is now empty") || output.contains("no changes");
        if result.ok() || (operation != Operation::Merge && empty) {
            // a step without changes: skip it and go on
            if !result.ok() {
                skipped += 1;
                args = vec!["-c", "core.editor=true", operation.command(), "--skip"];
            } else {
                args = vec!["-c", "core.editor=true", operation.command(), "--continue"];
            }
            continue;
        }
        return Err(gitops::failure(&result, operation.command(), repo));
    }
    Err(GitError::new(GitErrorKind::Other, "The rebase did not finish. Look at it in a terminal."))
}

/// Aborts what is in progress: the branch and the files go back to how they were before it.
pub fn abort(repo: &Path) -> GitDone {
    let Some(operation) = operation(repo) else {
        return Err(GitError::new(GitErrorKind::Invalid, "No merge, rebase, cherry-pick or revert is in progress here."));
    };
    let result = git::run(repo, &[operation.command(), "--abort"]);
    if !result.ok() {
        return Err(gitops::failure(&result, &format!("{} --abort", operation.command()), repo));
    }
    Ok(format!("The {} was aborted; everything is as it was before.", operation.noun()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn git_ok(dir: &Path, args: &[&str]) {
        let result = git::run(dir, args);
        assert!(result.ok(), "git {args:?}: {}", result.message());
    }

    fn repo() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("repo");
        std::fs::create_dir(&dir).unwrap();
        git_ok(&dir, &["init", "-q", "-b", "main"]);
        git_ok(&dir, &["config", "user.email", "t@example.com"]);
        git_ok(&dir, &["config", "user.name", "T"]);
        git_ok(&dir, &["config", "commit.gpgsign", "false"]);
        (tmp, dir)
    }

    fn commit(dir: &Path, file: &str, text: &str, message: &str) {
        std::fs::write(dir.join(file), text).unwrap();
        git_ok(dir, &["add", "-A"]);
        git_ok(dir, &["commit", "-q", "-m", message]);
    }

    /// main and feature both change line 2 of a.txt; feature also deletes b.txt, main edits it.
    fn diverged() -> (tempfile::TempDir, PathBuf) {
        let (tmp, dir) = repo();
        std::fs::write(dir.join("b.txt"), "b\n").unwrap();
        commit(&dir, "a.txt", "1\n2\n3\n", "base");
        git_ok(&dir, &["switch", "-q", "-c", "feature"]);
        git_ok(&dir, &["rm", "-q", "b.txt"]);
        commit(&dir, "a.txt", "1\ntheirs\n3\n", "feature change");
        git_ok(&dir, &["switch", "-q", "main"]);
        std::fs::write(dir.join("b.txt"), "b changed\n").unwrap();
        commit(&dir, "a.txt", "1\nours\n3\n", "main change");
        (tmp, dir)
    }

    #[test]
    fn merge_stops_on_conflicts_and_resolves() {
        let (_tmp, dir) = diverged();
        let error = gitops::merge_branch(&dir, "feature").unwrap_err();
        assert_eq!(error.kind, GitErrorKind::Conflict, "{}", error.message);
        assert!(error.message.contains("2 files"), "{}", error.message);
        let now = state(&dir).expect("merge in progress");
        assert_eq!(now.operation, Operation::Merge);
        assert_eq!(now.title, "Merging feature into main");
        assert_eq!(now.theirs_label, "Theirs · feature");
        assert_eq!(now.files.len(), 2);
        let b = &now.files.iter().find(|f| f.path == "b.txt").unwrap();
        assert_eq!((b.ours, b.theirs), (SideState::Modified, SideState::Deleted));
        assert!(!b.mergeable());

        let v = versions(&dir, "a.txt").unwrap();
        assert_eq!(v.base.as_deref(), Some("1\n2\n3\n"));
        assert_eq!(v.ours.as_deref(), Some("1\nours\n3\n"));
        assert_eq!(v.theirs.as_deref(), Some("1\ntheirs\n3\n"));

        assert_eq!(finish(&dir).unwrap_err().kind, GitErrorKind::Invalid);
        resolve(&dir, "a.txt", "1\nours\ntheirs\n3\n").unwrap();
        accept(&dir, "b.txt", Side::Theirs).unwrap();
        assert!(!dir.join("b.txt").exists());
        assert!(state(&dir).unwrap().files.is_empty());
        finish(&dir).unwrap();
        assert!(operation(&dir).is_none());
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "1\nours\ntheirs\n3\n");
        // a merge commit with two parents
        assert_eq!(git::run(&dir, &["show", "-s", "--format=%P", "HEAD"]).out().split_whitespace().count(), 2);
    }

    #[test]
    fn abort_puts_everything_back() {
        let (_tmp, dir) = diverged();
        let head = git::head(&dir);
        gitops::merge_branch(&dir, "feature").unwrap_err();
        abort(&dir).unwrap();
        assert!(operation(&dir).is_none());
        assert_eq!(git::head(&dir), head);
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "1\nours\n3\n");
        assert_eq!(abort(&dir).unwrap_err().kind, GitErrorKind::Invalid);
    }

    #[test]
    fn rebase_continues_skips_empty_steps_and_stops_again() {
        let (_tmp, dir) = repo();
        commit(&dir, "a.txt", "1\n2\n3\n", "base");
        git_ok(&dir, &["switch", "-q", "-c", "feature"]);
        commit(&dir, "a.txt", "1\nf1\n3\n", "f1");
        commit(&dir, "a.txt", "1\nf2\n3\n", "f2");
        git_ok(&dir, &["switch", "-q", "main"]);
        commit(&dir, "a.txt", "1\nm\n3\n", "m");
        git_ok(&dir, &["switch", "-q", "feature"]);

        let error = gitops::rebase_onto(&dir, "main").unwrap_err();
        assert_eq!(error.kind, GitErrorKind::Conflict, "{}", error.message);
        let s = state(&dir).unwrap();
        assert_eq!(s.operation, Operation::Rebase);
        assert!(s.title.starts_with("Rebasing feature onto main"), "{}", s.title);
        assert!(s.theirs_label.contains("f1"), "{}", s.theirs_label);
        // keep main's line: the first commit becomes empty and is skipped; the second conflicts
        accept(&dir, "a.txt", Side::Ours).unwrap();
        let error = finish(&dir).unwrap_err();
        assert_eq!(error.kind, GitErrorKind::Conflict, "{}", error.message);
        assert!(state(&dir).unwrap().theirs_label.contains("f2"));
        accept(&dir, "a.txt", Side::Theirs).unwrap();
        finish(&dir).unwrap();
        assert!(operation(&dir).is_none());
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "1\nf2\n3\n");
        assert_eq!(git::run(&dir, &["rev-list", "--count", "main..feature"]).out(), "1");
    }

    #[test]
    fn parses_stages() {
        let out = "u UU N... 100644 100644 100644 100644 h1 h2 h3 src/a b.txt\0u AA N... 000000 100644 100644 100644 h1 h2 h3 new.txt\0u DU N... 100644 000000 100644 100644 h1 h2 h3 gone.txt\0";
        let files = parse_conflicts(out);
        assert_eq!(files[0], ConflictFile { path: "gone.txt".into(), ours: SideState::Deleted, theirs: SideState::Modified });
        assert_eq!(files[1], ConflictFile { path: "new.txt".into(), ours: SideState::Added, theirs: SideState::Added });
        assert_eq!(files[2].path, "src/a b.txt");
    }
}
