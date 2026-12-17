//! The git menu: fetch, pull, push, commit, branches. Everything runs through the git runner
//! of `git.rs` (no credential prompts, timeouts) and only ever adds to a repository:
//!
//! - nothing here passes `--force`, resets, cleans, stashes or checks out over local changes;
//! - `pull` only fast-forwards; rebasing is a separate, explicit call, and a rebase that stops
//!   on a conflict is aborted so the checkout is as it was;
//! - `switch_branch` lets git refuse when local changes are in the way and reports that.
//!
//! All functions block (network, disk): call them from a background thread.

use std::path::Path;
use std::time::Duration;

use crate::git::{self, GitResult, FETCH_TIMEOUT};

/// Hooks (formatters, tests) can make a commit slow.
const COMMIT_TIMEOUT: Duration = Duration::from_secs(120);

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
    /// A rebase hit conflicts; it was aborted and the checkout is as before.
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
    fn new(kind: GitErrorKind, message: impl Into<String>) -> Self {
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
fn failure(result: &GitResult, command: &str, repo: &Path) -> GitError {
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
    } else if text.contains("[rejected]") || text.contains("failed to push some refs") {
        GitErrorKind::Rejected
    } else {
        GitErrorKind::Other
    };
    GitError::new(kind, message)
}

fn current_branch(repo: &Path) -> Option<String> {
    let result = git::run(repo, &["branch", "--show-current"]);
    Some(result.out()).filter(|name| result.ok() && !name.is_empty())
}

fn upstream(repo: &Path) -> Option<String> {
    let result = git::run(repo, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"]);
    Some(result.out()).filter(|name| result.ok() && !name.is_empty())
}

fn count(repo: &Path, range: &str) -> Option<u32> {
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
/// With `rebase`, local commits are replayed on top of the upstream; if that stops on a
/// conflict the rebase is aborted (`git rebase --abort`, which restores the branch exactly) and
/// the result is [`GitErrorKind::Conflict`]. git itself refuses to rebase with uncommitted
/// changes ([`GitErrorKind::LocalChanges`]).
pub fn pull(repo: &Path, rebase: bool) -> GitDone {
    let before = git::run(repo, &["rev-parse", "HEAD"]).out();
    let args: &[&str] = if rebase { &["pull", "--rebase"] } else { &["pull", "--ff-only"] };
    let result = git::run_timeout(repo, FETCH_TIMEOUT, args);
    if !result.ok() {
        let mut error = failure(&result, if rebase { "pull --rebase" } else { "pull" }, repo);
        if rebase && rebase_in_progress(repo) {
            let aborted = git::run(repo, &["rebase", "--abort"]);
            error = if aborted.ok() {
                GitError::new(
                    GitErrorKind::Conflict,
                    "The rebase ran into conflicts and was undone; your branch is as it was. Pull and solve the conflicts in a terminal or your IDE.",
                )
            } else {
                GitError::new(
                    GitErrorKind::Conflict,
                    format!("The rebase ran into conflicts and could not be undone ({}). Finish it in a terminal: `git rebase --continue` or `git rebase --abort`.", aborted.message()),
                )
            };
        } else if error.kind == GitErrorKind::CannotFastForward {
            error.message =
                "Your branch and the remote both have new commits, so it can not be fast-forwarded. Nothing was changed.".to_string();
        }
        return Err(error);
    }
    let after = git::run(repo, &["rev-parse", "HEAD"]).out();
    if before == after {
        return Ok("Already up to date.".to_string());
    }
    let pulled = count(repo, &format!("{before}..{after}")).unwrap_or(0);
    Ok(if rebase {
        format!("Pulled with rebase ({}).", plural(pulled, "new commit"))
    } else {
        format!("Pulled {}.", plural(pulled, "commit"))
    })
}

fn rebase_in_progress(repo: &Path) -> bool {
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
    let mut error = failure(&result, "push", repo);
    if error.kind == GitErrorKind::Rejected {
        error.message = format!("{}\nThe remote has commits you do not have. Pull first, then push again.", error.message);
    }
    Err(error)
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
    let message = message.trim();
    if message.is_empty() {
        return Err(GitError::new(GitErrorKind::Invalid, "Write a commit message first."));
    }
    if paths.is_empty() {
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
    let mut args = vec!["--literal-pathspecs", "commit", "--only", "-m", message, "--"];
    args.extend(all.iter().map(String::as_str));
    let result = git::run_timeout(repo, COMMIT_TIMEOUT, &args);
    if !result.ok() {
        let text = format!("{}\n{}", result.stdout, result.stderr).to_lowercase();
        if text.contains("nothing to commit") || text.contains("no changes added to commit") || text.contains("nothing added to commit") {
            return Err(GitError::new(GitErrorKind::Invalid, "There is nothing to commit in the ticked files."));
        }
        if text.contains("please tell me who you are") || text.contains("unable to auto-detect email") {
            return Err(GitError::new(
                GitErrorKind::Invalid,
                "git does not know your name and email yet. Run `git config --global user.name \"Your Name\"` and `git config --global user.email you@example.com` in a terminal.",
            ));
        }
        return Err(failure(&result, "commit", repo));
    }
    let short = git::run(repo, &["rev-parse", "--short", "HEAD"]).out();
    let subject = message.lines().next().unwrap_or_default();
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
            let new = entry.splitn(10, ' ').last().unwrap_or_default().to_string();
            if let Some(old) = entries.next() {
                renames.push((new, old.to_string()));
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

pub fn branches(repo: &Path) -> Result<BranchList, GitError> {
    let all = git::list_branches(repo).map_err(|message| GitError::new(GitErrorKind::Other, message))?;
    let mut remote_only: Vec<String> = all
        .remote
        .iter()
        .filter_map(|name| name.split_once('/').map(|(_, branch)| branch.to_string()))
        .filter(|branch| !all.local.contains(branch))
        .collect();
    remote_only.sort_by_key(|name| name.to_lowercase());
    remote_only.dedup();
    Ok(BranchList { current: current_branch(repo), local: all.local, remote_only })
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn git(dir: &Path, args: &[&str]) -> String {
        let r = git::run(dir, args);
        assert!(r.ok(), "git {args:?}: {}", r.message());
        r.out()
    }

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
        fs::create_dir_all(&work).unwrap();
        git(&work, &["init", "-q", "-b", "main"]);
        identity(&work);
        fs::write(work.join("a.txt"), "a\n").unwrap();
        fs::write(work.join("b.txt"), "b\n").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-q", "-m", "init"]);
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
    fn rebase_with_conflict_is_undone() {
        let (_tmp, _origin, work, other) = fixture();
        remote_commit(&other, "a.txt", "theirs\n");
        fs::write(work.join("a.txt"), "mine\n").unwrap();
        git(&work, &["commit", "-q", "-am", "mine"]);
        let before = head(&work);
        let error = pull(&work, true).unwrap_err();
        assert_eq!(error.kind, GitErrorKind::Conflict, "{}", error.message);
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
}
