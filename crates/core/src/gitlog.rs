//! The Git Log and Git History views: commits with the lanes of a commit graph, the files a
//! commit changed, and what can be done with a commit (PhpStorm's Log context menu): revert,
//! cherry-pick, undo the last commit, drop a commit, reset the current branch to it, and get a
//! file as it was in it.
//!
//! As in [`crate::gitops`], nothing here forces anything:
//!
//! - revert and cherry-pick refuse to start with uncommitted changes, or while a merge, rebase,
//!   revert or cherry-pick is in progress; when they stop on a conflict they are aborted, so the
//!   checkout is exactly as it was;
//! - "Undo Commit" only takes back the last commit when it is not pushed, and keeps its changes;
//! - "Drop Commit" only removes a commit that is not pushed; on a conflict the rebase is aborted;
//! - [`reset`] with [`ResetMode::Hard`] and [`get_revision`] throw away local changes on purpose.
//!   The UI must only call them after the user confirmed.
//!
//! All functions block: call them from a background thread.

use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::git;
use crate::gitops::{self, GitDone, GitError, GitErrorKind};

/// Hooks can make a commit (revert, cherry-pick) slow.
const COMMIT_TIMEOUT: Duration = Duration::from_secs(120);

/// How dates come out of git: in the local time zone.
const DATE_FORMAT: &str = "--date=format-local:%Y-%m-%d %H:%M";

/// The most branch names listed under "In branches" of a commit.
const MAX_CONTAINING: usize = 30;

/// What kind of name points at a commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefKind {
    /// `HEAD` itself (only shown on its own when it is detached).
    Head,
    /// A local branch; `current` is the checked-out one.
    Local { current: bool },
    Remote,
    Tag,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefLabel {
    pub name: String,
    pub kind: RefKind,
}

/// One commit of a log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogCommit {
    pub hash: String,
    /// As git rewrote them for a folder's history (only commits that touch the folder).
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    /// Seconds since 1970.
    pub time: i64,
    /// Local time, `YYYY-MM-DD HH:MM`.
    pub date: String,
    pub refs: Vec<RefLabel>,
    pub subject: String,
    /// A file's history: the file's name in this commit (it may have been renamed since).
    pub path: Option<String>,
    /// A file's history: the name before this commit, when the commit renamed it.
    pub old_path: Option<String>,
}

impl LogCommit {
    pub fn short(&self) -> &str {
        short(&self.hash)
    }

    pub fn is_merge(&self) -> bool {
        self.parents.len() > 1
    }
}

/// The first 8 characters of a hash.
pub fn short(hash: &str) -> &str {
    &hash[..hash.len().min(8)]
}

/// Which commits a log lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogQuery {
    /// Only commits that touch this path (relative to the repo, with `/`); `None` for all.
    pub path: Option<String>,
    /// `path` is a file: follow it through renames (no graph then).
    pub follow: bool,
    /// Every branch, remote branch and tag; otherwise only what HEAD reaches.
    pub all_branches: bool,
    pub limit: usize,
}

/// The commits of `query`, newest first (children always before their parents). A repository
/// without commits gives an empty list.
pub fn log(repo: &Path, query: &LogQuery) -> Result<Vec<LogCommit>, GitError> {
    let max = format!("--max-count={}", query.limit.max(1));
    let mut args: Vec<&str> =
        vec!["log", "--format=%x1e%H%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%ad%x1f%D%x1f%s", DATE_FORMAT, "--date-order", &max, "--decorate=full"];
    let path = query.path.as_deref().filter(|p| !p.is_empty());
    if let Some(path) = path {
        if !gitops::inside(path) {
            return Err(GitError::new(GitErrorKind::Invalid, format!("{path} is not a path inside the repository.")));
        }
    }
    let follow = query.follow && path.is_some();
    if follow {
        args.extend(["--follow", "--name-status", "-z"]);
    } else if path.is_some() {
        // Parents as git rewrites them to the commits that touch the path, for the graph.
        args.push("--parents");
    }
    if query.all_branches {
        args.extend(["--branches", "--remotes", "--tags", "HEAD"]);
    } else {
        args.push("HEAD");
    }
    args.push("--");
    if let Some(path) = path {
        args.push(path);
    }
    let result = git::run_timeout(repo, Duration::from_secs(60), &args);
    if !result.ok() {
        if !git::run(repo, &["rev-parse", "--verify", "--quiet", "HEAD"]).ok() {
            return Ok(Vec::new());
        }
        return Err(gitops::failure(&result, "log", repo));
    }
    Ok(parse_log(&result.stdout))
}

fn parse_log(out: &str) -> Vec<LogCommit> {
    let mut commits = Vec::new();
    for record in out.split('\x1e').filter(|r| !r.trim_matches(['\n', '\0']).is_empty()) {
        let (header, rest) = match record.find('\0') {
            Some(at) => (&record[..at], &record[at + 1..]),
            None => (record.trim_end_matches('\n'), ""),
        };
        let header = header.trim_end_matches('\n');
        let fields: Vec<&str> = header.splitn(8, '\x1f').collect();
        let [hash, parents, author, email, time, date, refs, subject] = fields[..] else {
            continue;
        };
        let mut commit = LogCommit {
            hash: hash.to_string(),
            parents: parents.split_whitespace().map(str::to_string).collect(),
            author: author.to_string(),
            email: email.to_string(),
            time: time.trim().parse().unwrap_or(0),
            date: date.to_string(),
            refs: parse_refs(refs),
            subject: subject.to_string(),
            path: None,
            old_path: None,
        };
        let mut tokens = rest.trim_start_matches('\n').split('\0').filter(|t| !t.is_empty());
        if let Some(status) = tokens.next() {
            if status.starts_with('R') || status.starts_with('C') {
                commit.old_path = tokens.next().map(str::to_string);
            }
            commit.path = tokens.next().map(str::to_string);
        }
        commits.push(commit);
    }
    commits
}

/// `%D` with `--decorate=full`: `HEAD -> refs/heads/main, refs/remotes/origin/main, tag: refs/tags/v1`.
fn parse_refs(text: &str) -> Vec<RefLabel> {
    let mut out = Vec::new();
    for part in text.split(", ").map(str::trim).filter(|p| !p.is_empty()) {
        let (current, name) = match part.strip_prefix("HEAD -> ") {
            Some(rest) => (true, rest),
            None => (false, part),
        };
        let label = if name == "HEAD" {
            RefLabel { name: "HEAD".into(), kind: RefKind::Head }
        } else if let Some(tag) = name.strip_prefix("tag: ") {
            RefLabel { name: tag.trim_start_matches("refs/tags/").to_string(), kind: RefKind::Tag }
        } else if let Some(local) = name.strip_prefix("refs/heads/") {
            RefLabel { name: local.to_string(), kind: RefKind::Local { current } }
        } else if let Some(remote) = name.strip_prefix("refs/remotes/") {
            if remote.ends_with("/HEAD") {
                continue;
            }
            RefLabel { name: remote.to_string(), kind: RefKind::Remote }
        } else {
            // refs/stash, notes, …
            continue;
        };
        out.push(label);
    }
    // The current branch first, then local branches, tags, remote branches.
    out.sort_by_key(|r| match r.kind {
        RefKind::Local { current: true } => 0,
        RefKind::Head => 1,
        RefKind::Local { .. } => 2,
        RefKind::Tag => 3,
        RefKind::Remote => 4,
    });
    out
}

// ----- the graph ---------------------------------------------------------------------------------

/// A line of a graph row, in lanes (x) and thirds of the row height (y: 0 top, 1 middle where
/// the commit dot is, 2 bottom). `color` numbers the lanes' colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphLine {
    pub x1: usize,
    pub y1: u8,
    pub x2: usize,
    pub y2: u8,
    pub color: usize,
}

/// What to draw left of one commit.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GraphRow {
    /// The lane of the commit's dot.
    pub node: usize,
    pub color: usize,
    pub lines: Vec<GraphLine>,
    /// How many lanes the row uses (its width).
    pub lanes: usize,
}

/// The commit graph of `commits` (newest first, children before parents) as PhpStorm draws it:
/// each commit continues the lane of the child that has it as first parent; a merge's other
/// parents get lanes of their own; lanes that end are closed up right away.
pub fn graph(commits: &[LogCommit]) -> Vec<GraphRow> {
    let mut lanes: Vec<Option<(String, usize)>> = Vec::new();
    let mut next_color = 0usize;
    let mut new_color = || {
        let c = next_color;
        next_color += 1;
        c
    };
    let mut rows = Vec::with_capacity(commits.len());
    for commit in commits {
        let before = lanes.clone();
        let mut lines = Vec::new();
        let col = match lanes.iter().position(|l| l.as_ref().is_some_and(|(h, _)| *h == commit.hash)) {
            Some(col) => col,
            None => match lanes.iter().position(Option::is_none) {
                Some(free) => free,
                None => {
                    lanes.push(None);
                    lanes.len() - 1
                }
            },
        };
        let color = match &lanes[col] {
            Some((_, color)) => *color,
            None => new_color(),
        };
        // Top half: lanes coming into this commit, and lanes passing by.
        for (i, lane) in before.iter().enumerate() {
            if let Some((hash, lane_color)) = lane {
                if *hash == commit.hash {
                    lines.push(GraphLine { x1: i, y1: 0, x2: col, y2: 1, color: *lane_color });
                } else {
                    lines.push(GraphLine { x1: i, y1: 0, x2: i, y2: 1, color: *lane_color });
                }
            }
        }
        for lane in lanes.iter_mut() {
            if lane.as_ref().is_some_and(|(h, _)| *h == commit.hash) {
                *lane = None;
            }
        }
        // Where the parents go: (lane, colour) before closing up.
        let mut to_parents: Vec<(usize, usize)> = Vec::new();
        if let Some(first) = commit.parents.first() {
            lanes[col] = Some((first.clone(), color));
            to_parents.push((col, color));
            for parent in &commit.parents[1..] {
                if let Some(j) = lanes.iter().position(|l| l.as_ref().is_some_and(|(h, _)| h == parent)) {
                    to_parents.push((j, lanes[j].as_ref().map(|(_, c)| *c).unwrap_or(color)));
                } else {
                    let c = new_color();
                    let j = match lanes.iter().position(Option::is_none) {
                        Some(free) => free,
                        None => {
                            lanes.push(None);
                            lanes.len() - 1
                        }
                    };
                    lanes[j] = Some((parent.clone(), c));
                    to_parents.push((j, c));
                }
            }
        }
        let width = lanes.len().max(before.len()).max(col + 1);
        // Close up: lanes that ended free their place, the ones right of them move left.
        let mut map = vec![0usize; lanes.len()];
        let mut n = 0;
        for (i, lane) in lanes.iter().enumerate() {
            map[i] = n;
            if lane.is_some() {
                n += 1;
            }
        }
        // Bottom half: lanes passing by, and the lines to the parents.
        for (i, lane) in before.iter().enumerate() {
            if let Some((hash, lane_color)) = lane {
                if *hash != commit.hash && lanes.get(i).is_some_and(|l| l.as_ref().is_some_and(|(h, _)| h == hash)) {
                    lines.push(GraphLine { x1: i, y1: 1, x2: map[i], y2: 2, color: *lane_color });
                }
            }
        }
        for (j, c) in to_parents {
            lines.push(GraphLine { x1: col, y1: 1, x2: map[j], y2: 2, color: c });
        }
        lanes.retain(Option::is_some);
        rows.push(GraphRow { node: col, color, lines, lanes: width });
    }
    rows
}

// ----- one commit ----------------------------------------------------------------------------------

/// A file a commit changed, compared with its first parent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitFile {
    pub path: String,
    /// The name before, for a rename.
    pub old_path: Option<String>,
    /// `A`, `M`, `D` or `R`.
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitDetails {
    pub hash: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    pub author_date: String,
    pub committer: String,
    pub committer_date: String,
    /// The full message.
    pub message: String,
    pub files: Vec<CommitFile>,
    /// Local and remote branches that contain it (at most 30).
    pub branches: Vec<String>,
    /// More branches contain it than are listed.
    pub more_branches: bool,
}

fn valid_rev(rev: &str) -> Result<(), GitError> {
    if rev.is_empty() || rev.starts_with('-') {
        return Err(GitError::new(GitErrorKind::Invalid, "No commit chosen."));
    }
    Ok(())
}

fn commit_exists(repo: &Path, rev: &str) -> Result<(), GitError> {
    valid_rev(rev)?;
    if !git::run(repo, &["rev-parse", "--verify", "--quiet", &format!("{rev}^{{commit}}")]).ok() {
        return Err(GitError::new(GitErrorKind::Invalid, format!("There is no commit {}.", short(rev))));
    }
    Ok(())
}

/// The message, people, dates, changed files and branches of one commit.
pub fn commit_details(repo: &Path, hash: &str) -> Result<CommitDetails, GitError> {
    commit_exists(repo, hash)?;
    let shown = git::run(repo, &["show", "-s", DATE_FORMAT, "--format=%H%x1f%P%x1f%an%x1f%ae%x1f%ad%x1f%cn%x1f%cd%x1f%B", hash]);
    if !shown.ok() {
        return Err(gitops::failure(&shown, "show", repo));
    }
    let fields: Vec<&str> = shown.stdout.splitn(8, '\x1f').collect();
    let [full, parents, author, email, author_date, committer, committer_date, message] = fields[..] else {
        return Err(GitError::new(GitErrorKind::Other, format!("Could not read commit {}.", short(hash))));
    };
    let parents: Vec<String> = parents.split_whitespace().map(str::to_string).collect();
    let files = commit_files(repo, full, parents.first().map(String::as_str))?;
    let contains = git::run(repo, &["branch", "-a", "--contains", full, "--format=%(refname:short)"]);
    let mut branches: Vec<String> = if contains.ok() {
        contains.stdout.lines().map(str::trim).filter(|b| !b.is_empty() && !b.ends_with("/HEAD") && *b != "origin").map(str::to_string).collect()
    } else {
        Vec::new()
    };
    let more_branches = branches.len() > MAX_CONTAINING;
    branches.truncate(MAX_CONTAINING);
    Ok(CommitDetails {
        hash: full.to_string(),
        parents,
        author: author.to_string(),
        email: email.to_string(),
        author_date: author_date.to_string(),
        committer: committer.to_string(),
        committer_date: committer_date.to_string(),
        message: message.trim_end().to_string(),
        files,
        branches,
        more_branches,
    })
}

/// The files `hash` changed compared with `parent` (its first parent; `None` for a first commit).
fn commit_files(repo: &Path, hash: &str, parent: Option<&str>) -> Result<Vec<CommitFile>, GitError> {
    let result = match parent {
        Some(parent) => git::run(repo, &["diff", "-M", "--name-status", "-z", parent, hash, "--"]),
        None => git::run(repo, &["diff-tree", "-r", "-M", "--name-status", "-z", "--no-commit-id", "--root", hash]),
    };
    if !result.ok() {
        return Err(gitops::failure(&result, "diff", repo));
    }
    let mut files = Vec::new();
    let mut tokens = result.stdout.split('\0').filter(|t| !t.is_empty());
    while let Some(status) = tokens.next() {
        let kind = status.chars().next().unwrap_or('M');
        let (old_path, path) = if kind == 'R' || kind == 'C' {
            let old = tokens.next().map(str::to_string);
            (old, tokens.next())
        } else {
            (None, tokens.next())
        };
        let Some(path) = path else { break };
        let kind = match kind {
            'A' | 'C' => "A",
            'D' => "D",
            'R' => "R",
            _ => "M",
        };
        files.push(CommitFile { path: path.to_string(), old_path, kind: kind.into() });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

/// The commits HEAD reaches (at most `limit`), to tell which commits can be reverted (in the
/// current branch) and which cherry-picked (not in it).
pub fn head_commits(repo: &Path, limit: usize) -> HashSet<String> {
    let max = format!("--max-count={}", limit.max(1));
    let result = git::run(repo, &["rev-list", &max, "HEAD"]);
    if !result.ok() {
        return HashSet::new();
    }
    result.stdout.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()
}

/// The commits HEAD reaches that no remote branch has (at most `limit`): the ones that can be
/// dropped without rewriting shared history.
pub fn unpushed_commits(repo: &Path, limit: usize) -> HashSet<String> {
    let max = format!("--max-count={}", limit.max(1));
    let result = git::run(repo, &["rev-list", &max, "HEAD", "--not", "--remotes"]);
    if !result.ok() {
        return HashSet::new();
    }
    result.stdout.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()
}

/// The hash HEAD points to.
pub fn head(repo: &Path) -> Option<String> {
    let result = git::run(repo, &["rev-parse", "HEAD"]);
    Some(result.out()).filter(|h| result.ok() && !h.is_empty())
}

// ----- actions ---------------------------------------------------------------------------------------

fn sequencer_in_progress(repo: &Path) -> bool {
    ["CHERRY_PICK_HEAD", "REVERT_HEAD"].iter().any(|name| git::run(repo, &["rev-parse", "--verify", "--quiet", name]).ok())
}

fn refuse_busy(repo: &Path, what: &str) -> Result<(), GitError> {
    if sequencer_in_progress(repo) {
        return Err(GitError::new(GitErrorKind::Invalid, "A cherry-pick or revert is already in progress here. Finish it in a terminal first."));
    }
    gitops::refuse_local_changes(repo, what)
}

fn subject_of(repo: &Path, hash: &str) -> String {
    let result = git::run(repo, &["show", "-s", "--format=%s", hash]);
    let subject = result.out();
    if subject.chars().count() > 60 {
        format!("{}…", subject.chars().take(59).collect::<String>())
    } else {
        subject
    }
}

fn parent_count(repo: &Path, hash: &str) -> usize {
    let result = git::run(repo, &["show", "-s", "--format=%P", hash]);
    result.out().split_whitespace().count()
}

/// Runs a revert or cherry-pick (`command`); on a conflict it is aborted and the checkout is as
/// it was.
fn run_sequencer(repo: &Path, command: &str, hash: &str, doing: &str) -> GitDone {
    let before = head(repo);
    let result = git::run_timeout(repo, COMMIT_TIMEOUT, &[command, "--no-edit", hash]);
    if result.ok() {
        return Ok(String::new());
    }
    let output = format!("{}\n{}", result.stderr, result.stdout).to_lowercase();
    if sequencer_in_progress(repo) {
        let aborted = git::run(repo, &[command, "--abort"]);
        let empty = output.contains("is now empty") || output.contains("nothing to commit");
        if !aborted.ok() {
            return Err(GitError::new(
                GitErrorKind::Conflict,
                format!("{doing} {} stopped and could not be undone ({}). Finish it in a terminal: `git {command} --abort`.", short(hash), aborted.message()),
            ));
        }
        if empty {
            return Err(GitError::new(GitErrorKind::Invalid, format!("{doing} {} changes nothing: the branch has these changes already. Nothing was changed.", short(hash))));
        }
        return Err(GitError::new(
            GitErrorKind::Conflict,
            format!("{doing} {} ran into conflicts and was undone; your branch is as it was. Do it in a terminal or your IDE to solve the conflicts.", short(hash)),
        ));
    }
    if head(repo) != before {
        return Ok(String::new());
    }
    Err(gitops::failure(&result, command, repo))
}

/// PhpStorm's "Revert Commit": a new commit that undoes `hash`. Merge commits are refused.
pub fn revert(repo: &Path, hash: &str) -> GitDone {
    commit_exists(repo, hash)?;
    if parent_count(repo, hash) > 1 {
        return Err(GitError::new(GitErrorKind::Invalid, "Reverting a merge commit is not supported here; use `git revert -m 1` in a terminal."));
    }
    refuse_busy(repo, "revert")?;
    let subject = subject_of(repo, hash);
    run_sequencer(repo, "revert", hash, "Reverting")?;
    Ok(format!("Reverted {} ({subject}) in a new commit.", short(hash)))
}

/// PhpStorm's "Cherry-Pick": applies `hash` to the current branch as a new commit. Merge commits
/// are refused.
pub fn cherry_pick(repo: &Path, hash: &str) -> GitDone {
    commit_exists(repo, hash)?;
    if parent_count(repo, hash) > 1 {
        return Err(GitError::new(GitErrorKind::Invalid, "Cherry-picking a merge commit is not supported here; use `git cherry-pick -m 1` in a terminal."));
    }
    if gitops::current_branch(repo).is_none() {
        return Err(GitError::new(GitErrorKind::Invalid, "HEAD is not on a branch (detached). Check out a branch first."));
    }
    refuse_busy(repo, "cherry-pick")?;
    let subject = subject_of(repo, hash);
    run_sequencer(repo, "cherry-pick", hash, "Cherry-picking")?;
    let branch = gitops::current_branch(repo).unwrap_or_default();
    Ok(format!("Cherry-picked {} ({subject}) onto {branch}.", short(hash)))
}

/// How "Reset Current Branch to Here" treats the commits after the target and local changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetMode {
    /// The changes of the later commits become staged changes; local changes stay.
    Soft,
    /// The changes of the later commits become unstaged changes; local changes stay.
    Mixed,
    /// **Destroys** the later commits' changes and all local changes of tracked files.
    Hard,
    /// Drops the later commits' changes but keeps local changes; refused when they are in the way.
    Keep,
}

impl ResetMode {
    pub fn flag(self) -> &'static str {
        match self {
            ResetMode::Soft => "--soft",
            ResetMode::Mixed => "--mixed",
            ResetMode::Hard => "--hard",
            ResetMode::Keep => "--keep",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            ResetMode::Soft => "soft",
            ResetMode::Mixed => "mixed",
            ResetMode::Hard => "hard",
            ResetMode::Keep => "keep",
        }
    }
}

/// PhpStorm's "Reset Current Branch to Here…" (`git reset --<mode> <hash>`). With
/// [`ResetMode::Hard`] it **destroys local changes**: only call it after the user confirmed.
pub fn reset(repo: &Path, hash: &str, mode: ResetMode) -> GitDone {
    commit_exists(repo, hash)?;
    if sequencer_in_progress(repo) {
        return Err(GitError::new(GitErrorKind::Invalid, "A cherry-pick or revert is in progress here. Finish it in a terminal first."));
    }
    let what = gitops::current_branch(repo).unwrap_or_else(|| "HEAD".into());
    let result = git::run(repo, &["reset", "-q", mode.flag(), hash, "--"]);
    if !result.ok() {
        let mut error = gitops::failure(&result, "reset", repo);
        if mode == ResetMode::Keep {
            error.kind = GitErrorKind::LocalChanges;
            error.message = format!("Could not reset: your local changes are in files the reset would change. Commit them first, or choose another mode (nothing was changed).\n{}", error.message);
        }
        return Err(error);
    }
    let kept = match mode {
        ResetMode::Soft => " The changes after it are staged.",
        ResetMode::Mixed => " The changes after it are in your local changes.",
        ResetMode::Hard => "",
        ResetMode::Keep => " Your local changes were kept.",
    };
    Ok(format!("Reset {what} to {} ({}).{kept}", short(hash), mode.name()))
}

/// PhpStorm's "Undo Commit": takes back the last commit when it is not pushed; its changes stay
/// as staged local changes (`git reset --soft HEAD~1`).
pub fn undo_commit(repo: &Path) -> GitDone {
    let Some(hash) = head(repo) else {
        return Err(GitError::new(GitErrorKind::Invalid, "There is no commit to undo."));
    };
    match parent_count(repo, &hash) {
        0 => return Err(GitError::new(GitErrorKind::Invalid, "The first commit of a repository can not be undone.")),
        1 => {}
        _ => return Err(GitError::new(GitErrorKind::Invalid, "A merge commit can not be undone here.")),
    }
    if gitops::head_is_pushed(repo) {
        return Err(GitError::new(
            GitErrorKind::Invalid,
            "This commit is pushed already, so undoing it would rewrite shared history. Use Revert Commit instead (nothing was changed).",
        ));
    }
    if sequencer_in_progress(repo) {
        return Err(GitError::new(GitErrorKind::Invalid, "A cherry-pick or revert is in progress here. Finish it in a terminal first."));
    }
    let subject = subject_of(repo, &hash);
    let result = git::run(repo, &["reset", "-q", "--soft", "HEAD~1", "--"]);
    if !result.ok() {
        return Err(gitops::failure(&result, "reset --soft HEAD~1", repo));
    }
    Ok(format!("Undid commit {} ({subject}). Its changes are back in your local changes.", short(&hash)))
}

/// PhpStorm's "Drop Commit": removes `hash` from the current branch and replays the commits
/// after it (`git rebase --onto <hash>^ <hash>`). Refused for pushed commits, merge commits, the
/// first commit, commits with a merge after them, and with local changes. When the replay runs
/// into a conflict the rebase is aborted, so the branch is exactly as it was.
pub fn drop_commit(repo: &Path, hash: &str) -> GitDone {
    commit_exists(repo, hash)?;
    let Some(branch) = gitops::current_branch(repo) else {
        return Err(GitError::new(GitErrorKind::Invalid, "HEAD is not on a branch (detached). Check out a branch first."));
    };
    if !git::run(repo, &["merge-base", "--is-ancestor", hash, "HEAD"]).ok() {
        return Err(GitError::new(GitErrorKind::Invalid, format!("{} is not in {branch}, so there is nothing to drop.", short(hash))));
    }
    match parent_count(repo, hash) {
        0 => return Err(GitError::new(GitErrorKind::Invalid, "The first commit of a repository can not be dropped.")),
        1 => {}
        _ => return Err(GitError::new(GitErrorKind::Invalid, "Dropping a merge commit is not supported here.")),
    }
    let merges_after = git::run(repo, &["rev-list", "--merges", "--count", &format!("{hash}..HEAD")]);
    if merges_after.out() != "0" {
        return Err(GitError::new(GitErrorKind::Invalid, "There is a merge commit after this one; dropping it would flatten that merge. Use Revert Commit instead."));
    }
    if !git::run(repo, &["branch", "-r", "--contains", hash]).out().is_empty() {
        return Err(GitError::new(
            GitErrorKind::Invalid,
            "This commit is pushed already, so dropping it would rewrite shared history. Use Revert Commit instead (nothing was changed).",
        ));
    }
    refuse_busy(repo, "drop the commit")?;
    let subject = subject_of(repo, hash);
    let parent = format!("{hash}^");
    let result = git::run_timeout(repo, COMMIT_TIMEOUT, &["rebase", "--quiet", "--onto", &parent, hash]);
    if result.ok() {
        return Ok(format!("Dropped commit {} ({subject}) from {branch}.", short(hash)));
    }
    if gitops::rebase_in_progress(repo) {
        let aborted = git::run(repo, &["rebase", "--abort"]);
        if !aborted.ok() {
            return Err(GitError::new(
                GitErrorKind::Conflict,
                format!("Dropping {} stopped and could not be undone ({}). Finish it in a terminal: `git rebase --abort`.", short(hash), aborted.message()),
            ));
        }
        return Err(GitError::new(
            GitErrorKind::Conflict,
            format!("Dropping {} ran into conflicts with later commits and was undone; your branch is as it was. Use Revert Commit instead.", short(hash)),
        ));
    }
    Err(gitops::failure(&result, "rebase", repo))
}

/// PhpStorm's "Get" of a file's history: writes the file as it was in `rev` (where it was called
/// `rev_path`) to `target` on disk. **Replaces local changes of `target`**: only after the user
/// confirmed. A file that did not exist in `rev` is refused.
pub fn get_revision(repo: &Path, rev: &str, rev_path: &str, target: &str) -> GitDone {
    commit_exists(repo, rev)?;
    for path in [rev_path, target] {
        if !gitops::inside(path) {
            return Err(GitError::new(GitErrorKind::Invalid, format!("{path} is not a path inside the repository.")));
        }
    }
    let object = format!("{rev}:{rev_path}");
    if !git::run(repo, &["cat-file", "-e", &object]).ok() {
        return Err(GitError::new(GitErrorKind::Invalid, format!("{rev_path} does not exist in {}; nothing was changed.", short(rev))));
    }
    let mut cmd = crate::env::command(git::git_program());
    cmd.current_dir(repo).args(["cat-file", "blob", &object]).env("GIT_TERMINAL_PROMPT", "0").env("LC_ALL", "C");
    let output = cmd.output().map_err(|e| GitError::new(GitErrorKind::Other, format!("could not run git: {e}")))?;
    if !output.status.success() {
        return Err(GitError::new(GitErrorKind::Other, String::from_utf8_lossy(&output.stderr).trim().to_string()));
    }
    let full = repo.join(target);
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent).map_err(|e| GitError::new(GitErrorKind::Other, format!("Could not create {}: {e}", parent.display())))?;
    }
    std::fs::write(&full, output.stdout).map_err(|e| GitError::new(GitErrorKind::Other, format!("Could not write {target}: {e}")))?;
    Ok(format!("{target} is now as in {}.", short(rev)))
}

// ----- dates -------------------------------------------------------------------------------------------

/// Today's and yesterday's local date (`YYYY-MM-DD`), worked out from a commit's time and its
/// local date as git printed it (no time zone library needed). `None` without a usable commit.
pub fn local_days(sample: Option<&LogCommit>) -> Option<(String, String)> {
    let commit = sample?;
    let local = parse_local(&commit.date)?;
    let offset = ((local - commit.time) as f64 / 900.).round() as i64 * 900;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs() as i64 + offset;
    Some((civil_date(now), civil_date(now - 86_400)))
}

/// `YYYY-MM-DD HH:MM` as seconds since 1970 (as if it were UTC).
fn parse_local(date: &str) -> Option<i64> {
    let (day, time) = date.split_once(' ')?;
    let mut d = day.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, dd) = (d.next()??, d.next()??, d.next()??);
    let (h, min) = time.split_once(':')?;
    Some(days_from_civil(y, m, dd) * 86_400 + h.parse::<i64>().ok()? * 3600 + min.parse::<i64>().ok()? * 60)
}

/// Howard Hinnant's `days_from_civil`.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_date(secs: i64) -> String {
    let z = secs.div_euclid(86_400) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}")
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

    fn commit(dir: &Path, file: &str, text: &str, message: &str) -> String {
        fs::write(dir.join(file), text).unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", message]);
        git(dir, &["rev-parse", "HEAD"])
    }

    fn repo() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let dir = fs::canonicalize(tmp.path()).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["config", "user.name", "t"]);
        git(&dir, &["config", "user.email", "t@t"]);
        (tmp, dir)
    }

    fn query() -> LogQuery {
        LogQuery { path: None, follow: false, all_branches: true, limit: 100 }
    }

    fn c(hash: &str, parents: &[&str]) -> LogCommit {
        LogCommit {
            hash: hash.into(),
            parents: parents.iter().map(|p| p.to_string()).collect(),
            author: String::new(),
            email: String::new(),
            time: 0,
            date: String::new(),
            refs: Vec::new(),
            subject: String::new(),
            path: None,
            old_path: None,
        }
    }

    #[test]
    fn graph_of_a_line_is_one_lane() {
        let rows = graph(&[c("c", &["b"]), c("b", &["a"]), c("a", &[])]);
        assert!(rows.iter().all(|r| r.node == 0 && r.lanes == 1));
        assert_eq!(rows[0].lines, vec![GraphLine { x1: 0, y1: 1, x2: 0, y2: 2, color: 0 }]);
        assert!(rows[2].lines.iter().all(|l| l.y2 <= 1));
    }

    #[test]
    fn graph_of_a_merge_opens_and_closes_a_lane() {
        // m merges f into b; f and b both come from a.
        let rows = graph(&[c("m", &["b", "f"]), c("f", &["a"]), c("b", &["a"]), c("a", &[])]);
        assert_eq!(rows[0].node, 0);
        assert!(rows[0].lines.contains(&GraphLine { x1: 0, y1: 1, x2: 1, y2: 2, color: 1 }));
        assert_eq!(rows[1].node, 1);
        assert_eq!(rows[2].node, 0);
        // f's lane runs past b and joins at a.
        assert!(rows[2].lines.contains(&GraphLine { x1: 1, y1: 0, x2: 1, y2: 1, color: 1 }));
        assert_eq!(rows[3].node, 0);
        assert!(rows[3].lines.contains(&GraphLine { x1: 1, y1: 0, x2: 0, y2: 1, color: 1 }));
        assert_eq!(rows[3].lanes, 2);
    }

    #[test]
    fn graph_closes_up_ended_lanes() {
        // Two branch tips x and y, x ends at root r while y continues: z after them moves left.
        let rows = graph(&[c("x", &["r"]), c("y", &["q"]), c("r", &[]), c("q", &[])]);
        assert_eq!(rows[1].node, 1);
        // r ends lane 0; y's lane (1) moves to 0 at the bottom of r's row.
        assert!(rows[2].lines.contains(&GraphLine { x1: 1, y1: 1, x2: 0, y2: 2, color: 1 }));
        assert_eq!(rows[3].node, 0);
    }

    #[test]
    fn log_lists_commits_refs_and_files() {
        let (_tmp, dir) = repo();
        let a = commit(&dir, "a.txt", "1\n", "first");
        let b = commit(&dir, "a.txt", "2\n", "second");
        git(&dir, &["tag", "v1"]);
        let commits = log(&dir, &query()).unwrap();
        assert_eq!(commits.iter().map(|c| c.hash.clone()).collect::<Vec<_>>(), vec![b.clone(), a.clone()]);
        assert_eq!(commits[0].subject, "second");
        assert_eq!(commits[0].parents, vec![a.clone()]);
        assert!(commits[0].refs.contains(&RefLabel { name: "main".into(), kind: RefKind::Local { current: true } }));
        assert!(commits[0].refs.contains(&RefLabel { name: "v1".into(), kind: RefKind::Tag }));
        assert_eq!(commits[0].date.len(), 16);
        let details = commit_details(&dir, &b).unwrap();
        assert_eq!(details.message, "second");
        assert_eq!(details.files, vec![CommitFile { path: "a.txt".into(), old_path: None, kind: "M".into() }]);
        assert_eq!(details.branches, vec!["main".to_string()]);
        let first = commit_details(&dir, &a).unwrap();
        assert_eq!(first.files[0].kind, "A");
        assert!(head_commits(&dir, 10).contains(&a));
    }

    #[test]
    fn file_history_follows_renames() {
        let (_tmp, dir) = repo();
        commit(&dir, "old.txt", "one\ntwo\nthree\nfour\n", "add");
        commit(&dir, "other.txt", "x\n", "unrelated");
        git(&dir, &["mv", "old.txt", "new.txt"]);
        git(&dir, &["commit", "-q", "-m", "rename"]);
        commit(&dir, "new.txt", "one\ntwo\nthree\nfour\nfive\n", "edit");
        let q = LogQuery { path: Some("new.txt".into()), follow: true, all_branches: false, limit: 100 };
        let commits = log(&dir, &q).unwrap();
        let subjects: Vec<&str> = commits.iter().map(|c| c.subject.as_str()).collect();
        assert_eq!(subjects, vec!["edit", "rename", "add"]);
        assert_eq!(commits[0].path.as_deref(), Some("new.txt"));
        assert_eq!(commits[1].old_path.as_deref(), Some("old.txt"));
        assert_eq!(commits[2].path.as_deref(), Some("old.txt"));
    }

    #[test]
    fn empty_repo_has_an_empty_log() {
        let (_tmp, dir) = repo();
        assert!(log(&dir, &query()).unwrap().is_empty());
    }

    #[test]
    fn revert_and_cherry_pick() {
        let (_tmp, dir) = repo();
        commit(&dir, "a.txt", "1\n", "first");
        let b = commit(&dir, "a.txt", "2\n", "second");
        assert!(revert(&dir, &b).unwrap().starts_with("Reverted"));
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "1\n");

        git(&dir, &["switch", "-q", "-c", "side"]);
        let s = commit(&dir, "s.txt", "s\n", "side work");
        git(&dir, &["switch", "-q", "main"]);
        assert!(cherry_pick(&dir, &s).unwrap().starts_with("Cherry-picked"));
        assert!(dir.join("s.txt").exists());
        // Again: nothing to do, and nothing left in progress.
        let again = cherry_pick(&dir, &s).unwrap_err();
        assert_eq!(again.kind, GitErrorKind::Invalid, "{}", again.message);
        assert!(!sequencer_in_progress(&dir));
    }

    #[test]
    fn conflicts_are_undone_and_local_changes_refused() {
        let (_tmp, dir) = repo();
        commit(&dir, "a.txt", "1\n", "first");
        git(&dir, &["switch", "-q", "-c", "side"]);
        let s = commit(&dir, "a.txt", "side\n", "side");
        git(&dir, &["switch", "-q", "main"]);
        let m = commit(&dir, "a.txt", "main\n", "main");
        let error = cherry_pick(&dir, &s).unwrap_err();
        assert_eq!(error.kind, GitErrorKind::Conflict);
        assert_eq!(head(&dir).unwrap(), m);
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "main\n");
        assert!(!sequencer_in_progress(&dir));

        fs::write(dir.join("a.txt"), "dirty\n").unwrap();
        assert_eq!(revert(&dir, &m).unwrap_err().kind, GitErrorKind::LocalChanges);
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "dirty\n");
    }

    #[test]
    fn reset_modes_and_undo() {
        let (_tmp, dir) = repo();
        let a = commit(&dir, "a.txt", "1\n", "first");
        commit(&dir, "a.txt", "2\n", "second");
        assert!(undo_commit(&dir).unwrap().starts_with("Undid commit"));
        assert_eq!(head(&dir).unwrap(), a);
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "2\n");
        git(&dir, &["commit", "-q", "-m", "again"]);

        reset(&dir, &a, ResetMode::Mixed).unwrap();
        assert_eq!(head(&dir).unwrap(), a);
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "2\n");
        reset(&dir, &a, ResetMode::Hard).unwrap();
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "1\n");
        assert!(undo_commit(&dir).is_err(), "first commit");
    }

    #[test]
    fn reset_never_touches_untracked_files() {
        let (_tmp, dir) = repo();
        let a = commit(&dir, "a.txt", "1\n", "first");
        commit(&dir, "a.txt", "2\n", "second");
        fs::write(dir.join("notes.txt"), "mine\n").unwrap();
        fs::write(dir.join("a.txt"), "3\n").unwrap();
        // soft and mixed keep the working tree as it is
        reset(&dir, &a, ResetMode::Soft).unwrap();
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "3\n");
        git(&dir, &["commit", "-qam", "again"]);
        fs::write(dir.join("a.txt"), "4\n").unwrap();
        reset(&dir, &a, ResetMode::Mixed).unwrap();
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "4\n");
        // hard throws away changes to tracked files only
        reset(&dir, &a, ResetMode::Hard).unwrap();
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "1\n");
        assert_eq!(fs::read_to_string(dir.join("notes.txt")).unwrap(), "mine\n");
    }

    #[test]
    fn drop_commit_removes_it_and_keeps_the_rest() {
        let (_tmp, dir) = repo();
        commit(&dir, "a.txt", "1\n", "first");
        let b = commit(&dir, "b.txt", "b\n", "add b");
        commit(&dir, "c.txt", "c\n", "add c");
        assert_eq!(unpushed_commits(&dir, 10).len(), 3);
        assert!(drop_commit(&dir, &b).unwrap().starts_with("Dropped commit"));
        assert!(!dir.join("b.txt").exists());
        assert_eq!(fs::read_to_string(dir.join("c.txt")).unwrap(), "c\n");
        assert_eq!(git(&dir, &["log", "--format=%s"]), "add c\nfirst");

        // A later commit that builds on the dropped one: the rebase is aborted, nothing changes.
        let d = commit(&dir, "a.txt", "2\n", "two");
        commit(&dir, "a.txt", "3\n", "three");
        let before = head(&dir).unwrap();
        assert_eq!(drop_commit(&dir, &d).unwrap_err().kind, GitErrorKind::Conflict);
        assert_eq!(head(&dir).unwrap(), before);
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "3\n");
        assert!(!gitops::rebase_in_progress(&dir));

        let first = git(&dir, &["rev-list", "--max-parents=0", "HEAD"]);
        assert!(drop_commit(&dir, &first).is_err(), "first commit");
        fs::write(dir.join("a.txt"), "dirty\n").unwrap();
        assert_eq!(drop_commit(&dir, &d).unwrap_err().kind, GitErrorKind::LocalChanges);
    }

    #[test]
    fn get_revision_writes_the_old_text() {
        let (_tmp, dir) = repo();
        let a = commit(&dir, "old.txt", "first\n", "add");
        git(&dir, &["mv", "old.txt", "new.txt"]);
        git(&dir, &["commit", "-q", "-m", "rename"]);
        commit(&dir, "new.txt", "changed\n", "edit");
        get_revision(&dir, &a, "old.txt", "new.txt").unwrap();
        assert_eq!(fs::read_to_string(dir.join("new.txt")).unwrap(), "first\n");
        assert!(get_revision(&dir, &a, "missing.txt", "new.txt").is_err());
        assert!(get_revision(&dir, &a, "../x", "new.txt").is_err());
    }

    #[test]
    fn dates() {
        assert_eq!(civil_date(0), "1970-01-01");
        assert_eq!(parse_local("2026-12-17 21:52"), Some(days_from_civil(2026, 12, 17) * 86_400 + 21 * 3600 + 52 * 60));
        assert_eq!(civil_date(parse_local("2024-02-29 10:00").unwrap()), "2024-02-29");
    }

    #[test]
    fn refs_are_sorted_and_cleaned() {
        let refs = parse_refs("HEAD -> refs/heads/main, refs/remotes/origin/main, refs/remotes/origin/HEAD, tag: refs/tags/v1, refs/heads/dev");
        let names: Vec<&str> = refs.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["main", "dev", "v1", "origin/main"]);
        assert_eq!(parse_refs("HEAD")[0].kind, RefKind::Head);
    }
}
