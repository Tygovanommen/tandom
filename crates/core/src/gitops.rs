//! The git menu: fetch, pull, push, commit, branches. Everything runs through the git runner
//! of `git.rs` (no credential prompts, timeouts) and only ever adds to a repository:
//!
//! - nothing here passes `--force`, resets, cleans, stashes or checks out over local changes;
//! - `pull` only fast-forwards; rebasing is a separate, explicit call;
//! - `switch_branch` lets git refuse when local changes are in the way and reports that;
//! - merging and rebasing (Update Project, "Merge into current", "Rebase onto") refuse to start
//!   with uncommitted changes. When they stop on conflicts they are left in progress for the
//!   user to resolve or abort ([`crate::conflicts`]); aborting puts the checkout back exactly as
//!   it was, as there were no local changes to lose. When they stop for another reason they are
//!   aborted at once;
//! - deleting a branch uses `git branch -d` (never `-D`) and never touches the current branch.
//!
//! The one exception is [`rollback`], which throws away local changes of the given files on
//! purpose (PhpStorm's "Rollback"). The UI must only call it after the user confirmed, with the
//! file names in front of them.
//!
//! All functions block (network, disk): call them from a background thread.

use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::git::{self, current_branch, GitResult, FETCH_TIMEOUT};

/// Hooks (formatters, tests) can make a commit slow.
const COMMIT_TIMEOUT: Duration = git::CHANGE_TIMEOUT;

/// Why a git menu action did not work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitErrorKind {
    /// `pull` could not fast-forward: the branch and its upstream both have new commits.
    /// The UI offers "Pull with rebase".
    CannotFastForward,
    /// git needs a user name, password, passphrase or host key confirmation that it can not ask
    /// for here.
    Credentials,
    /// The branch has no upstream to pull from, or the repository has no remote to push to.
    NoUpstream,
    /// Local changes are in the way (switching branch, pulling with rebase).
    LocalChanges,
    /// A merge, rebase, cherry-pick or revert stopped on conflicts and is in progress: the UI
    /// offers to resolve them ([`crate::conflicts`]). Can also mean it could not be undone.
    Conflict,
    /// The remote has commits this branch does not have (a push was rejected).
    Rejected,
    /// Nothing to do (commit without changes), or bad input (empty message, bad branch name).
    Invalid,
    Other,
}

/// A failed action: a message for the user (git's own text, plus a hint when there is one).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitError {
    pub kind: GitErrorKind,
    pub message: String,
}

impl GitError {
    pub(crate) fn new(kind: GitErrorKind, message: impl Into<String>) -> Self {
        GitError { kind, message: message.into() }
    }
}

impl std::fmt::Display for GitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// One line for the user about what was done, e.g. "Already up to date.".
pub type GitDone = Result<String, GitError>;

/// True when git's output says it wanted to ask for a login or could not log in.
pub fn is_credential_failure(output: &str) -> bool {
    let text = output.to_lowercase();
    [
        "terminal prompts disabled",
        "could not read username",
        "could not read password",
        "authentication failed",
        "permission denied (publickey",
        "host key verification failed",
        "could not read from remote repository",
        "invalid credentials",
        "logon failed",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

/// The hint added to a credential failure: git can not ask for a password from this app.
pub fn credential_hint(command: &str, repo: &Path) -> String {
    format!(
        "git could not sign in and can not ask for a password here. Run `git {command}` once in a terminal in {} to sign in; after that it works from this menu.",
        repo.display()
    )
}

/// Turns a failed git call into an error for the user. `command` is what to run in a terminal.
pub(crate) fn failure(result: &GitResult, command: &str, repo: &Path) -> GitError {
    let output = format!("{}\n{}", result.stderr, result.stdout);
    let text = output.to_lowercase();
    let message = result.message();
    if result.code.is_none() {
        return GitError::new(
            GitErrorKind::Other,
            format!("git {command} did not finish in time and was stopped. If it waits for a password, run it once in a terminal in {}.", repo.display()),
        );
    }
    if is_credential_failure(&output) {
        return GitError::new(GitErrorKind::Credentials, format!("{message}\n{}", credential_hint(command, repo)));
    }
    let kind = if text.contains("not possible to fast-forward") || text.contains("divergent branches") {
        GitErrorKind::CannotFastForward
    } else if text.contains("no tracking information")
        || text.contains("has no upstream branch")
        || text.contains("no configured push destination")
        || text.contains("no such remote")
    {
        GitErrorKind::NoUpstream
    } else if text.contains("would be overwritten")
        || text.contains("you have unstaged changes")
        || text.contains("your index contains uncommitted changes")
        || text.contains("please commit your changes or stash them")
    {
        GitErrorKind::LocalChanges
    } else if text.contains("[rejected]") {
        // Not "failed to push some refs": git also ends with that when a hook or the server refused.
        GitErrorKind::Rejected
    } else {
        GitErrorKind::Other
    };
    GitError::new(kind, message)
}

pub(crate) fn upstream(repo: &Path) -> Option<String> {
    let result = git::run(repo, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"]);
    Some(result.out()).filter(|name| result.ok() && !name.is_empty())
}

pub(crate) fn count(repo: &Path, range: &str) -> Option<u32> {
    let result = git::run(repo, &["rev-list", "--count", range]);
    result.ok().then(|| result.out().parse().ok()).flatten()
}

fn plural(n: u32, one: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {one}s")
    }
}

/// `git fetch --all --prune`: updates what is known about the remotes, changes no local branch
/// and no file.
pub fn fetch(repo: &Path) -> GitDone {
    if git::remotes(repo).is_empty() {
        return Err(GitError::new(GitErrorKind::NoUpstream, "This repository has no remote to fetch from."));
    }
    let result = git::run_timeout(repo, FETCH_TIMEOUT, &["fetch", "--all", "--prune"]);
    if !result.ok() {
        return Err(failure(&result, "fetch", repo));
    }
    Ok(match upstream(repo).and_then(|_| count(repo, "HEAD..@{upstream}")) {
        Some(0) | None => "Fetched. Nothing new for this branch.".to_string(),
        Some(behind) => format!("Fetched. {} to pull.", plural(behind, "commit")),
    })
}

/// `git pull --ff-only`, or `git pull --rebase` when `rebase` is set.
///
/// Without `rebase` nothing is ever merged or rewritten: when the branch and its upstream both
/// have new commits the result is [`GitErrorKind::CannotFastForward`] and nothing changed.
/// With `rebase`, local commits are replayed on top of the upstream; if that stops on
/// conflicts the rebase is left in progress to resolve or abort ([`GitErrorKind::Conflict`]).
/// git itself refuses to rebase with uncommitted changes ([`GitErrorKind::LocalChanges`]).
pub fn pull(repo: &Path, rebase: bool) -> GitDone {
    if let Some(operation) = crate::conflicts::operation(repo) {
        return Err(GitError::new(
            GitErrorKind::Invalid,
            format!("A {} is in progress here. Continue or abort it in the Commit view first.", operation.noun()),
        ));
    }
    let args: &[&str] = if rebase { &["pull", "--rebase"] } else { &["pull", "--ff-only"] };
    // without --rebase nothing can stop half-way
    let stopped: fn(&Path) -> bool = if rebase { rebase_in_progress } else { |_| false };
    let (before, after) = match run_undoable(repo, COMMIT_TIMEOUT, args, "rebase", stopped) {
        Undoable::Done { before, after } if before == after => return Ok("Already up to date.".to_string()),
        Undoable::Done { before, after } => (before.unwrap_or_default(), after.unwrap_or_default()),
        Undoable::Conflicts => return Err(GitError::new(GitErrorKind::Conflict, crate::conflicts::stopped_message(repo, "The rebase"))),
        Undoable::Stopped { undone: Ok(()), .. } => {
            return Err(GitError::new(GitErrorKind::Other, "The rebase stopped and was undone; your branch is as it was."));
        }
        Undoable::Stopped { undone: Err(message), .. } => {
            return Err(GitError::new(
                GitErrorKind::Conflict,
                format!("The rebase stopped and could not be undone ({message}). Finish it in a terminal: `git rebase --continue` or `git rebase --abort`."),
            ));
        }
        Undoable::Failed { result, .. } => {
            let mut error = failure(&result, if rebase { "pull --rebase" } else { "pull" }, repo);
            if error.kind == GitErrorKind::CannotFastForward {
                error.message =
                    "Your branch and the remote both have new commits, so it can not be fast-forwarded. Nothing was changed.".to_string();
            }
            return Err(error);
        }
    };
    let pulled = count(repo, &format!("{before}..{after}")).unwrap_or(0);
    Ok(if rebase {
        format!("Pulled with rebase ({}).", plural(pulled, "new commit"))
    } else {
        format!("Pulled {}.", plural(pulled, "commit"))
    })
}

pub(crate) fn rebase_in_progress(repo: &Path) -> bool {
    ["rebase-merge", "rebase-apply"].iter().any(|name| {
        let dir = git::run(repo, &["rev-parse", "--git-path", name]);
        dir.ok() && repo.join(dir.out()).exists()
    })
}

/// `git push`; when the branch has no upstream yet, `git push -u origin <branch>` (the first
/// remote when there is no `origin`). Never forces: a push the remote rejects is reported
/// ([`GitErrorKind::Rejected`]) and nothing changes.
pub fn push(repo: &Path) -> GitDone {
    let Some(branch) = current_branch(repo) else {
        return Err(GitError::new(GitErrorKind::Invalid, "HEAD is not on a branch (detached), so there is nothing to push."));
    };
    let result = match upstream(repo) {
        Some(_) => {
            let ahead = count(repo, "@{upstream}..HEAD");
            if ahead == Some(0) {
                return Ok("Nothing to push.".to_string());
            }
            let result = git::run_timeout(repo, FETCH_TIMEOUT, &["push"]);
            if result.ok() {
                return Ok(match ahead {
                    Some(n) => format!("Pushed {} of {branch}.", plural(n, "commit")),
                    None => format!("Pushed {branch}."),
                });
            }
            result
        }
        None => {
            let remotes = git::remotes(repo);
            let Some(remote) = remotes.iter().find(|r| *r == "origin").or(remotes.first()) else {
                return Err(GitError::new(GitErrorKind::NoUpstream, "This repository has no remote to push to."));
            };
            let result = git::run_timeout(repo, FETCH_TIMEOUT, &["push", "-u", remote, &branch]);
            if result.ok() {
                return Ok(format!("Pushed {branch} to {remote} (new remote branch)."));
            }
            result
        }
    };
    Err(push_failure(&result, repo, "The remote has commits you do not have. Pull first, then push again."))
}

/// A failed push, with what to do about it: `behind` when the remote has commits this branch lacks.
fn push_failure(result: &GitResult, repo: &Path, behind: &str) -> GitError {
    let mut error = failure(result, "push", repo);
    let hint = if error.kind == GitErrorKind::Rejected {
        behind
    } else if result.stderr.contains("without `workflow` scope") {
        "Your GitHub login may not change workflow files. Sign in again in Settings → Git accounts, then push again."
    } else {
        return error;
    };
    error.message = format!("{}\n{hint}", error.message);
    error
}

/// Commits exactly `paths` (relative to `repo`, as [`crate::git::FileChange::path`] gives them)
/// with `message`.
///
/// What happens to the index:
/// - each ticked path is staged as it is on disk now (`git add -A -- <path>`): modified,
///   new/untracked (a whole untracked folder when the path ends in `/`) or deleted;
/// - the commit is made with `git commit --only -- <paths>`, so it holds those paths and nothing
///   else. Whatever else was staged before stays staged, and unticked files keep their changes
///   in the working tree; nothing is unstaged or reverted;
/// - a ticked rename also commits the removal of the old name;
/// - commit hooks run as usual; when one fails its output is the error.
///
/// Paths are taken literally (no glob patterns).
pub fn commit(repo: &Path, paths: &[String], message: &str) -> GitDone {
    commit_inner(repo, paths, message, false)
}

/// Like [`commit`], but replaces the last commit (`git commit --amend`): the ticked paths are
/// added to it and its message becomes `message`. With no paths only the message changes.
///
/// Refused ([`GitErrorKind::Invalid`]) when the last commit is already on a remote: amending it
/// would make the next push be rejected, and this app never forces a push.
pub fn amend(repo: &Path, paths: &[String], message: &str) -> GitDone {
    if !git::ref_ok(repo, "HEAD") {
        return Err(GitError::new(GitErrorKind::Invalid, "There is no commit to amend yet."));
    }
    if head_is_pushed(repo) {
        return Err(GitError::new(
            GitErrorKind::Invalid,
            "The last commit is already pushed. Amending it would rewrite pushed history, so make a new commit instead.",
        ));
    }
    commit_inner(repo, paths, message, true)
}

/// True when the commit HEAD points to is on a remote branch.
pub fn head_is_pushed(repo: &Path) -> bool {
    let result = git::run(repo, &["branch", "-r", "--contains", "HEAD"]);
    result.ok() && !result.out().is_empty()
}

/// The full message of the last commit, for "Amend".
pub fn last_commit_message(repo: &Path) -> Option<String> {
    let result = git::run(repo, &["log", "-1", "--format=%B"]);
    Some(result.out()).filter(|m| result.ok() && !m.is_empty())
}

/// A ticked file of which only some changes go into the commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartialFile {
    /// As in `paths` of [`commit_partial`].
    pub path: String,
    /// The change blocks (of HEAD against the file on disk, as [`file_diff`] gives them) the
    /// user left out.
    pub excluded: Vec<crate::diff::Change>,
    /// All change blocks the user saw when choosing. The commit is refused when the file's
    /// changes are no longer these (edited since), so nothing unseen goes in.
    pub seen: Vec<crate::diff::Change>,
}

/// Refuses what a part of a change can not be taken from: a symlink (its text is a path).
fn refuse_link(repo: &Path, path: &str) -> Result<(), GitError> {
    if std::fs::symlink_metadata(repo.join(path)).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(GitError::new(GitErrorKind::Invalid, format!("{path} is a link: take all of its change or none of it.")));
    }
    Ok(())
}

/// [`commit`] or [`amend`] in which the files of `partial` (each also in `paths`) only get the
/// change blocks that are not excluded; the rest stays in the working tree as a local change.
/// With no `partial` this is just [`commit`] / [`amend`].
///
/// The commit is made from an index of its own (HEAD plus the ticked changes, under
/// `GIT_INDEX_FILE`), so hooks run as usual and whatever else was staged stays staged. After
/// it, the real index takes the committed version of the committed paths. Refused while a
/// merge is in progress, and when a partly ticked file changed since its diff was read (the
/// blocks would no longer be the ones the user chose).
pub fn commit_partial(repo: &Path, paths: &[String], partial: &[PartialFile], message: &str, amend: bool) -> GitDone {
    if let Some(operation) = crate::conflicts::operation(repo) {
        return Err(GitError::new(
            GitErrorKind::Invalid,
            format!("A {} is in progress here: resolve its conflicts, then use Continue at the top of the Commit view (or Abort).", operation.noun()),
        ));
    }
    if partial.is_empty() {
        return if amend { self::amend(repo, paths, message) } else { commit(repo, paths, message) };
    }
    let message = message.trim();
    if message.is_empty() {
        return Err(GitError::new(GitErrorKind::Invalid, "Write a commit message first."));
    }
    let has_head = git::ref_ok(repo, "HEAD");
    if amend && !has_head {
        return Err(GitError::new(GitErrorKind::Invalid, "There is no commit to amend yet."));
    }
    if amend && head_is_pushed(repo) {
        return Err(GitError::new(
            GitErrorKind::Invalid,
            "The last commit is already pushed. Amending it would rewrite pushed history, so make a new commit instead.",
        ));
    }
    if git::ref_ok(repo, "MERGE_HEAD") {
        return Err(GitError::new(
            GitErrorKind::Invalid,
            "A merge is in progress: commit all of its files, or finish the merge first. Parts of files can not be committed during a merge.",
        ));
    }

    // The text of each partly ticked file as it goes into the commit; `None`: nothing of it.
    let mut contents: Vec<(&PartialFile, String)> = Vec::new();
    for file in partial {
        if !paths.contains(&file.path) {
            continue;
        }
        refuse_link(repo, &file.path)?;
        let head = file_text(repo, &file.path, &Version::Rev("HEAD".into()))?;
        let Some(work) = file_text(repo, &file.path, &Version::WorkTree)? else {
            return Err(GitError::new(GitErrorKind::Invalid, format!("{} is deleted: commit all of it or none of it.", file.path)));
        };
        let diff = crate::diff::diff_versions(&file.path, head.as_deref(), Some(&work));
        let changed = !file.seen.is_empty() && file.seen != diff.changes;
        if changed || file.excluded.iter().any(|change| !diff.changes.contains(change)) {
            return Err(GitError::new(
                GitErrorKind::Invalid,
                format!("{} changed since you picked its changes. Look at its diff again, then commit.", file.path),
            ));
        }
        if diff.changes.iter().all(|change| file.excluded.contains(change)) {
            continue;
        }
        let text = crate::diff::partial_text(head.as_deref().unwrap_or(""), &work, &diff.changes, |c| !file.excluded.contains(c));
        contents.push((file, text));
    }
    // Files with every change left out are not committed at all.
    let whole: Vec<String> = paths.iter().filter(|p| !partial.iter().any(|f| &f.path == *p)).cloned().collect();
    let committed: Vec<String> = whole.iter().cloned().chain(contents.iter().map(|(f, _)| f.path.clone())).collect();
    if committed.is_empty() {
        return Err(GitError::new(GitErrorKind::Invalid, "Every change of the ticked files is unticked: there is nothing to commit."));
    }

    // own names per commit, so two commits at once in one repo do not share them
    static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let tag = format!("{}-{}", std::process::id(), COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let index = git_path(repo, &format!("tandom-commit-index-{tag}"));
    let blob = git_path(repo, &format!("tandom-commit-blob-{tag}"));
    let index_text = index.to_string_lossy().into_owned();
    let env = [("GIT_INDEX_FILE", index_text.as_str())];
    let run = |args: &[&str]| git::run_with_env(repo, git::DEFAULT_TIMEOUT, args, &env);
    let _ = std::fs::remove_file(&index);
    let result = (|| -> GitDone {
        if has_head {
            let read = run(&["read-tree", "HEAD"]);
            if !read.ok() {
                return Err(failure(&read, "read-tree", repo));
            }
        }
        // whole files: as `commit` stages them, with the old name of a rename
        let mut all = whole.clone();
        for (new, old) in staged_renames(repo) {
            if whole.contains(&new) && !all.contains(&old) {
                all.push(old);
            }
        }
        let tracked = run(&[&["--literal-pathspecs", "ls-files", "-z", "--"], refs(&all).as_slice()].concat());
        let tracked: Vec<&str> = tracked.stdout.split('\0').filter(|p| !p.is_empty()).collect();
        let to_add: Vec<&str> = all
            .iter()
            .map(String::as_str)
            .filter(|path| {
                let plain = path.trim_end_matches('/');
                repo.join(plain).symlink_metadata().is_ok()
                    || tracked.iter().any(|t| *t == plain || t.strip_prefix(plain).is_some_and(|rest| rest.starts_with('/')))
            })
            .collect();
        if !to_add.is_empty() {
            let added = run(&[&["--literal-pathspecs", "add", "-A", "--"], to_add.as_slice()].concat());
            if !added.ok() {
                return Err(failure(&added, "add", repo));
            }
        }
        // partly ticked files: their own text as a blob, filtered as `git add` would
        for (file, text) in &contents {
            std::fs::write(&blob, text).map_err(|e| GitError::new(GitErrorKind::Other, format!("Could not write a temporary file: {e}")))?;
            let blob_text = blob.to_string_lossy().into_owned();
            let hashed = git::run(repo, &["hash-object", "-w", &format!("--path={}", file.path), &blob_text]);
            if !hashed.ok() {
                return Err(failure(&hashed, "hash-object", repo));
            }
            let mode = file_mode(repo, &file.path);
            let info = format!("{mode},{},{}", hashed.out(), file.path);
            let updated = run(&["update-index", "--add", "--cacheinfo", &info]);
            if !updated.ok() {
                return Err(failure(&updated, "update-index", repo));
            }
        }
        let mut args = vec!["commit"];
        if amend {
            args.push("--amend");
        }
        args.extend(["-m", message]);
        let result = git::run_with_env(repo, COMMIT_TIMEOUT, &args, &env);
        if !result.ok() {
            return Err(commit_failure(&result, repo));
        }
        Ok(String::new())
    })();
    let _ = std::fs::remove_file(&index);
    // a git that was stopped (timeout) leaves its lock
    let _ = std::fs::remove_file(index.with_file_name(format!("tandom-commit-index-{tag}.lock")));
    let _ = std::fs::remove_file(&blob);
    result?;
    // The real index: the committed paths as they are in the new HEAD, so what was left out
    // shows as a change again (and nothing committed shows as staged backwards).
    let mut reset = vec!["--literal-pathspecs", "reset", "-q", "--"];
    reset.extend(committed.iter().map(String::as_str));
    let _ = git::run(repo, &reset);
    let short = git::run(repo, &["rev-parse", "--short", "HEAD"]).out();
    let subject = message.lines().next().unwrap_or_default();
    let parts = if contents.is_empty() { String::new() } else { format!(", {} of them in part", contents.len()) };
    if amend {
        return Ok(format!("Amended the last commit ({short}): {subject}"));
    }
    Ok(format!("Committed {}{parts} ({short}): {subject}", plural(committed.len() as u32, "file")))
}

/// Undoes one change block of `path` in the working tree: the lines of `change` (from
/// [`file_diff`] of HEAD against the file on disk) go back to what HEAD has, everything else in
/// the file stays as it is. Refused when the file changed since the diff was read.
pub fn revert_change(repo: &Path, path: &str, change: &crate::diff::Change) -> GitDone {
    refuse_link(repo, path)?;
    let head = file_text(repo, path, &Version::Rev("HEAD".into()))?;
    if head.is_none() {
        return Err(GitError::new(GitErrorKind::Invalid, format!("{path} is new: Rollback deletes it, after asking.")));
    }
    let Some(work) = file_text(repo, path, &Version::WorkTree)? else {
        return Err(GitError::new(GitErrorKind::Invalid, format!("{path} is not on disk.")));
    };
    let diff = crate::diff::diff_versions(path, head.as_deref(), Some(&work));
    if !diff.changes.contains(change) {
        return Err(GitError::new(GitErrorKind::Invalid, format!("{path} changed in the meantime. Look at its diff again.")));
    }
    let text = crate::diff::reverted_text(head.as_deref().unwrap_or(""), &work, &diff.changes, |c| c == change);
    crate::files::write_text(&repo.join(path), &text).map_err(|e| GitError::new(GitErrorKind::Other, e))?;
    Ok(format!("Reverted a change in {path}."))
}

/// A path in the repo's git folder (for a worktree: its own one), absolute.
fn git_path(repo: &Path, name: &str) -> PathBuf {
    let found = git::run(repo, &["rev-parse", "--git-path", name]).out();
    let path = PathBuf::from(found);
    if path.is_absolute() {
        path
    } else {
        repo.join(path)
    }
}

/// The file mode for the index: as in HEAD, else executable or not as on disk.
fn file_mode(repo: &Path, path: &str) -> String {
    let listed = git::run(repo, &["--literal-pathspecs", "ls-tree", "HEAD", "--", path]).out();
    if let Some(mode) = listed.split_whitespace().next().filter(|mode| mode.starts_with("100")) {
        return mode.to_string();
    }
    use std::os::unix::fs::PermissionsExt;
    if std::fs::metadata(repo.join(path)).is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0) {
        return "100755".into();
    }
    "100644".into()
}

/// The error of a failed `git commit`, in words for the user.
fn commit_failure(result: &GitResult, repo: &Path) -> GitError {
    let text = format!("{}\n{}", result.stdout, result.stderr).to_lowercase();
    if text.contains("nothing to commit") || text.contains("no changes added to commit") || text.contains("nothing added to commit") {
        return GitError::new(GitErrorKind::Invalid, "There is nothing to commit in the ticked files.");
    }
    if text.contains("please tell me who you are") || text.contains("unable to auto-detect email") {
        return GitError::new(
            GitErrorKind::Invalid,
            "git does not know your name and email yet. Run `git config --global user.name \"Your Name\"` and `git config --global user.email you@example.com` in a terminal.",
        );
    }
    failure(result, "commit", repo)
}

fn commit_inner(repo: &Path, paths: &[String], message: &str, amend: bool) -> GitDone {
    let message = message.trim();
    if message.is_empty() {
        return Err(GitError::new(GitErrorKind::Invalid, "Write a commit message first."));
    }
    if paths.is_empty() && !amend {
        return Err(GitError::new(GitErrorKind::Invalid, "Tick at least one file to commit."));
    }
    let mut all: Vec<String> = paths.to_vec();
    // The old name of a staged rename belongs to the same change.
    for (new, old) in staged_renames(repo) {
        if paths.contains(&new) && !all.contains(&old) {
            all.push(old);
        }
    }
    // A path that is gone from disk and from the index (a removal that is already staged, the
    // old name of a rename) has nothing left to stage; `git add` would reject it.
    let tracked = git::run(repo, &[&["--literal-pathspecs", "ls-files", "-z", "--"], refs(&all).as_slice()].concat());
    let tracked: Vec<&str> = tracked.stdout.split('\0').filter(|p| !p.is_empty()).collect();
    let to_add: Vec<&str> = all
        .iter()
        .map(String::as_str)
        .filter(|path| {
            let plain = path.trim_end_matches('/');
            repo.join(plain).symlink_metadata().is_ok()
                || tracked.iter().any(|t| *t == plain || t.strip_prefix(plain).is_some_and(|rest| rest.starts_with('/')))
        })
        .collect();
    if !to_add.is_empty() {
        let added = git::run(repo, &[&["--literal-pathspecs", "add", "-A", "--"], to_add.as_slice()].concat());
        if !added.ok() {
            return Err(failure(&added, "add", repo));
        }
    }
    let mut args = vec!["--literal-pathspecs", "commit", "--only"];
    if amend {
        args.push("--amend");
    }
    args.extend(["-m", message, "--"]);
    args.extend(all.iter().map(String::as_str));
    let result = git::run_timeout(repo, COMMIT_TIMEOUT, &args);
    if !result.ok() {
        return Err(commit_failure(&result, repo));
    }
    let short = git::run(repo, &["rev-parse", "--short", "HEAD"]).out();
    let subject = message.lines().next().unwrap_or_default();
    if amend {
        return Ok(format!("Amended the last commit ({short}): {subject}"));
    }
    Ok(format!("Committed {} ({short}): {subject}", plural(paths.len() as u32, "file")))
}

fn refs(paths: &[String]) -> Vec<&str> {
    paths.iter().map(String::as_str).collect()
}

/// The staged renames of a checkout as (new path, old path).
fn staged_renames(repo: &Path) -> Vec<(String, String)> {
    let status = git::run(repo, &["status", "--porcelain=v2", "-z"]);
    let mut renames = Vec::new();
    let mut entries = status.stdout.split('\0');
    while let Some(entry) = entries.next() {
        if entry.starts_with("2 ") {
            let fields: Vec<&str> = entry.splitn(10, ' ').collect();
            let new = fields.last().copied().unwrap_or_default().to_string();
            if let Some(old) = entries.next() {
                // a copy (`C75`) leaves the other file where it was
                if fields.get(8).is_some_and(|score| score.starts_with('R')) {
                    renames.push((new, old.to_string()));
                }
            }
        }
    }
    renames
}

/// The branches of a repository, for the "Switch branch" list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BranchList {
    /// The branch that is checked out; `None` on a detached HEAD.
    pub current: Option<String>,
    /// Local branches, sorted by name.
    pub local: Vec<String>,
    /// Branches that only exist on a remote, without the remote's name (`feature/x` for
    /// `origin/feature/x`), sorted. Switching to one creates the local branch that tracks it.
    pub remote_only: Vec<String>,
}

/// The current branch, the local branches and the branches that only exist on a remote.
pub fn branches(repo: &Path) -> Result<BranchList, GitError> {
    let overview = branch_overview(repo)?;
    let local: Vec<String> = overview.local.into_iter().map(|branch| branch.name).collect();
    let mut remote_only: Vec<String> = overview
        .remote
        .iter()
        .filter_map(|name| name.split_once('/').map(|(_, branch)| branch.to_string()))
        .filter(|branch| !local.contains(branch))
        .collect();
    remote_only.sort_by_key(|name| name.to_lowercase());
    remote_only.dedup();
    Ok(BranchList { current: overview.current, local, remote_only })
}

fn valid_branch_name(repo: &Path, name: &str) -> Result<(), GitError> {
    if name.is_empty() || name.starts_with('-') {
        return Err(GitError::new(GitErrorKind::Invalid, "Give the branch a name."));
    }
    if !git::run(repo, &["check-ref-format", "--branch", name]).ok() {
        return Err(GitError::new(GitErrorKind::Invalid, format!("\"{name}\" is not a valid branch name.")));
    }
    Ok(())
}

/// Creates branch `name` at the current commit and switches to it (`git switch -c`). Local
/// changes come along untouched. Errors when the branch exists.
pub fn create_branch(repo: &Path, name: &str) -> GitDone {
    let name = name.trim();
    valid_branch_name(repo, name)?;
    let result = git::run(repo, &["switch", "-c", name]);
    if !result.ok() {
        return Err(failure(&result, "switch -c", repo));
    }
    Ok(format!("Created branch {name} and switched to it."))
}

/// Switches to branch `name` (`git switch`; a branch that only exists on a remote gets a local
/// branch that tracks it). Never discards anything: when local changes would be overwritten git
/// refuses and the result is [`GitErrorKind::LocalChanges`] with nothing changed. A branch that
/// is checked out in another worktree is refused by git too.
pub fn switch_branch(repo: &Path, name: &str) -> GitDone {
    let name = name.trim();
    valid_branch_name(repo, name)?;
    let result = git::run(repo, &["switch", name]);
    if !result.ok() {
        let mut error = failure(&result, "switch", repo);
        if error.kind == GitErrorKind::LocalChanges {
            error.message = format!(
                "Could not switch to {name}: your local changes would be overwritten. Commit them first (nothing was changed).\n{}",
                error.message
            );
        }
        return Err(error);
    }
    Ok(format!("Switched to {name}."))
}

// ----- branches popup ------------------------------------------------------------------------

/// A local branch and how it relates to its upstream (as last fetched).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalBranch {
    pub name: String,
    /// `origin/feature/x`; `None` when the branch tracks nothing.
    pub upstream: Option<String>,
    /// Commits to push and to pull.
    pub ahead: u32,
    pub behind: u32,
}

/// Every branch of a repository, for the branches popup.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BranchOverview {
    /// `None` on a detached HEAD.
    pub current: Option<String>,
    /// Sorted by name, ignoring case.
    pub local: Vec<LocalBranch>,
    /// Remote branches with the remote's name (`origin/main`), sorted; `origin/HEAD` left out.
    pub remote: Vec<String>,
}

/// Every local branch (with upstream and ahead/behind) and remote branch, for the branches popup.
pub fn branch_overview(repo: &Path) -> Result<BranchOverview, GitError> {
    let result = git::run(
        repo,
        &["for-each-ref", "--format=%(refname)%00%(refname:short)%00%(upstream:short)%00%(upstream:track,nobracket)", "refs/heads", "refs/remotes"],
    );
    if !result.ok() {
        return Err(failure(&result, "for-each-ref", repo));
    }
    let mut overview = BranchOverview { current: current_branch(repo), ..Default::default() };
    for line in result.stdout.lines() {
        let fields: Vec<&str> = line.split('\0').collect();
        let [full, short, upstream, track] = fields[..] else { continue };
        if full.starts_with("refs/heads/") {
            let mut branch = LocalBranch {
                name: short.to_string(),
                upstream: Some(upstream.to_string()).filter(|u| !u.is_empty()),
                ..Default::default()
            };
            for part in track.split(',').map(str::trim) {
                if let Some(n) = part.strip_prefix("ahead ") {
                    branch.ahead = n.parse().unwrap_or(0);
                } else if let Some(n) = part.strip_prefix("behind ") {
                    branch.behind = n.parse().unwrap_or(0);
                }
            }
            overview.local.push(branch);
        } else if full.starts_with("refs/remotes/") && !full.ends_with("/HEAD") {
            overview.remote.push(short.to_string());
        }
    }
    overview.local.sort_by_key(|b| b.name.to_lowercase());
    overview.remote.sort_by_key(|b| b.to_lowercase());
    Ok(overview)
}

/// A name that git takes as an existing commit (a branch, `origin/x`, a hash), never an option.
pub(crate) fn existing_ref(repo: &Path, name: &str) -> Result<(), GitError> {
    if name.is_empty() || name.starts_with('-') {
        return Err(GitError::new(GitErrorKind::Invalid, "Choose a branch."));
    }
    if !git::ref_ok(repo, &format!("{name}^{{commit}}")) {
        return Err(GitError::new(GitErrorKind::Invalid, format!("There is no branch {name}.")));
    }
    Ok(())
}

/// Creates branch `name` starting at `start` (a local or remote branch) and switches to it, as
/// PhpStorm's "New Branch from…". A remote start becomes the new branch's upstream. Local
/// changes come along; when they are in the way git refuses and nothing changes.
pub fn create_branch_from(repo: &Path, name: &str, start: &str) -> GitDone {
    let name = name.trim();
    valid_branch_name(repo, name)?;
    existing_ref(repo, start)?;
    let result = git::run(repo, &["switch", "-c", name, start]);
    if !result.ok() {
        let mut error = failure(&result, "switch -c", repo);
        if error.kind == GitErrorKind::LocalChanges {
            error.message = format!("Could not create {name}: your local changes would be overwritten. Commit them first (nothing was changed).");
        }
        return Err(error);
    }
    Ok(format!("Created branch {name} from {start} and switched to it."))
}

/// Deletes local branch `name` with `git branch -d`, which refuses a branch whose commits are
/// not merged anywhere ([`GitErrorKind::Invalid`], nothing deleted). The current branch and a
/// branch checked out in another worktree are refused too.
pub fn delete_branch(repo: &Path, name: &str) -> GitDone {
    let name = name.trim();
    valid_branch_name(repo, name)?;
    if current_branch(repo).as_deref() == Some(name) {
        return Err(GitError::new(GitErrorKind::Invalid, format!("{name} is the current branch; switch to another branch first.")));
    }
    if !git::ref_exists(repo, &format!("refs/heads/{name}")) {
        return Err(GitError::new(GitErrorKind::Invalid, format!("There is no local branch {name}.")));
    }
    let result = git::run(repo, &["branch", "-d", name]);
    if !result.ok() {
        let text = result.message();
        if text.contains("not fully merged") {
            return Err(GitError::new(
                GitErrorKind::Invalid,
                format!("{name} has commits that are not merged into another branch, so it was not deleted."),
            ));
        }
        return Err(failure(&result, "branch -d", repo));
    }
    Ok(format!("Deleted branch {name}."))
}

/// Tracked files with changes (staged or not). Untracked files do not count.
fn has_tracked_changes(repo: &Path) -> bool {
    let result = git::run(repo, &["status", "--porcelain", "--untracked-files=no"]);
    !result.ok() || !result.out().is_empty()
}

fn merge_in_progress(repo: &Path) -> bool {
    git::ref_ok(repo, "MERGE_HEAD")
}

pub(crate) fn refuse_local_changes(repo: &Path, what: &str) -> Result<(), GitError> {
    if let Some(operation) = crate::conflicts::operation(repo) {
        return Err(GitError::new(
            GitErrorKind::Invalid,
            format!("A {} is already in progress here. Continue or abort it in the Commit view first.", operation.noun()),
        ));
    }
    if has_tracked_changes(repo) {
        return Err(GitError::new(
            GitErrorKind::LocalChanges,
            format!("You have uncommitted changes. Commit them first, then {what} (nothing was changed)."),
        ));
    }
    Ok(())
}

/// What became of a git command that can stop half-way on a conflict (merge, rebase, revert,
/// cherry-pick); see [`run_undoable`].
pub(crate) enum Undoable {
    /// It worked. HEAD before and after it.
    Done { before: Option<String>, after: Option<String> },
    /// It stopped on conflicts and is left in progress, for the user to resolve or abort.
    Conflicts,
    /// It stopped half-way and was aborted: `Ok` when that put everything back, else what git
    /// said. `output` is what the command printed (stderr, then stdout).
    Stopped { undone: Result<(), String>, output: String },
    /// It failed without stopping half-way. `moved`: HEAD is no longer where it was.
    Failed { result: GitResult, moved: bool },
}

/// Runs `git <args>`; when it fails and `stopped` says it stopped half-way: on conflicts it is
/// left in progress ([`Undoable::Conflicts`]), else `git <abort> --abort` puts the branch and the
/// work tree back as they were.
pub(crate) fn run_undoable(repo: &Path, timeout: Duration, args: &[&str], abort: &str, stopped: fn(&Path) -> bool) -> Undoable {
    let before = git::head(repo);
    let result = git::run_timeout(repo, timeout, args);
    if !result.ok() && stopped(repo) {
        if !crate::conflicts::conflicted(repo).is_empty() {
            return Undoable::Conflicts;
        }
        let output = format!("{}\n{}", result.stderr, result.stdout);
        let aborted = git::run(repo, &[abort, "--abort"]);
        return Undoable::Stopped { undone: if aborted.ok() { Ok(()) } else { Err(aborted.message()) }, output };
    }
    let after = git::head(repo);
    if result.ok() {
        Undoable::Done { before, after }
    } else {
        Undoable::Failed { result, moved: after != before }
    }
}

/// `git merge` of `target` into the current branch, or with `rebase` `git rebase <target>`. On
/// conflicts it is left in progress ([`GitErrorKind::Conflict`]); aborting it is safe, as the
/// work tree had no changes.
fn run_merge_or_rebase(repo: &Path, rebase: bool, target: &str, shown: &str) -> GitDone {
    let (command, args, doing, done): (&str, &[&str], _, _) = if rebase {
        ("rebase", &["rebase", target], format!("Rebasing onto {shown}"), format!("Rebased onto {shown}."))
    } else {
        ("merge", &["merge", "--no-edit", target], format!("Merging {shown}"), format!("Merged {shown}."))
    };
    let stopped: fn(&Path) -> bool = if rebase { rebase_in_progress } else { merge_in_progress };
    match run_undoable(repo, COMMIT_TIMEOUT, args, command, stopped) {
        Undoable::Done { before, after } if before == after => Ok("Already up to date.".to_string()),
        Undoable::Done { .. } => Ok(done),
        Undoable::Conflicts => Err(GitError::new(GitErrorKind::Conflict, crate::conflicts::stopped_message(repo, &doing))),
        Undoable::Stopped { undone: Ok(()), output } => {
            Err(GitError::new(GitErrorKind::Other, format!("{doing} stopped and was undone; your branch is as it was. git said: {}", output.trim())))
        }
        Undoable::Stopped { undone: Err(message), .. } => Err(GitError::new(
            GitErrorKind::Conflict,
            format!("{doing} stopped and could not be undone ({message}). Finish it in a terminal: `git {command} --abort`."),
        )),
        Undoable::Failed { result, .. } => Err(failure(&result, command, repo)),
    }
}

/// "Merge 'x' into 'current'": refuses with uncommitted changes, stops on conflicts.
pub fn merge_branch(repo: &Path, branch: &str) -> GitDone {
    existing_ref(repo, branch)?;
    let Some(current) = current_branch(repo) else {
        return Err(GitError::new(GitErrorKind::Invalid, "HEAD is not on a branch (detached), so there is nothing to merge into."));
    };
    if current == branch {
        return Err(GitError::new(GitErrorKind::Invalid, "A branch can not be merged into itself."));
    }
    refuse_local_changes(repo, "merge")?;
    run_merge_or_rebase(repo, false, branch, branch).map(|done| if done.starts_with("Merged") { format!("Merged {branch} into {current}.") } else { done })
}

/// "Rebase 'current' onto 'x'": refuses with uncommitted changes, stops on conflicts.
pub fn rebase_onto(repo: &Path, branch: &str) -> GitDone {
    existing_ref(repo, branch)?;
    let Some(current) = current_branch(repo) else {
        return Err(GitError::new(GitErrorKind::Invalid, "HEAD is not on a branch (detached), so there is nothing to rebase."));
    };
    if current == branch {
        return Err(GitError::new(GitErrorKind::Invalid, "A branch can not be rebased onto itself."));
    }
    refuse_local_changes(repo, "rebase")?;
    run_merge_or_rebase(repo, true, branch, branch).map(|done| if done.starts_with("Rebased") { format!("Rebased {current} onto {branch}.") } else { done })
}

/// How Update Project brings in commits when both sides have new ones.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateMethod {
    #[default]
    Merge,
    Rebase,
}

/// PhpStorm's "Update Project" for one repository: fetch, then bring the branch up to date with
/// its upstream.
///
/// - nothing new: nothing happens;
/// - only the remote has new commits: fast-forward (`git merge --ff-only`); uncommitted changes
///   stay, and when they are in the way git refuses ([`GitErrorKind::LocalChanges`]);
/// - both have new commits: merge or rebase as `method` says. That refuses to start with
///   uncommitted changes, and stops on conflicts ([`GitErrorKind::Conflict`]).
pub fn update(repo: &Path, method: UpdateMethod) -> GitDone {
    update_with(repo, Some(method))
}

/// Update Project without a merge or rebase: fetch, then fast-forward when the branch has no
/// commits of its own. When both sides have new commits nothing changes and the result is
/// [`GitErrorKind::CannotFastForward`]; only then does the UI ask merge or rebase and call
/// [`update`].
pub fn update_fast_forward(repo: &Path) -> GitDone {
    update_with(repo, None)
}

fn update_with(repo: &Path, method: Option<UpdateMethod>) -> GitDone {
    let Some(branch) = current_branch(repo) else {
        return Err(GitError::new(GitErrorKind::Invalid, "HEAD is not on a branch (detached), so there is nothing to update."));
    };
    let Some(upstream) = upstream(repo) else {
        return Err(GitError::new(
            GitErrorKind::NoUpstream,
            format!("{branch} has no upstream branch yet, so there is nothing to update from. Push it first."),
        ));
    };
    let fetched = git::run_timeout(repo, FETCH_TIMEOUT, &["fetch", "--prune"]);
    if !fetched.ok() {
        return Err(failure(&fetched, "fetch", repo));
    }
    let behind = count(repo, "HEAD..@{upstream}").unwrap_or(0);
    let ahead = count(repo, "@{upstream}..HEAD").unwrap_or(0);
    if behind == 0 {
        return Ok("Already up to date.".to_string());
    }
    if ahead == 0 {
        let result = git::run(repo, &["merge", "--ff-only", "@{upstream}"]);
        if !result.ok() {
            let mut error = failure(&result, "merge --ff-only", repo);
            if error.kind == GitErrorKind::LocalChanges {
                error.message =
                    format!("Could not update {branch}: your local changes would be overwritten by the new commits. Commit them first (nothing was changed).");
            }
            return Err(error);
        }
        return Ok(format!("Updated {branch} with {} (fast-forward).", plural(behind, "commit")));
    }
    let Some(method) = method else {
        return Err(GitError::new(
            GitErrorKind::CannotFastForward,
            format!("{branch} and {upstream} both have new commits ({} to pull, {} to push); merge or rebase to update.", behind, ahead),
        ));
    };
    let what = match method {
        UpdateMethod::Merge => "update with merge",
        UpdateMethod::Rebase => "update with rebase",
    };
    refuse_local_changes(repo, what)?;
    match method {
        UpdateMethod::Merge => run_merge_or_rebase(repo, false, "@{upstream}", &upstream).map(|_| format!("Merged {} from {upstream}.", plural(behind, "commit"))),
        UpdateMethod::Rebase => {
            run_merge_or_rebase(repo, true, "@{upstream}", &upstream).map(|_| format!("Rebased {branch} onto {upstream} ({}).", plural(behind, "new commit")))
        }
    }
}

/// Where a push goes and what it sends, for the Push dialog.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outgoing {
    pub branch: String,
    /// `origin/feature/x`.
    pub target: String,
    /// The branch does not exist on the remote yet.
    pub new_branch: bool,
    /// `abc1234 Subject`, newest first, at most 50.
    pub commits: Vec<String>,
}

/// What a push of the current branch would send, for the Push dialog.
pub fn outgoing(repo: &Path) -> Result<Outgoing, GitError> {
    outgoing_of(repo, None)
}

/// What a push of local branch `branch` (the current one when `None`) would send.
pub fn outgoing_of(repo: &Path, branch: Option<&str>) -> Result<Outgoing, GitError> {
    let branch = match branch {
        Some(name) => {
            let name = name.trim();
            valid_branch_name(repo, name)?;
            if !git::ref_exists(repo, &format!("refs/heads/{name}")) {
                return Err(GitError::new(GitErrorKind::Invalid, format!("There is no local branch {name}.")));
            }
            name.to_string()
        }
        None => current_branch(repo)
            .ok_or_else(|| GitError::new(GitErrorKind::Invalid, "HEAD is not on a branch (detached), so there is nothing to push."))?,
    };
    let head = format!("refs/heads/{branch}");
    let (target, new_branch, range): (String, bool, Vec<String>) = match upstream_of(repo, &branch) {
        Some((remote, name)) => (format!("{remote}/{name}"), false, vec![format!("{branch}@{{upstream}}..{head}")]),
        None => {
            let remote = push_remote(repo)?;
            (format!("{remote}/{branch}"), true, vec![head, "--not".into(), "--remotes".into()])
        }
    };
    let mut args = vec!["log", "-50", "--format=%h %s"];
    args.extend(range.iter().map(String::as_str));
    let log = git::run(repo, &args);
    if !log.ok() {
        return Err(failure(&log, "log", repo));
    }
    Ok(Outgoing { branch, target, new_branch, commits: log.stdout.lines().map(String::from).collect() })
}

/// `origin`, else the first remote.
fn push_remote(repo: &Path) -> Result<String, GitError> {
    let remotes = git::remotes(repo);
    remotes
        .iter()
        .find(|r| *r == "origin")
        .or(remotes.first())
        .cloned()
        .ok_or_else(|| GitError::new(GitErrorKind::NoUpstream, "This repository has no remote to push to."))
}

/// The upstream of local branch `branch` as (remote, branch on the remote), e.g.
/// `("origin", "feature/x")`; `None` when it tracks nothing (or a local branch).
fn upstream_of(repo: &Path, branch: &str) -> Option<(String, String)> {
    let result = git::run(
        repo,
        &["for-each-ref", "--format=%(upstream:remotename)%00%(upstream:remoteref)", &format!("refs/heads/{branch}")],
    );
    let out = result.out();
    let (remote, merge) = out.split_once('\0')?;
    let name = merge.strip_prefix("refs/heads/")?;
    (result.ok() && !remote.is_empty() && remote != "." && !name.is_empty()).then(|| (remote.to_string(), name.to_string()))
}

/// Files that differ between `branch` and the current HEAD (for "Compare with current"), with
/// the kind as seen from `branch`: "A" only in HEAD, "D" only in `branch`, "M" in both.
pub fn compare_with(repo: &Path, branch: &str) -> Result<Vec<git::FileChange>, GitError> {
    existing_ref(repo, branch)?;
    name_status(repo, &[branch, "HEAD"])
}

/// Files that differ between `branch` and the working tree (PhpStorm's "Show Diff with Working
/// Tree"), with the kind as seen from `branch`: "A" only on disk, "D" only in `branch`. Files
/// git does not track are left out.
pub fn diff_with_working_tree(repo: &Path, branch: &str) -> Result<Vec<git::FileChange>, GitError> {
    existing_ref(repo, branch)?;
    name_status(repo, &[branch])
}

/// `git diff --name-status` of `revs` (one rev: against the working tree).
fn name_status(repo: &Path, revs: &[&str]) -> Result<Vec<git::FileChange>, GitError> {
    let mut args = vec!["diff", "--name-status", "--no-renames", "-z"];
    args.extend_from_slice(revs);
    args.push("--");
    let result = git::run(repo, &args);
    if !result.ok() {
        return Err(failure(&result, "diff", repo));
    }
    let mut files = Vec::new();
    let mut fields = result.stdout.split('\0').filter(|f| !f.is_empty());
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        let kind = match status.chars().next() {
            Some('A') => "A",
            Some('D') => "D",
            _ => "M",
        };
        files.push(git::FileChange { path: path.to_string(), kind: kind.into(), staged: false });
    }
    Ok(files)
}

// ----- the rest of a branch's submenu in the branches popup ---------------------------------

/// A remote branch (`origin/x`) as (remote, branch on the remote); `None` for anything else.
fn remote_branch(repo: &Path, name: &str) -> Option<(String, String)> {
    if !git::ref_exists(repo, &format!("refs/remotes/{name}")) {
        return None;
    }
    let remotes = git::remotes(repo);
    // The longest remote name that prefixes it, for remotes with a slash in their name.
    let remote = remotes.iter().filter(|r| name.starts_with(&format!("{r}/"))).max_by_key(|r| r.len())?;
    Some((remote.clone(), name[remote.len() + 1..].to_string()))
}

/// PhpStorm's "Checkout and Rebase onto Current": checks out `branch` and rebases it onto the
/// branch that was current (`git rebase <current> <branch>`). A remote branch (`origin/x`) is
/// taken as local `x`, created to track it when it does not exist. Refuses with uncommitted
/// changes; on conflicts the rebase stops with `branch` checked out, to resolve or abort.
pub fn checkout_and_rebase(repo: &Path, branch: &str) -> GitDone {
    let branch = branch.trim();
    existing_ref(repo, branch)?;
    let Some(current) = current_branch(repo) else {
        return Err(GitError::new(GitErrorKind::Invalid, "HEAD is not on a branch (detached), so there is nothing to rebase onto."));
    };
    refuse_local_changes(repo, "rebase")?;
    let local = if git::ref_exists(repo, &format!("refs/heads/{branch}")) {
        branch.to_string()
    } else if let Some((_, name)) = remote_branch(repo, branch) {
        if !git::ref_exists(repo, &format!("refs/heads/{name}")) {
            valid_branch_name(repo, &name)?;
            let created = git::run(repo, &["branch", "--track", &name, branch]);
            if !created.ok() {
                return Err(failure(&created, "branch --track", repo));
            }
        }
        name
    } else {
        return Err(GitError::new(GitErrorKind::Invalid, format!("{branch} is not a branch.")));
    };
    if local == current {
        return Err(GitError::new(GitErrorKind::Invalid, format!("{local} is the current branch.")));
    }
    let before = git::run(repo, &["rev-parse", &format!("refs/heads/{local}")]).out();
    match run_undoable(repo, COMMIT_TIMEOUT, &["rebase", &current, &local], "rebase", rebase_in_progress) {
        Undoable::Done { .. } => {}
        Undoable::Conflicts => {
            return Err(GitError::new(GitErrorKind::Conflict, crate::conflicts::stopped_message(repo, &format!("Rebasing {local} onto {current}"))));
        }
        Undoable::Stopped { undone: Ok(()), .. } => {
            return Err(GitError::new(
                GitErrorKind::Other,
                format!("Rebasing {local} onto {current} stopped and was undone; {local} is as it was and is checked out."),
            ));
        }
        Undoable::Stopped { undone: Err(message), .. } => {
            return Err(GitError::new(
                GitErrorKind::Conflict,
                format!("Rebasing {local} onto {current} stopped and could not be undone ({message}). Finish it in a terminal: `git rebase --abort`."),
            ));
        }
        Undoable::Failed { result, .. } => return Err(failure(&result, "rebase", repo)),
    }
    let after = git::run(repo, &["rev-parse", "HEAD"]).out();
    Ok(if before == after {
        format!("Checked out {local}; it was already based on {current}.")
    } else {
        format!("Checked out {local} and rebased it onto {current}.")
    })
}

/// PhpStorm's "Update" of a local branch that is not checked out: fetches its upstream and
/// fast-forwards the branch to it (`git fetch <remote> <branch>:<branch>`). git refuses when the
/// branch has commits of its own ([`GitErrorKind::CannotFastForward`], nothing changed) or is
/// checked out in another worktree. The current branch is updated with [`update`].
pub fn update_branch(repo: &Path, branch: &str) -> GitDone {
    let branch = branch.trim();
    valid_branch_name(repo, branch)?;
    let head = format!("refs/heads/{branch}");
    if !git::ref_exists(repo, &head) {
        return Err(GitError::new(GitErrorKind::Invalid, format!("There is no local branch {branch}.")));
    }
    if current_branch(repo).as_deref() == Some(branch) {
        return Err(GitError::new(GitErrorKind::Invalid, format!("{branch} is checked out; update it with Update Project.")));
    }
    let Some((remote, name)) = upstream_of(repo, branch) else {
        return Err(GitError::new(GitErrorKind::NoUpstream, format!("{branch} does not track a remote branch, so there is nothing to update it from.")));
    };
    let before = git::run(repo, &["rev-parse", &head]).out();
    let refspec = format!("refs/heads/{name}:{head}");
    let result = git::run_timeout(repo, FETCH_TIMEOUT, &["fetch", &remote, &refspec]);
    if !result.ok() {
        let text = result.message();
        if text.contains("non-fast-forward") || text.contains("[rejected]") {
            return Err(GitError::new(
                GitErrorKind::CannotFastForward,
                format!("{branch} and {remote}/{name} both have new commits, so {branch} can not be fast-forwarded. Nothing was changed."),
            ));
        }
        return Err(failure(&result, "fetch", repo));
    }
    let after = git::run(repo, &["rev-parse", &head]).out();
    if before == after {
        return Ok(format!("{branch} is up to date."));
    }
    let new = count(repo, &format!("{before}..{after}")).unwrap_or(0);
    Ok(format!("Updated {branch} ({}).", plural(new, "new commit")))
}

/// "Push…" of a local branch in the branches popup: `git push <remote> <branch>:<its remote
/// branch>`, or `git push -u origin <branch>` when it tracks nothing yet. The current branch goes
/// through [`push`]. Never forces.
pub fn push_branch(repo: &Path, branch: &str) -> GitDone {
    let branch = branch.trim();
    if current_branch(repo).as_deref() == Some(branch) {
        return push(repo);
    }
    let out = outgoing_of(repo, Some(branch))?;
    if out.commits.is_empty() && !out.new_branch {
        return Ok(format!("Nothing to push for {branch}."));
    }
    let result = match upstream_of(repo, branch) {
        Some((remote, name)) => {
            let refspec = format!("refs/heads/{branch}:refs/heads/{name}");
            let result = git::run_timeout(repo, FETCH_TIMEOUT, &["push", &remote, &refspec]);
            if result.ok() {
                return Ok(format!("Pushed {} of {branch}.", plural(out.commits.len() as u32, "commit")));
            }
            result
        }
        None => {
            let remote = push_remote(repo)?;
            let result = git::run_timeout(repo, FETCH_TIMEOUT, &["push", "-u", &remote, &format!("refs/heads/{branch}:refs/heads/{branch}")]);
            if result.ok() {
                return Ok(format!("Pushed {branch} to {remote} (new remote branch)."));
            }
            result
        }
    };
    Err(push_failure(&result, repo, &format!("The remote has commits {branch} does not have. Update it first, then push again.")))
}

/// "Rename…": `git branch -m <old> <new>` for a local branch (also the current one). Refuses a
/// name that exists already. The branch on the remote keeps its name.
pub fn rename_branch(repo: &Path, old: &str, new: &str) -> GitDone {
    let (old, new) = (old.trim(), new.trim());
    valid_branch_name(repo, old)?;
    valid_branch_name(repo, new)?;
    if !git::ref_exists(repo, &format!("refs/heads/{old}")) {
        return Err(GitError::new(GitErrorKind::Invalid, format!("There is no local branch {old}.")));
    }
    if old == new {
        return Err(GitError::new(GitErrorKind::Invalid, "Give the branch a different name."));
    }
    if git::ref_exists(repo, &format!("refs/heads/{new}")) {
        return Err(GitError::new(GitErrorKind::Invalid, format!("A branch {new} exists already.")));
    }
    let result = git::run(repo, &["branch", "-m", old, new]);
    if !result.ok() {
        return Err(failure(&result, "branch -m", repo));
    }
    Ok(format!("Renamed {old} to {new}."))
}

/// PhpStorm's "Pull into 'current' Using Merge/Rebase" of a remote branch (`origin/x`): fetches
/// that branch, then merges it into the current branch or rebases the current branch onto it,
/// with the guards of [`merge_branch`] and [`rebase_onto`].
pub fn pull_into_current(repo: &Path, branch: &str, rebase: bool) -> GitDone {
    let branch = branch.trim();
    let Some((remote, name)) = remote_branch(repo, branch) else {
        return Err(GitError::new(GitErrorKind::Invalid, format!("{branch} is not a remote branch.")));
    };
    refuse_local_changes(repo, if rebase { "rebase" } else { "merge" })?;
    let refspec = format!("refs/heads/{name}:refs/remotes/{remote}/{name}");
    let fetched = git::run_timeout(repo, FETCH_TIMEOUT, &["fetch", &remote, &refspec]);
    if !fetched.ok() {
        return Err(failure(&fetched, "fetch", repo));
    }
    if rebase {
        rebase_onto(repo, branch)
    } else {
        merge_branch(repo, branch)
    }
}

/// A ticket's "Update from base branch": brings the current branch up to date with `base` (the
/// branch the ticket started from, e.g. `develop`). With an `origin` that has `base`, fetches it
/// and merges `origin/<base>` (or rebases onto it); otherwise uses the local `base`. The guards of
/// [`merge_branch`] and [`rebase_onto`] apply: refuses with uncommitted changes, stops on
/// conflicts.
pub fn update_from_base(repo: &Path, base: &str, rebase: bool) -> GitDone {
    let base = base.trim();
    if base.is_empty() || base.starts_with('-') {
        return Err(GitError::new(GitErrorKind::Invalid, "This repo has no base branch."));
    }
    refuse_local_changes(repo, if rebase { "rebase" } else { "merge" })?;
    let mut target = base.to_string();
    if git::remotes(repo).iter().any(|r| r == "origin") {
        let refspec = format!("refs/heads/{base}:refs/remotes/origin/{base}");
        let fetched = git::run_timeout(repo, FETCH_TIMEOUT, &["fetch", "origin", &refspec]);
        let missing = fetched.message().contains("couldn't find remote ref");
        if !fetched.ok() && !missing {
            return Err(failure(&fetched, "fetch", repo));
        }
        if !missing && git::ref_exists(repo, &format!("refs/remotes/origin/{base}")) {
            target = format!("origin/{base}");
        }
    }
    if rebase {
        rebase_onto(repo, &target)
    } else {
        merge_branch(repo, &target)
    }
}

/// PhpStorm's "Checkout Tag or Revision…": a local branch is switched to; anything else (a tag,
/// a commit hash, `origin/x`) is checked out as a detached HEAD (`git switch --detach`). When
/// local changes are in the way git refuses and nothing changes.
pub fn checkout_revision(repo: &Path, rev: &str) -> GitDone {
    let rev = rev.trim();
    if git::ref_exists(repo, &format!("refs/heads/{rev}")) {
        return switch_branch(repo, rev);
    }
    if rev.is_empty() || rev.starts_with('-') {
        return Err(GitError::new(GitErrorKind::Invalid, "Enter a branch, tag or commit hash."));
    }
    if !git::ref_ok(repo, &format!("{rev}^{{commit}}")) {
        return Err(GitError::new(GitErrorKind::Invalid, format!("There is no branch, tag or commit {rev}.")));
    }
    let result = git::run(repo, &["switch", "--detach", rev]);
    if !result.ok() {
        let mut error = failure(&result, "switch --detach", repo);
        if error.kind == GitErrorKind::LocalChanges {
            error.message = format!("Could not check out {rev}: your local changes would be overwritten. Commit them first (nothing was changed).\n{}", error.message);
        }
        return Err(error);
    }
    Ok(format!("Checked out {rev} (detached HEAD)."))
}

// ----- file contents for the diff viewer -----------------------------------------------------

/// Larger files are not shown in the diff viewer.
pub const MAX_DIFF_BYTES: u64 = 5 * 1024 * 1024;

/// One side of a diff: a file as it is in a commit or branch, or on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Version {
    /// `HEAD`, a branch name, `origin/main`.
    Rev(String),
    WorkTree,
    /// A text kept in a file outside the repository (a revision of the local history), and
    /// what a diff calls it.
    Snapshot { file: PathBuf, label: String },
}

/// A path inside the repository that can not leave it: relative, no `..`, not empty.
/// PhpStorm's "Add to .gitignore" of a new file: appends `/<path>` (anchored at the repo root)
/// to the repo's `.gitignore`, which is made when missing. A line that is there already is not
/// added twice.
pub fn ignore(repo: &Path, path: &str) -> GitDone {
    if !inside(path) {
        return Err(GitError::new(GitErrorKind::Invalid, format!("{path} is not a path inside the repository.")));
    }
    let line = format!("/{path}");
    let file = repo.join(".gitignore");
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(GitError::new(GitErrorKind::Other, format!("Could not read .gitignore: {e}"))),
    };
    if text.lines().any(|l| l.trim() == line || l.trim() == line.trim_end_matches('/')) {
        return Ok(format!("{path} is in .gitignore already."));
    }
    let mut out = text;
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&line);
    out.push('\n');
    std::fs::write(&file, out).map_err(|e| GitError::new(GitErrorKind::Other, format!("Could not write .gitignore: {e}")))?;
    Ok(format!("Added {path} to .gitignore."))
}

pub(crate) fn inside(path: &str) -> bool {
    let plain = path.trim_end_matches('/');
    !plain.is_empty() && Path::new(plain).components().all(|c| matches!(c, Component::Normal(_)))
}

fn text_of(bytes: Vec<u8>, path: &str) -> Result<String, GitError> {
    if bytes.contains(&0) {
        return Err(GitError::new(GitErrorKind::Invalid, format!("{path} is a binary file.")));
    }
    String::from_utf8(bytes).map_err(|_| GitError::new(GitErrorKind::Invalid, format!("{path} is not UTF-8 text.")))
}

/// The bytes of `path` (relative to `repo`) in `version`; `Ok(None)` when it does not exist
/// there (a new or deleted file). Folders, bad paths and files over `max_bytes` are an error,
/// worded with `too_large` for the last. No check on the content: see [`file_text`].
fn read_version(repo: &Path, path: &str, version: &Version, max_bytes: u64, too_large: &str) -> Result<Option<Vec<u8>>, GitError> {
    if !inside(path) {
        return Err(GitError::new(GitErrorKind::Invalid, format!("{path} is not a path inside the repository.")));
    }
    match version {
        Version::WorkTree => {
            let full = repo.join(path);
            match std::fs::symlink_metadata(&full) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(GitError::new(GitErrorKind::Other, format!("Could not read {path}: {e}"))),
                Ok(meta) if meta.is_dir() => return Err(GitError::new(GitErrorKind::Invalid, format!("{path} is a folder."))),
                // what git keeps of a link is where it points, not the file there
                Ok(meta) if meta.is_symlink() => {
                    use std::os::unix::ffi::OsStringExt as _;
                    let to = std::fs::read_link(&full).map_err(|e| GitError::new(GitErrorKind::Other, format!("Could not read {path}: {e}")))?;
                    return Ok(Some(to.into_os_string().into_vec()));
                }
                Ok(meta) if meta.len() > max_bytes => {
                    return Err(GitError::new(GitErrorKind::Invalid, format!("{path} {too_large}")))
                }
                Ok(_) => {}
            }
            let bytes = std::fs::read(&full).map_err(|e| GitError::new(GitErrorKind::Other, format!("Could not read {path}: {e}")))?;
            Ok(Some(bytes))
        }
        Version::Rev(rev) => {
            if rev.is_empty() || rev.starts_with('-') {
                return Err(GitError::new(GitErrorKind::Invalid, "No version to compare with."));
            }
            let object = format!("{rev}:{path}");
            let size = git::run(repo, &["cat-file", "-s", &object]);
            if !size.ok() {
                // Not in that commit (or no commit yet).
                return Ok(None);
            }
            if size.out().parse::<u64>().unwrap_or(0) > max_bytes {
                return Err(GitError::new(GitErrorKind::Invalid, format!("{path} {too_large}")));
            }
            git::blob(repo, &object).map(Some).map_err(|e| GitError::new(GitErrorKind::Other, e))
        }
        Version::Snapshot { file, .. } => match std::fs::read(file) {
            Ok(bytes) if bytes.len() as u64 > max_bytes => Err(GitError::new(GitErrorKind::Invalid, format!("{path} {too_large}"))),
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(GitError::new(GitErrorKind::Other, format!("Could not read this version of {path}: {e}"))),
        },
    }
}

/// The text of `path` (relative to `repo`) in `version`; `Ok(None)` when it does not exist
/// there (a new or deleted file). Binary and very large files are an error.
pub fn file_text(repo: &Path, path: &str, version: &Version) -> Result<Option<String>, GitError> {
    match read_version(repo, path, version, MAX_DIFF_BYTES, "is too large to compare here.")? {
        Some(bytes) => text_of(bytes, path).map(Some),
        None => Ok(None),
    }
}

/// The bytes of `path` (relative to `repo`) in `version`, for a picture: no text checks.
/// `Ok(None)` when it does not exist there. Files over `max_bytes` are an error.
pub fn file_bytes(repo: &Path, path: &str, version: &Version, max_bytes: u64) -> Result<Option<Vec<u8>>, GitError> {
    read_version(repo, path, version, max_bytes, "is too large to show here.")
}

/// Reads `path` in both versions and compares them (left = old, right = new). A file that is in
/// neither version is an error.
pub fn file_diff(repo: &Path, path: &str, left: &Version, right: &Version) -> Result<crate::diff::FileDiff, GitError> {
    file_diff_renamed(repo, path, path, left, right)
}

/// [`file_diff`] of a file that was called `left_path` in the old version (a rename).
pub fn file_diff_renamed(repo: &Path, left_path: &str, path: &str, left: &Version, right: &Version) -> Result<crate::diff::FileDiff, GitError> {
    let old = file_text(repo, left_path, left)?;
    let new = file_text(repo, path, right)?;
    if old.is_none() && new.is_none() {
        return Err(GitError::new(GitErrorKind::Invalid, format!("{path} exists in neither version.")));
    }
    Ok(crate::diff::diff_versions(path, old.as_deref(), new.as_deref()))
}

// ----- rollback --------------------------------------------------------------------------------

/// PhpStorm's "Rollback": makes the given changed files (paths as [`crate::git::FileChange::path`]
/// gives them) exactly as they are in HEAD again. **Destroys local changes**; only call it after
/// the user confirmed with the file names shown.
///
/// - a modified or deleted file is restored from HEAD, in the index and on disk;
/// - a file that is not in HEAD (untracked, or added) is unstaged and deleted from disk, with the
///   folders that leaves empty; an untracked folder that is listed as one (`dir/`) is deleted with what is in it (links are removed, never followed);
/// - a staged rename gets its old name back and loses the new one.
///
/// Guards: every path must be relative and inside the repository, and still be listed as
/// changed by `git status` now (a stale list from the UI does nothing for files that are clean
/// again). Files with a merge conflict are refused, and so is the whole call when one of the
/// paths is not a change: nothing is touched then.
pub fn rollback(repo: &Path, paths: &[String]) -> GitDone {
    if paths.is_empty() {
        return Err(GitError::new(GitErrorKind::Invalid, "Choose the files to roll back."));
    }
    if let Some(bad) = paths.iter().find(|p| !inside(p)) {
        return Err(GitError::new(GitErrorKind::Invalid, format!("{bad} is not a path inside the repository; nothing was rolled back.")));
    }
    let status = git::RepoStatus::read(repo);
    if let Some(error) = status.error {
        return Err(GitError::new(GitErrorKind::Other, error));
    }
    let mut changes = Vec::new();
    for path in paths {
        let Some(change) = status.files.iter().find(|f| f.path == *path) else {
            return Err(GitError::new(GitErrorKind::Invalid, format!("{path} has no changes to roll back; nothing was rolled back.")));
        };
        if change.kind == "U" {
            return Err(GitError::new(GitErrorKind::Invalid, format!("{path} has a merge conflict. Solve it first; nothing was rolled back.")));
        }
        if change.kind == "?" && holds_repository(&repo.join(path.trim_end_matches('/'))) {
            return Err(GitError::new(
                GitErrorKind::Invalid,
                format!("{path} has a git repository of its own in it, with commits that would be gone. Remove it by hand; nothing was rolled back."),
            ));
        }
        changes.push(change.clone());
    }
    let renames = staged_renames(repo);
    let has_head = git::ref_ok(repo, "HEAD");
    let in_head = |path: &str| has_head && git::run(repo, &["cat-file", "-e", &format!("HEAD:{path}")]).ok();
    let restore = |path: &str| -> Result<(), GitError> {
        let result = git::run(repo, &["--literal-pathspecs", "restore", "--source=HEAD", "--staged", "--worktree", "--", path]);
        if result.ok() {
            Ok(())
        } else {
            Err(failure(&result, "restore", repo))
        }
    };
    // Not in HEAD: out of the index (when it is there) and off the disk.
    let remove_new = |path: &str| -> Result<(), GitError> {
        let plain = path.trim_end_matches('/');
        let indexed = git::run(repo, &["--literal-pathspecs", "ls-files", "--cached", "--", plain]);
        if indexed.ok() && !indexed.out().is_empty() {
            // Back to HEAD in the index, where it does not exist. In a repository without any
            // commit there is no HEAD: drop the index entry (the file is deleted next anyway).
            let result = if has_head {
                git::run(repo, &["--literal-pathspecs", "restore", "--staged", "--", plain])
            } else {
                git::run(repo, &["--literal-pathspecs", "rm", "--cached", "-r", "-q", "-f", "--", plain])
            };
            if !result.ok() {
                return Err(failure(&result, "restore --staged", repo));
            }
        }
        crate::copy::delete_recursively(&repo.join(plain)).map_err(|message| GitError::new(GitErrorKind::Other, message))?;
        // The folders that are empty now go too, as git has none; one with something in it stays.
        for folder in Path::new(plain).ancestors().skip(1).filter(|folder| !folder.as_os_str().is_empty()) {
            if std::fs::remove_dir(repo.join(folder)).is_err() {
                break;
            }
        }
        Ok(())
    };
    for change in &changes {
        let path = change.path.as_str();
        if change.kind == "?" {
            remove_new(path)?;
        } else if let Some((_, old)) = renames.iter().find(|(new, _)| new == path) {
            // whatever its kind: a renamed file that was edited afterwards counts as modified
            restore(old)?;
            if in_head(path) {
                restore(path)?;
            } else {
                remove_new(path)?;
            }
        } else if in_head(path) {
            restore(path)?;
        } else {
            remove_new(path)?;
        }
    }
    Ok(match changes.len() {
        1 => format!("Rolled back {}.", changes[0].path),
        n => format!("Rolled back {n} files."),
    })
}

/// Whether folder `dir` is, or has somewhere in it, a clone or worktree. Links are not followed.
fn holds_repository(dir: &Path) -> bool {
    let is_dir = |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir());
    is_dir(dir)
        && (dir.join(".git").symlink_metadata().is_ok()
            || std::fs::read_dir(dir).into_iter().flatten().flatten().any(|entry| holds_repository(&entry.path())))
}

// ----- remembered choices ----------------------------------------------------------------------

/// Git choices the app remembers between runs, in `<config dir>/tandom/git.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GitPrefs {
    pub update_method: UpdateMethod,
    /// The branches starred in the branches popup (by name, in every repo). As in PhpStorm,
    /// `main` and `master` are favourites until they are unstarred.
    pub favorite_branches: Vec<String>,
}

impl Default for GitPrefs {
    fn default() -> Self {
        GitPrefs { update_method: UpdateMethod::default(), favorite_branches: vec!["main".into(), "master".into()] }
    }
}

fn prefs_file() -> std::path::PathBuf {
    crate::state::default_file().with_file_name("git.json")
}

impl GitPrefs {
    /// Never fails: a missing or broken file gives the defaults.
    pub fn load() -> GitPrefs {
        std::fs::read_to_string(prefs_file()).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let path = prefs_file();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        crate::files::write_text(&path, &(text + "\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    use crate::test_support::{commit_all, git, init_repo};

    fn identity(dir: &Path) {
        git(dir, &["config", "user.name", "t"]);
        git(dir, &["config", "user.email", "t@t"]);
    }

    /// `<tmp>/origin.git` (bare), `<tmp>/work` (clone with one pushed commit on `main`) and
    /// `<tmp>/other` (a second clone, to make the remote move).
    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let origin = root.join("origin.git");
        fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-q", "--bare", "-b", "main"]);
        let work = root.join("work");
        init_repo(&work, "main");
        fs::write(work.join("a.txt"), "a\n").unwrap();
        fs::write(work.join("b.txt"), "b\n").unwrap();
        commit_all(&work, "init");
        git(&work, &["remote", "add", "origin", origin.to_str().unwrap()]);
        git(&work, &["push", "-q", "-u", "origin", "main"]);
        let other = root.join("other");
        git(&root, &["clone", "-q", origin.to_str().unwrap(), "other"]);
        identity(&other);
        (tmp, origin, work, other)
    }

    fn remote_commit(other: &Path, file: &str, text: &str) {
        git(other, &["pull", "-q"]);
        fs::write(other.join(file), text).unwrap();
        git(other, &["add", "."]);
        git(other, &["commit", "-q", "-m", &format!("remote {file}")]);
        git(other, &["push", "-q"]);
    }

    fn head(dir: &Path) -> String {
        git(dir, &["rev-parse", "HEAD"])
    }

    #[test]
    fn fetch_sees_remote_commits_without_touching_the_branch() {
        let (_tmp, _origin, work, other) = fixture();
        assert_eq!(fetch(&work).unwrap(), "Fetched. Nothing new for this branch.");
        remote_commit(&other, "c.txt", "c\n");
        let before = head(&work);
        assert_eq!(fetch(&work).unwrap(), "Fetched. 1 commit to pull.");
        assert_eq!(head(&work), before);
        assert!(!work.join("c.txt").exists());
        assert_eq!(git(&work, &["rev-parse", "origin/main"]), head(&other));
    }

    #[test]
    fn fetch_without_remote_says_so() {
        let tmp = tempfile::tempdir().unwrap();
        git(tmp.path(), &["init", "-q", "-b", "main"]);
        assert_eq!(fetch(tmp.path()).unwrap_err().kind, GitErrorKind::NoUpstream);
        assert_eq!(push(tmp.path()).unwrap_err().kind, GitErrorKind::NoUpstream);
    }

    #[test]
    fn pull_fast_forwards_and_keeps_local_changes() {
        let (_tmp, _origin, work, other) = fixture();
        assert_eq!(pull(&work, false).unwrap(), "Already up to date.");
        remote_commit(&other, "c.txt", "c\n");
        remote_commit(&other, "d.txt", "d\n");
        fs::write(work.join("a.txt"), "local edit\n").unwrap();
        assert_eq!(pull(&work, false).unwrap(), "Pulled 2 commits.");
        assert_eq!(head(&work), head(&other));
        assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "local edit\n");
    }

    #[test]
    fn pull_refuses_to_merge_and_rebase_is_a_separate_step() {
        let (_tmp, _origin, work, other) = fixture();
        remote_commit(&other, "c.txt", "c\n");
        fs::write(work.join("local.txt"), "mine\n").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-q", "-m", "local"]);
        let before = head(&work);

        let refused = pull(&work, false).unwrap_err();
        assert_eq!(refused.kind, GitErrorKind::CannotFastForward, "{}", refused.message);
        assert_eq!(head(&work), before, "a refused pull changes nothing");
        assert!(!work.join("c.txt").exists());

        assert_eq!(pull(&work, true).unwrap(), "Pulled with rebase (2 new commits).");
        assert!(work.join("c.txt").exists() && work.join("local.txt").exists());
        // Linear history: the local commit sits on top of the remote one, no merge commit.
        assert_eq!(git(&work, &["rev-list", "--merges", "--count", "HEAD"]), "0");
        assert_eq!(git(&work, &["rev-parse", "HEAD~1"]), head(&other));
    }

    #[test]
    fn rebase_with_conflict_stops_and_abort_undoes_it() {
        let (_tmp, _origin, work, other) = fixture();
        remote_commit(&other, "a.txt", "theirs\n");
        fs::write(work.join("a.txt"), "mine\n").unwrap();
        git(&work, &["commit", "-q", "-am", "mine"]);
        let before = head(&work);
        let error = pull(&work, true).unwrap_err();
        assert_eq!(error.kind, GitErrorKind::Conflict, "{}", error.message);
        assert!(rebase_in_progress(&work));
        assert_eq!(crate::conflicts::conflicted(&work).len(), 1);
        // nothing else can start meanwhile
        assert_eq!(pull(&work, true).unwrap_err().kind, GitErrorKind::Invalid);
        crate::conflicts::abort(&work).unwrap();
        assert_eq!(head(&work), before);
        assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "mine\n");
        assert!(!rebase_in_progress(&work));
        assert_eq!(git(&work, &["status", "--porcelain"]), "");
    }

    #[test]
    fn rebase_with_uncommitted_changes_is_refused_by_git() {
        let (_tmp, _origin, work, other) = fixture();
        remote_commit(&other, "c.txt", "c\n");
        fs::write(work.join("local.txt"), "mine\n").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-q", "-m", "local"]);
        fs::write(work.join("a.txt"), "dirty\n").unwrap();
        let error = pull(&work, true).unwrap_err();
        assert_eq!(error.kind, GitErrorKind::LocalChanges, "{}", error.message);
        assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "dirty\n");
    }

    #[test]
    fn pull_without_upstream_is_reported() {
        let (_tmp, _origin, work, _other) = fixture();
        git(&work, &["switch", "-q", "-c", "feature/x"]);
        let error = pull(&work, false).unwrap_err();
        assert_eq!(error.kind, GitErrorKind::NoUpstream, "{}", error.message);
    }

    #[test]
    fn push_sends_commits_and_sets_the_upstream_of_a_new_branch() {
        let (_tmp, origin, work, _other) = fixture();
        assert_eq!(push(&work).unwrap(), "Nothing to push.");
        fs::write(work.join("a.txt"), "a2\n").unwrap();
        git(&work, &["commit", "-q", "-am", "a2"]);
        assert_eq!(push(&work).unwrap(), "Pushed 1 commit of main.");
        assert_eq!(git(&origin, &["rev-parse", "main"]), head(&work));

        git(&work, &["switch", "-q", "-c", "feature/x"]);
        fs::write(work.join("a.txt"), "a3\n").unwrap();
        git(&work, &["commit", "-q", "-am", "a3"]);
        assert_eq!(push(&work).unwrap(), "Pushed feature/x to origin (new remote branch).");
        assert_eq!(git(&origin, &["rev-parse", "feature/x"]), head(&work));
        assert_eq!(upstream(&work).as_deref(), Some("origin/feature/x"));
    }

    #[test]
    fn push_never_forces() {
        let (_tmp, origin, work, other) = fixture();
        remote_commit(&other, "c.txt", "c\n");
        fs::write(work.join("a.txt"), "mine\n").unwrap();
        git(&work, &["commit", "-q", "-am", "mine"]);
        let remote_before = git(&origin, &["rev-parse", "main"]);
        let error = push(&work).unwrap_err();
        assert_eq!(error.kind, GitErrorKind::Rejected, "{}", error.message);
        assert!(error.message.contains("Pull first"), "{}", error.message);
        assert_eq!(git(&origin, &["rev-parse", "main"]), remote_before);
    }

    /// Pulling does not help when a hook or the server refuses the push, so that is not the advice.
    #[cfg(unix)]
    #[test]
    fn a_push_that_is_refused_is_not_told_to_pull() {
        use std::os::unix::fs::PermissionsExt;
        let (_tmp, origin, work, _other) = fixture();
        fs::write(work.join("a.txt"), "mine\n").unwrap();
        git(&work, &["commit", "-q", "-am", "mine"]);
        let hook = |path: std::path::PathBuf, says: &str| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, format!("#!/bin/sh\necho '{says}' >&2\nexit 1\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        };

        hook(origin.join("hooks/pre-receive"), "main is protected");
        let error = push(&work).unwrap_err();
        assert_eq!(error.kind, GitErrorKind::Other, "{}", error.message);
        assert!(error.message.contains("[remote rejected]") && !error.message.contains("Pull first"), "{}", error.message);

        hook(work.join(".git/hooks/pre-push"), "the tests fail");
        let error = push(&work).unwrap_err();
        assert_eq!(error.kind, GitErrorKind::Other, "{}", error.message);
        assert!(error.message.contains("the tests fail") && !error.message.contains("Pull first"), "{}", error.message);
    }

    #[test]
    fn a_push_without_the_workflow_scope_says_to_sign_in_again() {
        let result = GitResult {
            code: Some(1),
            stdout: String::new(),
            stderr: " ! [remote rejected] main -> main (refusing to allow an OAuth App to create or update workflow `.github/workflows/build.yml` without `workflow` scope)\nerror: failed to push some refs to 'https://github.com/a/b.git'\n".into(),
        };
        let error = push_failure(&result, Path::new("/repo"), "Pull first.");
        assert!(error.message.contains("Settings → Git accounts") && !error.message.contains("Pull first"), "{}", error.message);
    }

    #[test]
    fn commit_takes_exactly_the_ticked_paths() {
        let (_tmp, _origin, work, _other) = fixture();
        fs::write(work.join("a.txt"), "a changed\n").unwrap(); // modified, ticked
        fs::write(work.join("b.txt"), "b changed\n").unwrap(); // modified, not ticked
        fs::write(work.join("new file.txt"), "new\n").unwrap(); // untracked, ticked
        fs::create_dir_all(work.join("dir/sub")).unwrap();
        fs::write(work.join("dir/sub/x.txt"), "x\n").unwrap(); // untracked folder, ticked
        fs::write(work.join("staged.txt"), "staged\n").unwrap(); // staged before, not ticked
        git(&work, &["add", "staged.txt"]);
        fs::write(work.join("[odd]*.txt"), "odd\n").unwrap(); // glob characters, ticked
        fs::write(work.join("other.txt"), "other\n").unwrap(); // untracked, not ticked

        let paths: Vec<String> = ["a.txt", "new file.txt", "dir/", "[odd]*.txt"].iter().map(|p| p.to_string()).collect();
        let done = commit(&work, &paths, "  Subject line\n\nBody text\n").unwrap();
        assert!(done.starts_with("Committed 4 files (") && done.ends_with("): Subject line"), "{done}");

        let mut committed: Vec<String> =
            git(&work, &["show", "--name-only", "--format=", "HEAD"]).lines().map(String::from).collect();
        committed.sort();
        assert_eq!(committed, ["[odd]*.txt", "a.txt", "dir/sub/x.txt", "new file.txt"].map(String::from));
        assert_eq!(git(&work, &["log", "-1", "--format=%B"]), "Subject line\n\nBody text");
        // The rest is exactly as it was: b.txt modified, staged.txt still staged, other.txt untracked.
        let mut left: Vec<String> = git::run(&work, &["status", "--porcelain"]).stdout.lines().map(String::from).collect();
        left.sort();
        assert_eq!(left, [" M b.txt", "?? other.txt", "A  staged.txt"].map(String::from));
    }

    #[test]
    fn partial_commit_takes_only_the_ticked_blocks() {
        let (_tmp, _origin, work, _other) = fixture();
        fs::write(work.join("a.txt"), "1\n2\n3\n4\n5\n6\n7\n8\n").unwrap();
        git(&work, &["commit", "-qam", "eight lines"]);
        // two blocks far apart in a.txt, a whole change in b.txt, something staged before
        fs::write(work.join("a.txt"), "ONE\n2\n3\n4\n5\n6\n7\nEIGHT\n").unwrap();
        fs::write(work.join("b.txt"), "b changed\n").unwrap();
        fs::write(work.join("staged.txt"), "staged\n").unwrap();
        git(&work, &["add", "staged.txt"]);
        let diff = file_diff(&work, "a.txt", &Version::Rev("HEAD".into()), &Version::WorkTree).unwrap();
        assert_eq!(diff.changes.len(), 2);
        let partial = [PartialFile { path: "a.txt".into(), excluded: vec![diff.changes[1]], seen: diff.changes.clone() }];
        let paths = vec!["a.txt".to_string(), "b.txt".to_string()];
        let done = commit_partial(&work, &paths, &partial, "part", false).unwrap();
        assert!(done.starts_with("Committed 2 files, 1 of them in part ("), "{done}");
        assert_eq!(git(&work, &["show", "HEAD:a.txt"]), "ONE\n2\n3\n4\n5\n6\n7\n8");
        assert_eq!(git(&work, &["show", "HEAD:b.txt"]), "b changed");
        // the left-out block is a local change again, staged.txt is still staged, the file on
        // disk is untouched
        let mut left: Vec<String> = git::run(&work, &["status", "--porcelain"]).stdout.lines().map(String::from).collect();
        left.sort();
        assert_eq!(left, [" M a.txt", "A  staged.txt"].map(String::from));
        assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "ONE\n2\n3\n4\n5\n6\n7\nEIGHT\n");
        let git_dir = work.join(".git");
        assert!(!fs::read_dir(&git_dir).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with("tandom-commit")));

        // the rest later; a file changed since its blocks were picked is refused
        let diff = file_diff(&work, "a.txt", &Version::Rev("HEAD".into()), &Version::WorkTree).unwrap();
        let stale = [PartialFile { path: "a.txt".into(), excluded: vec![diff.changes[0]], seen: Vec::new() }];
        fs::write(work.join("a.txt"), "ONE\n2\n3\n4\n5\n6\nseven\nEIGHT\n").unwrap();
        let err = commit_partial(&work, &["a.txt".into()], &stale, "x", false).unwrap_err();
        assert!(err.message.contains("changed since you picked"), "{}", err.message);
        // a change made after the diff was read (a new block) is refused, not committed unseen
        let diff = file_diff(&work, "a.txt", &Version::Rev("HEAD".into()), &Version::WorkTree).unwrap();
        let picked = [PartialFile { path: "a.txt".into(), excluded: vec![diff.changes[0]], seen: diff.changes.clone() }];
        fs::write(work.join("a.txt"), "ONE\nTWO\n3\n4\n5\n6\nseven\nEIGHT\n").unwrap();
        assert!(commit_partial(&work, &["a.txt".into()], &picked, "x", false).unwrap_err().message.contains("changed since you picked"));
        // everything unticked: nothing to commit
        let diff = file_diff(&work, "a.txt", &Version::Rev("HEAD".into()), &Version::WorkTree).unwrap();
        let none = [PartialFile { path: "a.txt".into(), excluded: diff.changes.clone(), seen: diff.changes.clone() }];
        assert!(commit_partial(&work, &["a.txt".into()], &none, "x", false).unwrap_err().message.contains("nothing to commit"));
    }

    #[test]
    fn partial_commit_of_a_new_file_and_amend() {
        let (_tmp, _origin, work, _other) = fixture();
        fs::write(work.join("new.sh"), "echo one\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(work.join("new.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        commit(&work, &["new.sh".into()], "new").unwrap();
        fs::write(work.join("new.sh"), "echo zero\necho one\necho two\n").unwrap();
        let diff = file_diff(&work, "new.sh", &Version::Rev("HEAD".into()), &Version::WorkTree).unwrap();
        assert_eq!(diff.changes.len(), 2);
        let partial = [PartialFile { path: "new.sh".into(), excluded: vec![diff.changes[0]], seen: diff.changes.clone() }];
        commit_partial(&work, &["new.sh".into()], &partial, "amended", true).unwrap();
        assert_eq!(git(&work, &["log", "--format=%s"]), "amended\ninit", "amend replaced the last commit");
        assert_eq!(git(&work, &["show", "HEAD:new.sh"]), "echo one\necho two");
        assert!(git(&work, &["ls-tree", "HEAD", "new.sh"]).starts_with("100755"), "the mode is kept");
        assert_eq!(git::run(&work, &["status", "--porcelain"]).out(), "M new.sh");
    }

    #[test]
    fn revert_change_undoes_one_block() {
        let (_tmp, _origin, work, _other) = fixture();
        fs::write(work.join("a.txt"), "1\n2\n3\n4\n5\n").unwrap();
        git(&work, &["commit", "-qam", "five"]);
        fs::write(work.join("a.txt"), "ONE\n2\n3\n4\nFIVE\nsix\n").unwrap();
        let diff = file_diff(&work, "a.txt", &Version::Rev("HEAD".into()), &Version::WorkTree).unwrap();
        assert_eq!(diff.changes.len(), 2);
        revert_change(&work, "a.txt", &diff.changes[1]).unwrap();
        assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "ONE\n2\n3\n4\n5\n");
        // a new file is not emptied: Rollback is the way to delete it
        fs::write(work.join("new.txt"), "x\n").unwrap();
        let new = file_diff(&work, "new.txt", &Version::Rev("HEAD".into()), &Version::WorkTree).unwrap();
        assert!(revert_change(&work, "new.txt", &new.changes[0]).is_err());
        assert_eq!(fs::read_to_string(work.join("new.txt")).unwrap(), "x\n");
        // the block is gone now: a second revert of it is refused, the file is left alone
        assert!(revert_change(&work, "a.txt", &diff.changes[1]).is_err());
        assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "ONE\n2\n3\n4\n5\n");
    }

    #[test]
    fn commit_handles_deletions_and_renames() {
        let (_tmp, _origin, work, _other) = fixture();
        fs::remove_file(work.join("a.txt")).unwrap();
        git(&work, &["mv", "b.txt", "c.txt"]);
        let status = crate::git::RepoStatus::read(&work);
        let kinds: Vec<(&str, &str)> = status.files.iter().map(|f| (f.path.as_str(), f.kind.as_str())).collect();
        assert_eq!(kinds, [("a.txt", "D"), ("c.txt", "R")]);
        let paths: Vec<String> = status.files.iter().map(|f| f.path.clone()).collect();
        commit(&work, &paths, "remove and rename").unwrap();
        assert_eq!(git(&work, &["status", "--porcelain"]), "");
        assert_eq!(git(&work, &["ls-files"]), "c.txt");

        // A removal that was already staged (`git rm`) can be committed too.
        git(&work, &["rm", "-q", "c.txt"]);
        commit(&work, &["c.txt".to_string()], "remove the last file").unwrap();
        assert_eq!(git(&work, &["status", "--porcelain"]), "");
        assert_eq!(git(&work, &["ls-files"]), "");
    }

    #[test]
    fn commit_refuses_empty_input_and_nothing_to_commit() {
        let (_tmp, _origin, work, _other) = fixture();
        let before = head(&work);
        assert_eq!(commit(&work, &["a.txt".into()], "  ").unwrap_err().kind, GitErrorKind::Invalid);
        assert_eq!(commit(&work, &[], "msg").unwrap_err().kind, GitErrorKind::Invalid);
        let nothing = commit(&work, &["a.txt".into()], "msg").unwrap_err();
        assert_eq!(nothing.kind, GitErrorKind::Invalid, "{}", nothing.message);
        assert_eq!(head(&work), before);
    }

    #[test]
    fn branches_create_switch_and_refusal() {
        let (_tmp, _origin, work, other) = fixture();
        // A branch that only exists on the remote.
        git(&other, &["switch", "-q", "-c", "release/1"]);
        fs::write(other.join("a.txt"), "release\n").unwrap();
        git(&other, &["commit", "-q", "-am", "release"]);
        git(&other, &["push", "-q", "-u", "origin", "release/1"]);
        fetch(&work).unwrap();

        assert_eq!(create_branch(&work, "feature/y").unwrap(), "Created branch feature/y and switched to it.");
        assert_eq!(create_branch(&work, "feature/y").unwrap_err().kind, GitErrorKind::Other); // exists
        assert_eq!(create_branch(&work, "bad name").unwrap_err().kind, GitErrorKind::Invalid);
        assert_eq!(create_branch(&work, "--force").unwrap_err().kind, GitErrorKind::Invalid);
        let list = branches(&work).unwrap();
        assert_eq!(list.current.as_deref(), Some("feature/y"));
        assert_eq!(list.local, ["feature/y", "main"]);
        assert_eq!(list.remote_only, ["release/1"]);

        // Local changes that the other branch would overwrite: refused, nothing lost.
        fs::write(work.join("a.txt"), "my unsaved work\n").unwrap();
        let refused = switch_branch(&work, "release/1").unwrap_err();
        assert_eq!(refused.kind, GitErrorKind::LocalChanges, "{}", refused.message);
        assert_eq!(current_branch(&work).as_deref(), Some("feature/y"));
        assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "my unsaved work\n");

        // Changes that are not in the way come along.
        assert_eq!(switch_branch(&work, "main").unwrap(), "Switched to main.");
        assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "my unsaved work\n");
        git(&work, &["checkout", "-q", "--", "a.txt"]);
        assert_eq!(switch_branch(&work, "release/1").unwrap(), "Switched to release/1.");
        assert_eq!(upstream(&work).as_deref(), Some("origin/release/1"));
        assert_eq!(switch_branch(&work, "nope").unwrap_err().kind, GitErrorKind::Other);
    }

    fn local_commit(work: &Path, file: &str, text: &str) {
        fs::write(work.join(file), text).unwrap();
        git(work, &["add", "."]);
        git(work, &["commit", "-q", "-m", &format!("local {file}")]);
    }

    #[test]
    fn update_fast_forwards_and_keeps_local_changes() {
        let (_tmp, _origin, work, other) = fixture();
        assert_eq!(update(&work, UpdateMethod::Merge).unwrap(), "Already up to date.");
        remote_commit(&other, "c.txt", "c\n");
        fs::write(work.join("a.txt"), "local edit\n").unwrap();
        assert_eq!(update(&work, UpdateMethod::Rebase).unwrap(), "Updated main with 1 commit (fast-forward).");
        assert_eq!(head(&work), head(&other));
        assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "local edit\n");
    }

    #[test]
    fn update_merges_or_rebases_diverged_branches() {
        let (_tmp, _origin, work, other) = fixture();
        remote_commit(&other, "c.txt", "c\n");
        local_commit(&work, "local.txt", "mine\n");
        assert_eq!(update(&work, UpdateMethod::Merge).unwrap(), "Merged 1 commit from origin/main.");
        assert_eq!(git(&work, &["rev-list", "--merges", "--count", "HEAD"]), "1");
        assert!(work.join("c.txt").exists() && work.join("local.txt").exists());

        let (_tmp2, _origin2, work2, other2) = fixture();
        remote_commit(&other2, "c.txt", "c\n");
        local_commit(&work2, "local.txt", "mine\n");
        assert_eq!(update(&work2, UpdateMethod::Rebase).unwrap(), "Rebased main onto origin/main (1 new commit).");
        assert_eq!(git(&work2, &["rev-list", "--merges", "--count", "HEAD"]), "0");
        assert_eq!(git(&work2, &["rev-parse", "HEAD~1"]), head(&other2));
    }

    #[test]
    fn update_refuses_uncommitted_changes_when_it_has_to_merge() {
        let (_tmp, _origin, work, other) = fixture();
        remote_commit(&other, "c.txt", "c\n");
        local_commit(&work, "local.txt", "mine\n");
        fs::write(work.join("b.txt"), "dirty\n").unwrap();
        let before = head(&work);
        for method in [UpdateMethod::Merge, UpdateMethod::Rebase] {
            let error = update(&work, method).unwrap_err();
            assert_eq!(error.kind, GitErrorKind::LocalChanges, "{}", error.message);
            assert_eq!(head(&work), before);
            assert_eq!(fs::read_to_string(work.join("b.txt")).unwrap(), "dirty\n");
        }
    }

    #[test]
    fn update_with_conflicts_stops_for_both_methods() {
        for method in [UpdateMethod::Merge, UpdateMethod::Rebase] {
            let (_tmp, _origin, work, other) = fixture();
            remote_commit(&other, "a.txt", "theirs\n");
            local_commit(&work, "a.txt", "mine\n");
            let before = head(&work);
            let error = update(&work, method).unwrap_err();
            assert_eq!(error.kind, GitErrorKind::Conflict, "{method:?}: {}", error.message);
            assert!(rebase_in_progress(&work) || merge_in_progress(&work));
            assert_eq!(update(&work, method).unwrap_err().kind, GitErrorKind::Invalid);
            crate::conflicts::abort(&work).unwrap();
            assert_eq!(head(&work), before);
            assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "mine\n");
            assert!(!rebase_in_progress(&work) && !merge_in_progress(&work));
            assert_eq!(git(&work, &["status", "--porcelain"]), "");
        }
    }

    #[test]
    fn update_without_upstream_is_reported() {
        let (_tmp, _origin, work, _other) = fixture();
        git(&work, &["switch", "-q", "-c", "feature/x"]);
        assert_eq!(update(&work, UpdateMethod::Merge).unwrap_err().kind, GitErrorKind::NoUpstream);
    }

    #[test]
    fn update_from_base_takes_the_remote_base_branch() {
        let (_tmp, _origin, work, other) = fixture();
        git(&work, &["switch", "-q", "-c", "feature/x"]);
        local_commit(&work, "x.txt", "x\n");
        // main moved on in the remote only; the local main is behind
        remote_commit(&other, "c.txt", "c\n");
        fs::write(work.join("a.txt"), "dirty\n").unwrap();
        assert_eq!(update_from_base(&work, "main", false).unwrap_err().kind, GitErrorKind::LocalChanges);
        git(&work, &["checkout", "-q", "--", "a.txt"]);
        assert_eq!(update_from_base(&work, "main", false).unwrap(), "Merged origin/main into feature/x.");
        assert!(work.join("c.txt").exists());
        assert_eq!(update_from_base(&work, "main", false).unwrap(), "Already up to date.");

        remote_commit(&other, "d.txt", "d\n");
        assert_eq!(update_from_base(&work, "main", true).unwrap(), "Rebased feature/x onto origin/main.");
        assert!(work.join("d.txt").exists());
        // a base the remote does not have is taken locally
        git(&work, &["branch", "local-only", "HEAD~1"]);
        assert_eq!(update_from_base(&work, "local-only", false).unwrap(), "Already up to date.");
        assert_eq!(update_from_base(&work, "nope", false).unwrap_err().kind, GitErrorKind::Invalid);
        assert_eq!(update_from_base(&work, "", false).unwrap_err().kind, GitErrorKind::Invalid);
    }

    #[test]
    fn merge_and_rebase_branches_refuse_safely() {
        let (_tmp, _origin, work, _other) = fixture();
        git(&work, &["switch", "-q", "-c", "topic"]);
        local_commit(&work, "topic.txt", "t\n");
        git(&work, &["switch", "-q", "main"]);
        local_commit(&work, "main.txt", "m\n");

        assert_eq!(merge_branch(&work, "main").unwrap_err().kind, GitErrorKind::Invalid);
        assert_eq!(merge_branch(&work, "--all").unwrap_err().kind, GitErrorKind::Invalid);
        assert_eq!(merge_branch(&work, "nope").unwrap_err().kind, GitErrorKind::Invalid);
        fs::write(work.join("a.txt"), "dirty\n").unwrap();
        assert_eq!(merge_branch(&work, "topic").unwrap_err().kind, GitErrorKind::LocalChanges);
        assert_eq!(rebase_onto(&work, "topic").unwrap_err().kind, GitErrorKind::LocalChanges);
        git(&work, &["checkout", "-q", "--", "a.txt"]);

        assert_eq!(merge_branch(&work, "topic").unwrap(), "Merged topic into main.");
        assert!(work.join("topic.txt").exists());
        assert_eq!(merge_branch(&work, "topic").unwrap(), "Already up to date.");

        // Rebase topic onto main.
        git(&work, &["switch", "-q", "-c", "topic2", "topic"]);
        local_commit(&work, "t2.txt", "t2\n");
        git(&work, &["switch", "-q", "main"]);
        local_commit(&work, "m2.txt", "m2\n");
        git(&work, &["switch", "-q", "topic2"]);
        assert_eq!(rebase_onto(&work, "main").unwrap(), "Rebased topic2 onto main.");
        assert_eq!(git(&work, &["rev-parse", "HEAD~1"]), git(&work, &["rev-parse", "main"]));
    }

    #[test]
    fn merge_and_rebase_conflicts_stop_and_can_be_aborted() {
        let (_tmp, _origin, work, _other) = fixture();
        git(&work, &["switch", "-q", "-c", "topic"]);
        local_commit(&work, "a.txt", "topic\n");
        git(&work, &["switch", "-q", "main"]);
        local_commit(&work, "a.txt", "main\n");
        let before = head(&work);
        let merge = merge_branch(&work, "topic").unwrap_err();
        assert_eq!(merge.kind, GitErrorKind::Conflict, "{}", merge.message);
        assert!(merge_in_progress(&work));
        // a commit from the Commit view is refused while it is in progress
        let message = commit_partial(&work, &["a.txt".to_string()], &[], "x", false).unwrap_err().message;
        assert!(message.contains("merge is in progress"), "{message}");
        crate::conflicts::abort(&work).unwrap();
        assert_eq!(head(&work), before);
        assert!(!merge_in_progress(&work));
        let rebase = rebase_onto(&work, "topic").unwrap_err();
        assert_eq!(rebase.kind, GitErrorKind::Conflict, "{}", rebase.message);
        crate::conflicts::abort(&work).unwrap();
        assert_eq!(head(&work), before);
        assert!(!rebase_in_progress(&work));
        assert_eq!(git(&work, &["status", "--porcelain"]), "");
        assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "main\n");
    }

    #[test]
    fn delete_branch_is_safe() {
        let (_tmp, _origin, work, _other) = fixture();
        assert_eq!(delete_branch(&work, "main").unwrap_err().kind, GitErrorKind::Invalid); // current
        assert_eq!(delete_branch(&work, "nope").unwrap_err().kind, GitErrorKind::Invalid);
        assert_eq!(delete_branch(&work, "-D").unwrap_err().kind, GitErrorKind::Invalid);
        git(&work, &["branch", "merged"]);
        assert_eq!(delete_branch(&work, "merged").unwrap(), "Deleted branch merged.");
        git(&work, &["switch", "-q", "-c", "unmerged"]);
        local_commit(&work, "u.txt", "u\n");
        git(&work, &["switch", "-q", "main"]);
        let error = delete_branch(&work, "unmerged").unwrap_err();
        assert_eq!(error.kind, GitErrorKind::Invalid, "{}", error.message);
        assert!(git::ref_exists(&work, "refs/heads/unmerged"));
    }

    #[test]
    fn overview_and_new_branch_from_remote() {
        let (_tmp, _origin, work, other) = fixture();
        git(&other, &["switch", "-q", "-c", "release/1"]);
        local_commit(&other, "r.txt", "r\n");
        git(&other, &["push", "-q", "-u", "origin", "release/1"]);
        fetch(&work).unwrap();
        local_commit(&work, "x.txt", "x\n");
        let overview = branch_overview(&work).unwrap();
        assert_eq!(overview.current.as_deref(), Some("main"));
        assert_eq!(overview.local, vec![LocalBranch { name: "main".into(), upstream: Some("origin/main".into()), ahead: 1, behind: 0 }]);
        assert_eq!(overview.remote, ["origin/main", "origin/release/1"]);

        assert_eq!(create_branch_from(&work, "fix", "origin/release/1").unwrap(), "Created branch fix from origin/release/1 and switched to it.");
        assert!(work.join("r.txt").exists());
        assert_eq!(upstream(&work).as_deref(), Some("origin/release/1"));
        assert_eq!(create_branch_from(&work, "fix2", "nope").unwrap_err().kind, GitErrorKind::Invalid);

        let changed = compare_with(&work, "main").unwrap();
        let kinds: Vec<(&str, &str)> = changed.iter().map(|f| (f.path.as_str(), f.kind.as_str())).collect();
        assert_eq!(kinds, [("r.txt", "A"), ("x.txt", "D")]);
    }

    #[test]
    fn amend_changes_the_last_commit_unless_it_is_pushed() {
        let (_tmp, _origin, work, _other) = fixture();
        let pushed = amend(&work, &[], "reworded").unwrap_err();
        assert_eq!(pushed.kind, GitErrorKind::Invalid, "{}", pushed.message);
        local_commit(&work, "x.txt", "x\n");
        let count_before = git(&work, &["rev-list", "--count", "HEAD"]);
        fs::write(work.join("y.txt"), "y\n").unwrap();
        let done = amend(&work, &["y.txt".to_string()], "x and y").unwrap();
        assert!(done.starts_with("Amended the last commit"), "{done}");
        assert_eq!(git(&work, &["rev-list", "--count", "HEAD"]), count_before);
        assert_eq!(last_commit_message(&work).as_deref(), Some("x and y"));
        let files = git(&work, &["show", "--name-only", "--format=", "HEAD"]);
        assert_eq!(files, "x.txt\ny.txt");
    }

    #[test]
    fn outgoing_lists_commits_to_push() {
        let (_tmp, _origin, work, _other) = fixture();
        assert!(outgoing(&work).unwrap().commits.is_empty());
        local_commit(&work, "x.txt", "x\n");
        let out = outgoing(&work).unwrap();
        assert_eq!((out.branch.as_str(), out.target.as_str(), out.new_branch), ("main", "origin/main", false));
        assert!(out.commits.len() == 1 && out.commits[0].ends_with(" local x.txt"), "{:?}", out.commits);
        git(&work, &["switch", "-q", "-c", "feature/z"]);
        let out = outgoing(&work).unwrap();
        assert_eq!((out.target.as_str(), out.new_branch, out.commits.len()), ("origin/feature/z", true, 1));
    }

    #[test]
    fn ignore_appends_to_gitignore_once() {
        let (_tmp, _origin, work, _other) = fixture();
        fs::write(work.join("new.txt"), "new\n").unwrap();
        fs::create_dir(work.join("build")).unwrap();
        fs::write(work.join("build/out.o"), "o").unwrap();
        fs::write(work.join(".gitignore"), "*.log").unwrap();
        ignore(&work, "new.txt").unwrap();
        ignore(&work, "build/").unwrap();
        assert!(ignore(&work, "new.txt").unwrap().contains("already"));
        assert!(ignore(&work, "../x").is_err());
        assert_eq!(fs::read_to_string(work.join(".gitignore")).unwrap(), "*.log\n/new.txt\n/build/\n");
        let status = git::RepoStatus::read(&work);
        assert!(status.files.iter().all(|f| f.path != "new.txt" && f.path != "build/"), "{:?}", status.files);
    }

    #[test]
    fn file_text_reads_both_versions() {
        let (_tmp, _origin, work, _other) = fixture();
        fs::write(work.join("a.txt"), "changed\n").unwrap();
        fs::write(work.join("new.txt"), "new\n").unwrap();
        fs::remove_file(work.join("b.txt")).unwrap();
        let head = Version::Rev("HEAD".into());
        assert_eq!(file_text(&work, "a.txt", &head).unwrap().as_deref(), Some("a\n"));
        assert_eq!(file_text(&work, "a.txt", &Version::WorkTree).unwrap().as_deref(), Some("changed\n"));
        assert_eq!(file_text(&work, "new.txt", &head).unwrap(), None);
        assert_eq!(file_text(&work, "b.txt", &Version::WorkTree).unwrap(), None);
        assert_eq!(file_text(&work, "b.txt", &head).unwrap().as_deref(), Some("b\n"));
        assert_eq!(file_text(&work, "../x", &Version::WorkTree).unwrap_err().kind, GitErrorKind::Invalid);
        assert_eq!(file_text(&work, "/etc/hosts", &Version::WorkTree).unwrap_err().kind, GitErrorKind::Invalid);
        fs::write(work.join("bin.dat"), b"a\0b").unwrap();
        assert_eq!(file_text(&work, "bin.dat", &Version::WorkTree).unwrap_err().kind, GitErrorKind::Invalid);
    }

    #[test]
    fn rollback_restores_every_kind_of_change() {
        let (_tmp, _origin, work, _other) = fixture();
        fs::write(work.join("a.txt"), "changed\n").unwrap(); // modified
        git(&work, &["add", "a.txt"]);
        fs::write(work.join("a.txt"), "changed again\n").unwrap(); // and modified after staging
        fs::remove_file(work.join("b.txt")).unwrap(); // deleted
        fs::write(work.join("added.txt"), "added\n").unwrap(); // added to the index
        git(&work, &["add", "added.txt"]);
        fs::create_dir_all(work.join("newdir/sub")).unwrap(); // untracked folder
        fs::write(work.join("newdir/sub/x.txt"), "x\n").unwrap();
        fs::write(work.join("keep.txt"), "keep\n").unwrap(); // untracked, not rolled back

        let paths: Vec<String> = ["a.txt", "b.txt", "added.txt", "newdir/sub/x.txt"].iter().map(|p| p.to_string()).collect();
        assert_eq!(rollback(&work, &paths).unwrap(), "Rolled back 4 files.");
        assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "a\n");
        assert_eq!(fs::read_to_string(work.join("b.txt")).unwrap(), "b\n");
        assert!(!work.join("added.txt").exists() && !work.join("newdir").exists());
        assert_eq!(git(&work, &["status", "--porcelain"]), "?? keep.txt");
    }

    #[test]
    fn rollback_of_a_rename_and_its_guards() {
        let (_tmp, _origin, work, _other) = fixture();
        git(&work, &["mv", "a.txt", "renamed.txt"]);
        assert_eq!(rollback(&work, &["renamed.txt".to_string()]).unwrap(), "Rolled back renamed.txt.");
        assert!(work.join("a.txt").exists() && !work.join("renamed.txt").exists());
        assert_eq!(git(&work, &["status", "--porcelain"]), "");

        // edited after the rename: git lists it as modified, the old name still comes back
        git(&work, &["mv", "a.txt", "renamed.txt"]);
        fs::write(work.join("renamed.txt"), "edited\n").unwrap();
        rollback(&work, &["renamed.txt".to_string()]).unwrap();
        assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "a\n");
        assert_eq!(git(&work, &["status", "--porcelain"]), "");

        // Guards: nothing is touched when one path is wrong.
        fs::write(work.join("a.txt"), "edit\n").unwrap();
        for bad in ["../outside", "/abs", "", "b.txt"] {
            let error = rollback(&work, &["a.txt".to_string(), bad.to_string()]).unwrap_err();
            assert_eq!(error.kind, GitErrorKind::Invalid, "{bad}: {}", error.message);
            assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "edit\n");
        }
        assert_eq!(rollback(&work, &[]).unwrap_err().kind, GitErrorKind::Invalid);
    }

    #[test]
    fn rollback_does_not_follow_links_out_of_the_repository() {
        let (tmp, _origin, work, _other) = fixture();
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("precious.txt"), "keep me\n").unwrap();
        fs::create_dir_all(work.join("linkdir")).unwrap();
        std::os::unix::fs::symlink(&outside, work.join("linkdir/to-outside")).unwrap();
        // a clone somewhere in an untracked folder is not thrown away with it
        crate::test_support::init_repo(&work.join("nested/deep/clone"), "main");
        std::fs::write(work.join("nested/a.txt"), "a").unwrap();
        std::fs::write(work.join("nested/deep/clone/c.txt"), "c").unwrap();
        crate::test_support::commit_all(&work.join("nested/deep/clone"), "c");
        let error = rollback(&work, &["nested/a.txt".to_string(), "nested/deep/clone/".to_string()]).unwrap_err();
        assert!(error.message.contains("a git repository of its own"), "{}", error.message);
        assert!(work.join("nested/a.txt").exists());
        std::fs::remove_dir_all(work.join("nested")).unwrap();
        rollback(&work, &["linkdir/to-outside".to_string()]).unwrap();
        assert!(!work.join("linkdir").exists());
        assert_eq!(fs::read_to_string(outside.join("precious.txt")).unwrap(), "keep me\n");
    }

    #[test]
    fn credential_failures_get_a_hint() {
        for text in [
            "fatal: could not read Username for 'https://github.com': terminal prompts disabled",
            "git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.",
            "remote: Invalid username or password.\nfatal: Authentication failed for 'https://example.com/x.git/'",
            "Host key verification failed.",
        ] {
            assert!(is_credential_failure(text), "{text}");
            let result = GitResult { code: Some(128), stdout: String::new(), stderr: text.to_string() };
            let error = failure(&result, "push", Path::new("/p/repo"));
            assert_eq!(error.kind, GitErrorKind::Credentials);
            assert!(error.message.starts_with(text) && error.message.contains("Run `git push` once in a terminal in /p/repo"), "{}", error.message);
        }
        assert!(!is_credential_failure("fatal: Not possible to fast-forward, aborting."));
        let timed_out = GitResult { code: None, stdout: String::new(), stderr: String::new() };
        assert!(failure(&timed_out, "fetch", Path::new("/p")).message.contains("did not finish in time"));
    }

    #[test]
    fn push_to_an_unreachable_https_remote_does_not_hang() {
        // No prompt can appear (GIT_TERMINAL_PROMPT=0): this must come back with an error.
        let (_tmp, _origin, work, _other) = fixture();
        git(&work, &["remote", "set-url", "origin", "https://127.0.0.1:1/nope.git"]);
        fs::write(work.join("a.txt"), "x\n").unwrap();
        git(&work, &["commit", "-q", "-am", "x"]);
        assert!(push(&work).is_err());
    }

    #[test]
    fn checkout_and_rebase_onto_current() {
        let (_tmp, _origin, work, _other) = fixture();
        git(&work, &["switch", "-q", "-c", "topic"]);
        local_commit(&work, "t.txt", "t\n");
        git(&work, &["switch", "-q", "main"]);
        local_commit(&work, "m.txt", "m\n");
        let main = head(&work);
        assert_eq!(checkout_and_rebase(&work, "topic").unwrap(), "Checked out topic and rebased it onto main.");
        assert_eq!(current_branch(&work).as_deref(), Some("topic"));
        assert_eq!(git(&work, &["rev-parse", "HEAD~1"]), main);
        assert!(work.join("m.txt").exists() && work.join("t.txt").exists());
        assert_eq!(checkout_and_rebase(&work, "topic").unwrap_err().kind, GitErrorKind::Invalid);
        fs::write(work.join("a.txt"), "dirty\n").unwrap();
        assert_eq!(checkout_and_rebase(&work, "main").unwrap_err().kind, GitErrorKind::LocalChanges);
    }

    #[test]
    fn checkout_and_rebase_a_remote_branch_creates_the_local_one() {
        let (_tmp, _origin, work, other) = fixture();
        git(&other, &["switch", "-q", "-c", "remote-only"]);
        local_commit(&other, "r.txt", "r\n");
        git(&other, &["push", "-q", "-u", "origin", "remote-only"]);
        fetch(&work).unwrap();
        local_commit(&work, "m.txt", "m\n");
        let done = checkout_and_rebase(&work, "origin/remote-only").unwrap();
        assert_eq!(done, "Checked out remote-only and rebased it onto main.");
        assert_eq!(upstream(&work).as_deref(), Some("origin/remote-only"));
        assert!(work.join("m.txt").exists() && work.join("r.txt").exists());
    }

    #[test]
    fn update_branch_fast_forwards_a_branch_that_is_not_checked_out() {
        let (_tmp, _origin, work, other) = fixture();
        git(&work, &["switch", "-q", "-c", "side"]);
        assert_eq!(update_branch(&work, "main").unwrap(), "main is up to date.");
        remote_commit(&other, "c.txt", "c\n");
        assert_eq!(update_branch(&work, "main").unwrap(), "Updated main (1 new commit).");
        assert_eq!(git(&work, &["rev-parse", "main"]), head(&other));
        assert_eq!(current_branch(&work).as_deref(), Some("side"));
        assert!(!work.join("c.txt").exists());
        // Own commits on main: not a fast-forward, nothing changes.
        git(&work, &["switch", "-q", "main"]);
        local_commit(&work, "own.txt", "o\n");
        let own = head(&work);
        git(&work, &["switch", "-q", "side"]);
        remote_commit(&other, "d.txt", "d\n");
        assert_eq!(update_branch(&work, "main").unwrap_err().kind, GitErrorKind::CannotFastForward);
        assert_eq!(git(&work, &["rev-parse", "main"]), own);
        assert_eq!(update_branch(&work, "side").unwrap_err().kind, GitErrorKind::Invalid);
    }

    #[test]
    fn push_branch_pushes_a_branch_that_is_not_checked_out() {
        let (_tmp, origin, work, _other) = fixture();
        git(&work, &["switch", "-q", "-c", "feature/p"]);
        local_commit(&work, "p.txt", "p\n");
        git(&work, &["switch", "-q", "main"]);
        let out = outgoing_of(&work, Some("feature/p")).unwrap();
        assert_eq!((out.target.as_str(), out.new_branch, out.commits.len()), ("origin/feature/p", true, 1));
        assert_eq!(push_branch(&work, "feature/p").unwrap(), "Pushed feature/p to origin (new remote branch).");
        assert_eq!(git(&origin, &["rev-parse", "feature/p"]), git(&work, &["rev-parse", "feature/p"]));
        assert_eq!(upstream_of(&work, "feature/p"), Some(("origin".into(), "feature/p".into())));
        assert_eq!(push_branch(&work, "feature/p").unwrap(), "Nothing to push for feature/p.");
        git(&work, &["switch", "-q", "feature/p"]);
        local_commit(&work, "q.txt", "q\n");
        git(&work, &["switch", "-q", "main"]);
        assert_eq!(push_branch(&work, "feature/p").unwrap(), "Pushed 1 commit of feature/p.");
        assert_eq!(current_branch(&work).as_deref(), Some("main"));
    }

    #[test]
    fn rename_branch_refuses_existing_names() {
        let (_tmp, _origin, work, _other) = fixture();
        git(&work, &["branch", "old"]);
        git(&work, &["branch", "taken"]);
        assert_eq!(rename_branch(&work, "old", "taken").unwrap_err().kind, GitErrorKind::Invalid);
        assert_eq!(rename_branch(&work, "old", "new").unwrap(), "Renamed old to new.");
        assert!(git::ref_exists(&work, "refs/heads/new") && !git::ref_exists(&work, "refs/heads/old"));
        assert_eq!(rename_branch(&work, "main", "trunk").unwrap(), "Renamed main to trunk.");
        assert_eq!(current_branch(&work).as_deref(), Some("trunk"));
    }

    #[test]
    fn pull_into_current_fetches_the_remote_branch_first() {
        let (_tmp, _origin, work, other) = fixture();
        git(&other, &["switch", "-q", "-c", "shared"]);
        local_commit(&other, "s.txt", "s\n");
        git(&other, &["push", "-q", "-u", "origin", "shared"]);
        fetch(&work).unwrap();
        local_commit(&other, "s2.txt", "s2\n");
        git(&other, &["push", "-q"]);
        // work only knows the first commit of shared; the pull fetches the second.
        assert_eq!(pull_into_current(&work, "origin/shared", false).unwrap(), "Merged origin/shared into main.");
        assert!(work.join("s2.txt").exists());
        assert_eq!(pull_into_current(&work, "shared", false).unwrap_err().kind, GitErrorKind::Invalid);
    }

    #[test]
    fn checkout_revision_detaches_on_tags_and_hashes() {
        let (_tmp, _origin, work, _other) = fixture();
        let first = head(&work);
        git(&work, &["tag", "v1"]);
        local_commit(&work, "x.txt", "x\n");
        assert_eq!(checkout_revision(&work, "v1").unwrap(), "Checked out v1 (detached HEAD).");
        assert_eq!(head(&work), first);
        assert_eq!(current_branch(&work), None);
        assert_eq!(checkout_revision(&work, "main").unwrap(), "Switched to main.");
        assert_eq!(checkout_revision(&work, "nope").unwrap_err().kind, GitErrorKind::Invalid);
        assert_eq!(checkout_revision(&work, "--orphan").unwrap_err().kind, GitErrorKind::Invalid);
    }

    #[test]
    fn diff_with_working_tree_sees_uncommitted_changes() {
        let (_tmp, _origin, work, _other) = fixture();
        git(&work, &["branch", "base"]);
        local_commit(&work, "x.txt", "x\n");
        fs::write(work.join("a.txt"), "changed\n").unwrap();
        let files = diff_with_working_tree(&work, "base").unwrap();
        let kinds: Vec<(&str, &str)> = files.iter().map(|f| (f.path.as_str(), f.kind.as_str())).collect();
        assert_eq!(kinds, [("a.txt", "M"), ("x.txt", "A")]);
    }

    #[test]
    fn prefs_default_to_main_and_master_as_favourites() {
        let prefs: GitPrefs = serde_json::from_str(r#"{"updateMethod":"rebase"}"#).unwrap();
        assert_eq!(prefs.update_method, UpdateMethod::Rebase);
        assert_eq!(prefs.favorite_branches, ["main", "master"]);
        let none: GitPrefs = serde_json::from_str(r#"{"favoriteBranches":[]}"#).unwrap();
        assert!(none.favorite_branches.is_empty());
    }

    #[test]
    fn update_fast_forward_only_asks_when_diverged() {
        let (_tmp, _origin, work, other) = fixture();
        assert_eq!(update_fast_forward(&work).unwrap(), "Already up to date.");
        remote_commit(&other, "c.txt", "c\n");
        assert_eq!(update_fast_forward(&work).unwrap(), "Updated main with 1 commit (fast-forward).");
        remote_commit(&other, "d.txt", "d\n");
        local_commit(&work, "own.txt", "o\n");
        let own = head(&work);
        assert_eq!(update_fast_forward(&work).unwrap_err().kind, GitErrorKind::CannotFastForward);
        assert_eq!(head(&work), own);
        assert!(update(&work, UpdateMethod::Rebase).unwrap().starts_with("Rebased main onto origin/main"));
    }
}
