//! Everything about one pull request (GitHub, Bitbucket) or merge request (GitLab) after it was
//! opened: its description, people, checks, comment threads and changed files ([`details`],
//! [`changes`]), what can be done with it ([`act`]: reply, resolve, approve, merge, ...), the log
//! of a check ([`job_log`]), and the open requests of a repo ([`list_open`]).
//!
//! One model for the three hosts; how each is asked is in [`github`], [`gitlab`] and
//! [`bitbucket`]. The accounts are those of [`crate::pulls`]: this app stores no tokens.
//!
//! The changed files come from git, not from the host: the commits are fetched when the checkout
//! does not have them, so the diff is complete whatever its size and works for every host alike.
//!
//! All functions block (network, git): call them from a background thread.

mod bitbucket;
mod github;
mod gitlab;

use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use crate::diff::Change;
use crate::forge::Forge;
use crate::gitlog::{commit_files, CommitFile};
use crate::gitops::Version;
use crate::pulls::{remote_of, Checks, PullRequest, Remote};
use crate::{git, gitops};

/// Someone on the host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Person {
    /// What the host wants to be told: the login (GitHub), the user id (GitLab), the uuid
    /// (Bitbucket). A label is its own id.
    pub id: String,
    /// What people are shown.
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewerState {
    /// Asked, no answer yet.
    Waiting,
    Commented,
    Approved,
    ChangesRequested,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reviewer {
    pub person: Person,
    pub state: ReviewerState,
}

/// A job whose log can be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRef {
    /// The project it ran in: a fork's pipeline runs in the fork.
    project: String,
    id: String,
}

/// One check, job or build status of the last commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    /// `Checks::None`: skipped, or waiting for someone to start it.
    pub state: Checks,
    pub url: String,
    /// `None`: another service ran it, only its page can be opened.
    pub job: Option<JobRef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    Old,
    New,
}

/// The line a thread is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub path: String,
    pub side: Side,
    /// 1-based. `None`: the whole file, or the line is gone since (`outdated`).
    pub line: Option<usize>,
    pub outdated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comment {
    pub id: String,
    pub author: String,
    /// Markdown.
    pub body: String,
    /// Seconds since 1970.
    pub time: Option<i64>,
}

/// A comment and its replies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thread {
    pub id: String,
    /// What a reply is addressed to; `None` when this one can not be replied to.
    pub reply_to: Option<String>,
    /// `None`: about the whole request.
    pub place: Option<Place>,
    pub resolvable: bool,
    pub resolved: bool,
    pub comments: Vec<Comment>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeMethod {
    Merge,
    Squash,
    Rebase,
    FastForward,
}

impl MergeMethod {
    pub fn label(self) -> &'static str {
        match self {
            MergeMethod::Merge => "Merge",
            MergeMethod::Squash => "Squash",
            MergeMethod::Rebase => "Rebase",
            MergeMethod::FastForward => "Fast-forward",
        }
    }
}

/// How and whether it can be merged now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merging {
    /// What the repo allows, its default first.
    pub methods: Vec<MergeMethod>,
    /// Why the host would refuse now, for people.
    pub blocked: Option<String>,
    /// The host can merge it by itself once what it waits for is done.
    pub can_auto: bool,
    pub auto_on: bool,
    /// The repo deletes merged branches itself, or the request says so.
    pub deletes_branch: bool,
}

/// A request with all that its tab shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullDetails {
    pub pull: PullRequest,
    pub remote: Remote,
    pub author: String,
    /// The user of this app opened it.
    pub mine: bool,
    /// The user approved it.
    pub approved_by_me: bool,
    /// Markdown.
    pub body: String,
    pub source_branch: String,
    /// The branch is in another repo.
    pub fork: bool,
    pub reviewers: Vec<Reviewer>,
    pub assignees: Vec<Person>,
    pub labels: Vec<String>,
    pub checks: Vec<Check>,
    pub threads: Vec<Thread>,
    pub merging: Merging,
    /// The commit it is about: what is approved, commented on and merged.
    pub head_sha: String,
    base_sha: String,
    /// GitLab: where the base branch was; part of a line comment's position.
    start_sha: String,
    /// GitHub: the id for GraphQL.
    node_id: String,
}

impl PullDetails {
    /// Threads that wait for someone.
    pub fn unresolved(&self) -> usize {
        self.threads.iter().filter(|t| t.resolvable && !t.resolved).count()
    }

    /// Bitbucket has no assignees and no labels.
    pub fn supports(&self, kind: PickKind) -> bool {
        kind == PickKind::Reviewers || self.pull.forge != Forge::Bitbucket
    }

    /// GitHub lets only an admin take an approval back.
    pub fn can_unapprove(&self) -> bool {
        self.approved_by_me && self.pull.forge != Forge::GitHub
    }

    /// A declined pull request on Bitbucket stays declined.
    pub fn can_reopen(&self) -> bool {
        self.pull.state == crate::pulls::PrState::Closed && self.pull.forge != Forge::Bitbucket
    }
}

/// What is picked from a list on the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickKind {
    Reviewers,
    Assignees,
    Labels,
}

/// A comment on a line of the diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewLineComment {
    pub path: String,
    /// The file's name in the old version, for a rename.
    pub old_path: Option<String>,
    pub side: Side,
    pub line: usize,
    /// The first line, when it is about several (same side). Only GitHub keeps it.
    pub start_line: Option<usize>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PullAction {
    Comment(String),
    /// `to` is [`Thread::reply_to`].
    Reply { to: String, text: String },
    CommentOnLine(NewLineComment),
    Resolve { thread: String, resolved: bool },
    Approve,
    Unapprove,
    /// With what should change.
    RequestChanges(String),
    SetDraft(bool),
    Edit { title: String, body: String },
    Close,
    Reopen,
    /// The whole new list of people or labels.
    Pick { kind: PickKind, chosen: Vec<Person> },
    Merge { method: MergeMethod, delete_branch: bool, auto: bool },
    CancelAutoMerge,
}

/// A request in the list of a repo's open ones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenPull {
    pub pull: PullRequest,
    pub author: String,
    pub mine: bool,
    /// The user was asked to review it.
    pub waits_for_me: bool,
    pub source_branch: String,
    pub fork: bool,
}

// ----- reading -------------------------------------------------------------------------------------

/// *blocking* (several requests). Request `number` of the host repo of checkout `repo`.
pub fn details(repo: &Path, number: u64) -> Result<PullDetails, String> {
    let remote = remote_of(repo)?;
    match remote.forge {
        Forge::GitHub => github::details(&remote, number),
        Forge::GitLab => gitlab::details(&remote, number),
        Forge::Bitbucket => bitbucket::details(&remote, number),
    }
}

/// *blocking*. The open requests of the host repo of checkout `repo`, newest first (at most 100).
pub fn list_open(repo: &Path) -> Result<Vec<OpenPull>, String> {
    let remote = remote_of(repo)?;
    match remote.forge {
        Forge::GitHub => github::list_open(&remote),
        Forge::GitLab => gitlab::list_open(&remote),
        Forge::Bitbucket => bitbucket::list_open(&remote),
    }
}

/// *blocking*. Who can review or be assigned, or the labels of the repo.
pub fn candidates(of: &PullDetails, kind: PickKind) -> Result<Vec<Person>, String> {
    let mut found = match of.remote.forge {
        Forge::GitHub => github::candidates(&of.remote, kind)?,
        Forge::GitLab => gitlab::candidates(&of.remote, kind)?,
        Forge::Bitbucket => bitbucket::candidates(&of.remote, kind)?,
    };
    if kind == PickKind::Reviewers {
        found.retain(|person| person.name != of.author);
    }
    found.sort_by_key(|person| person.name.to_lowercase());
    found.dedup();
    Ok(found)
}

/// *blocking*. Does `action`; the answer is a line for people about what happened.
pub fn act(repo: &Path, of: &PullDetails, action: &PullAction) -> Result<String, String> {
    let said = match action {
        PullAction::Comment(text) | PullAction::Reply { text, .. } | PullAction::RequestChanges(text) => Some(text),
        PullAction::CommentOnLine(comment) => Some(&comment.text),
        PullAction::Edit { title, .. } if title.trim().is_empty() => return Err("Give it a title.".into()),
        _ => None,
    };
    if said.is_some_and(|text| text.trim().is_empty()) {
        return Err("Write something first.".into());
    }
    match of.remote.forge {
        Forge::GitHub => github::act(of, action),
        Forge::GitLab => {
            // GitLab wants the line's number on both sides when it is unchanged.
            let lines = match action {
                PullAction::CommentOnLine(c) => Some(line_on_both_sides(repo, of, c)?),
                _ => None,
            };
            gitlab::act(of, action, lines)
        }
        Forge::Bitbucket => bitbucket::act(of, action),
    }
}

/// *blocking*. What a job printed, without colours and time stamps.
pub fn job_log(of: &PullDetails, job: &JobRef) -> Result<String, String> {
    let raw = match of.remote.forge {
        Forge::GitHub => github::job_log(&of.remote, job)?,
        Forge::GitLab => gitlab::job_log(&of.remote, job)?,
        Forge::Bitbucket => bitbucket::job_log(job)?,
    };
    Ok(clean_log(&raw))
}

// ----- changed files -------------------------------------------------------------------------------

/// The changes of a request, as git sees them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullChanges {
    /// Where its branch left the base branch.
    pub base: String,
    pub head: String,
    pub files: Vec<CommitFile>,
    /// One patch of all files, with their unchanged lines when that is not too much.
    pub patch: String,
}

/// More than this and the patch only has a few lines around each change.
const MAX_FULL_PATCH: usize = 3_000_000;
/// More than this is not shown at all.
const MAX_PATCH: usize = 12_000_000;
const FETCH: Duration = Duration::from_secs(120);

fn has_commit(repo: &Path, sha: &str) -> bool {
    !sha.is_empty() && !sha.starts_with('-') && git::ref_ok(repo, &format!("{sha}^{{commit}}"))
}

fn remote_name(repo: &Path) -> Option<String> {
    let remotes = git::remotes(repo);
    remotes.iter().find(|r| *r == "origin").or(remotes.first()).cloned()
}

/// The ref the host keeps for a request's commits, also when they are in a fork.
fn head_ref(forge: Forge, number: u64, source_branch: &str) -> String {
    match forge {
        Forge::GitHub => format!("refs/pull/{number}/head"),
        Forge::GitLab => format!("refs/merge-requests/{number}/head"),
        Forge::Bitbucket => format!("refs/heads/{source_branch}"),
    }
}

/// *blocking* (git; fetches when the commits are not there yet). No branch is moved.
pub fn changes(repo: &Path, of: &PullDetails) -> Result<PullChanges, String> {
    if !has_commit(repo, &of.head_sha) || !has_commit(repo, &of.base_sha) {
        let remote = remote_name(repo).ok_or("This repo has no remote.")?;
        let head = head_ref(of.pull.forge, of.pull.number, &of.source_branch);
        for wanted in [head, format!("refs/heads/{}", of.pull.base)] {
            let fetched = git::run_remote(repo, FETCH, &["fetch", "--no-tags", &remote, &wanted]);
            // The base branch of an old request may be gone; what matters is checked below.
            if !fetched.ok() && !has_commit(repo, &of.head_sha) {
                return Err(format!("Could not fetch the commits: {}", fetched.message()));
            }
        }
    }
    if !has_commit(repo, &of.head_sha) {
        return Err("Its last commit is not on the host any more (the branch was deleted or lives in a fork).".into());
    }
    let from = if has_commit(repo, &of.base_sha) { of.base_sha.clone() } else { format!("refs/remotes/{}/{}", remote_name(repo).unwrap_or_default(), of.pull.base) };
    let merge_base = git::run(repo, &["merge-base", &from, &of.head_sha]);
    if !merge_base.ok() {
        return Err(format!("Could not find where it left {}.", of.pull.base));
    }
    let base = merge_base.out().trim().to_string();
    let head = git::run(repo, &["rev-parse", &format!("{}^{{commit}}", of.head_sha)]).out().trim().to_string();
    let files = commit_files(repo, &head, Some(&base)).map_err(|e| e.message)?;
    let patch = |context: &str| {
        git::run(
            repo,
            &["-c", "core.quotePath=false", "diff", "-M", "--no-color", "--no-ext-diff", "--no-textconv", "--src-prefix=a/", "--dst-prefix=b/", context, &base, &head, "--"],
        )
    };
    let mut result = patch("-U100000");
    if result.stdout.len() > MAX_FULL_PATCH || !result.ok() {
        result = patch("-U8");
    }
    if !result.ok() {
        return Err(result.message());
    }
    if result.stdout.len() > MAX_PATCH {
        return Err("These changes are too large to show here.".into());
    }
    Ok(PullChanges { base, head, files, patch: result.stdout })
}

/// The line of a comment on the old and on the new side: both for an unchanged line, else the
/// one it is on.
type Lines = (Option<usize>, Option<usize>);

fn line_on_both_sides(repo: &Path, of: &PullDetails, comment: &NewLineComment) -> Result<Lines, String> {
    let changes = changes(repo, of)?;
    let old_path = comment.old_path.as_deref().unwrap_or(&comment.path);
    let diff = gitops::file_diff_renamed(repo, old_path, &comment.path, &Version::Rev(changes.base), &Version::Rev(changes.head)).map_err(|e| e.message)?;
    Ok(line_pair(&diff.changes, comment.side, comment.line))
}

fn line_pair(changes: &[Change], side: Side, line: usize) -> Lines {
    let mut shift: isize = 0; // new - old, after the changes above the line
    for change in changes {
        let (start, len) = match side {
            Side::Old => (change.old_start, change.old_len),
            Side::New => (change.new_start, change.new_len),
        };
        if line < start {
            break;
        }
        if line < start + len {
            return if side == Side::Old { (Some(line), None) } else { (None, Some(line)) };
        }
        shift += change.new_len as isize - change.old_len as isize;
    }
    match side {
        Side::Old => (Some(line), Some((line as isize + shift).max(1) as usize)),
        Side::New => (Some((line as isize - shift).max(1) as usize), Some(line)),
    }
}

/// *blocking* (git). The branch to make a worktree on for reviewing `pull` in clone `repo`: its
/// own, or for one from a fork a local `review-<number>` with its commits.
pub fn review_branch(repo: &Path, pull: &OpenPull) -> Result<String, String> {
    if !pull.fork {
        return Ok(pull.source_branch.clone());
    }
    if pull.pull.forge == Forge::Bitbucket {
        return Err("Bitbucket does not give access to the commits of a fork from the main repo. Open it on the web.".into());
    }
    let remote = remote_name(repo).ok_or("This repo has no remote.")?;
    let branch = format!("review-{}", pull.pull.number);
    let refspec = format!("{}:refs/heads/{branch}", head_ref(pull.pull.forge, pull.pull.number, &pull.source_branch));
    let fetched = git::run_remote(repo, FETCH, &["fetch", "--no-tags", &remote, &refspec]);
    // Never forced: a branch from an earlier review that has other commits stays as it is.
    if !fetched.ok() && !git::ref_exists(repo, &format!("refs/heads/{branch}")) {
        return Err(format!("Could not fetch it: {}", fetched.message()));
    }
    Ok(branch)
}

// ----- text ----------------------------------------------------------------------------------------

/// `2026-12-22T06:24:47.716Z` or with `+01:00`, as seconds since 1970.
fn parse_time(text: &str) -> Option<i64> {
    let (date, rest) = text.split_once('T')?;
    let mut parts = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, d) = (parts.next()??, parts.next()??, parts.next()??);
    let clock = rest.get(..8)?;
    let mut parts = clock.split(':').map(|p| p.parse::<i64>().ok());
    let (h, min, s) = (parts.next()??, parts.next()??, parts.next()??);
    let zone = rest.get(8..)?.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match zone.as_bytes().first() {
        Some(sign @ (b'+' | b'-')) => {
            let digits: String = zone[1..].chars().filter(char::is_ascii_digit).collect();
            let minutes = digits.get(..2)?.parse::<i64>().ok()? * 60 + digits.get(2..4).and_then(|m| m.parse::<i64>().ok()).unwrap_or(0);
            if *sign == b'+' { minutes } else { -minutes }
        }
        _ => 0,
    };
    Some(crate::gitlog::days_from_civil(y, m, d) * 86_400 + h * 3600 + min * 60 + s - offset * 60)
}

/// "just now", "5 min ago", "3 h ago", "12 days ago".
pub fn age(time: i64, now: i64) -> String {
    let seconds = (now - time).max(0);
    let many = |n: i64, what: &str| if n == 1 { format!("1 {what} ago") } else { format!("{n} {what}s ago") };
    match seconds {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", seconds / 60),
        3600..=86_399 => format!("{} h ago", seconds / 3600),
        86_400..=5_183_999 => many(seconds / 86_400, "day"),
        5_184_000..=31_535_999 => many(seconds / 2_592_000, "month"),
        _ => many(seconds / 31_536_000, "year"),
    }
}

/// A job's output for reading: no escape codes, no time stamps, no overwritten progress lines.
fn clean_log(raw: &str) -> String {
    use std::sync::OnceLock;
    static CODES: OnceLock<regex::Regex> = OnceLock::new();
    static STAMP: OnceLock<regex::Regex> = OnceLock::new();
    let codes = CODES.get_or_init(|| regex::Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]|\x1b\][^\x07]*\x07|section_(?:start|end):\d+:[^\r\n]*\r?").unwrap());
    // GitHub: `2026-12-22T06:24:47.7160000Z `; GitLab adds a stream mark (`00O `, `01E+`)
    let stamp = STAMP.get_or_init(|| regex::Regex::new(r"^\x{feff}?\d{4}-\d\d-\d\dT[\d:.]+Z (?:\d\d[OE][ +])?").unwrap());
    let mut out = String::with_capacity(raw.len());
    for line in codes.replace_all(raw, "").split('\n') {
        let line = stamp.replace(line.trim_end_matches('\r'), "");
        out.push_str(line.rsplit('\r').next().unwrap_or(""));
        out.push('\n');
    }
    out.trim_end().to_string()
}

/// The part of a cleaned log that says why it failed: around GitHub's `##[error]` lines, else the
/// end. At most `max` lines.
pub fn failing_part(log: &str, max: usize) -> String {
    let lines: Vec<&str> = log.lines().collect();
    let first = lines.iter().position(|l| l.contains("##[error]"));
    let end = match lines.iter().rposition(|l| l.contains("##[error]")) {
        // what comes after the errors is clean-up
        Some(last) => (last + 5).min(lines.len()),
        None => lines.len(),
    };
    let start = match first {
        Some(first) => first.saturating_sub(max / 2).max(end.saturating_sub(max)),
        None => end.saturating_sub(max),
    };
    lines[start..end].join("\n")
}

/// Threads as text for an agent: where, the code's line, and who said what.
pub fn threads_text(of: &PullDetails, threads: &[&Thread]) -> String {
    let mut out = format!("# Review comments on {} {} ({} → {})\n\n{}\n", of.pull.reference(), of.pull.title, of.source_branch, of.pull.base, of.pull.url);
    for thread in threads {
        let place = match &thread.place {
            Some(Place { path, line: Some(line), side, .. }) => format!("{path}:{line}{}", if *side == Side::Old { " (removed line, old version)" } else { "" }),
            Some(Place { path, outdated: true, .. }) => format!("{path} (on code that changed since)"),
            Some(Place { path, .. }) => path.clone(),
            None => "General comment".into(),
        };
        out.push_str(&format!("\n## {place}\n"));
        for comment in &thread.comments {
            out.push_str(&format!("\n**{}**:\n\n{}\n", comment.author, comment.body.trim()));
        }
    }
    out
}

// ----- shared by the hosts -------------------------------------------------------------------------

fn str_at<'a>(item: &'a Value, pointer: &str) -> &'a str {
    item.pointer(pointer).and_then(Value::as_str).unwrap_or_default()
}

fn bool_at(item: &Value, pointer: &str) -> bool {
    item.pointer(pointer).and_then(Value::as_bool).unwrap_or(false)
}

fn list_at<'a>(item: &'a Value, pointer: &str) -> &'a [Value] {
    item.pointer(pointer).and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default()
}

/// The worst of several checks, as [`PullRequest::checks`] has it.
fn together(checks: &[Check]) -> Checks {
    let has = |state| checks.iter().any(|c| c.state == state);
    [Checks::Failing, Checks::Pending, Checks::Passing].into_iter().find(|s| has(*s)).unwrap_or(Checks::None)
}

/// Who to add and who to remove to get from `now` to `chosen`, by id.
fn difference(now: &[String], chosen: &[Person]) -> (Vec<String>, Vec<String>) {
    let add = chosen.iter().map(|p| p.id.clone()).filter(|id| !now.contains(id)).collect();
    let remove = now.iter().filter(|id| !chosen.iter().any(|p| p.id == **id)).cloned().collect();
    (add, remove)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::diff_changes;

    #[test]
    fn times_are_read_with_their_zone() {
        assert_eq!(parse_time("1970-01-02T00:00:01Z"), Some(86_401));
        assert_eq!(parse_time("2026-12-22T06:24:47.716Z"), parse_time("2026-12-22T07:24:47+01:00"));
        assert_eq!(parse_time("2026-12-22T06:24:47.123456-0130"), parse_time("2026-12-22T07:54:47Z"));
        assert_eq!(parse_time("yesterday"), None);
        assert_eq!(age(0, 30), "just now");
        assert_eq!(age(0, 7200), "2 h ago");
        assert_eq!(age(0, 86_400), "1 day ago");
    }

    #[test]
    fn a_line_has_its_number_on_both_sides_only_when_unchanged() {
        // b removed, x and y added after d
        let changes = diff_changes("f", Some("a\nb\nc\nd\ne\n"), Some("a\nc\nd\nx\ny\ne\n")).changes;
        assert_eq!(line_pair(&changes, Side::New, 1), (Some(1), Some(1)));
        assert_eq!(line_pair(&changes, Side::Old, 2), (Some(2), None));
        assert_eq!(line_pair(&changes, Side::New, 2), (Some(3), Some(2)));
        assert_eq!(line_pair(&changes, Side::New, 4), (None, Some(4)));
        assert_eq!(line_pair(&changes, Side::New, 6), (Some(5), Some(6)));
        assert_eq!(line_pair(&changes, Side::Old, 5), (Some(5), Some(6)));
    }

    #[test]
    fn logs_are_cleaned_and_cut_to_the_error() {
        let raw = "\u{feff}2026-12-22T06:24:47.7160000Z \u{1b}[31mred\u{1b}[0m\r\n2026-12-22T06:24:48.0000000Z 10%\r100%\n";
        assert_eq!(clean_log(raw), "red\n100%");
        assert_eq!(clean_log("section_start:123:build\r\u{1b}[0Kgo\n2026-12-22T06:24:47.716Z 00O hi"), "go\nhi");
        let mut log: Vec<String> = (0..500).map(|n| format!("line {n}")).collect();
        log[300] = "##[error]boom".into();
        let part = failing_part(&log.join("\n"), 100);
        assert!(part.contains("boom") && part.contains("line 250") && !part.contains("line 400"), "{part}");
        assert_eq!(failing_part("a\nb\nc", 2), "b\nc");
    }

    #[test]
    fn picks_become_additions_and_removals() {
        let person = |id: &str| Person { id: id.into(), name: id.into() };
        let (add, remove) = difference(&["a".into(), "b".into()], &[person("b"), person("c")]);
        assert_eq!((add, remove), (vec!["c".to_string()], vec!["a".to_string()]));
    }

    #[test]
    fn changes_are_those_since_the_branch_left_its_base() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let run = |args: &[&str]| {
            let all = [&["-c", "user.name=t", "-c", "user.email=t@example.com"], args].concat();
            let result = git::run(dir, &all);
            assert!(result.ok(), "{}", result.message());
            result.out().trim().to_string()
        };
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("é.txt"), "one\ntwo\n").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "first"]);
        run(&["checkout", "-q", "-b", "feature"]);
        std::fs::write(dir.join("é.txt"), "one\n2\n").unwrap();
        run(&["commit", "-q", "-am", "change"]);
        let head = run(&["rev-parse", "HEAD"]);
        run(&["checkout", "-q", "main"]);
        std::fs::write(dir.join("other.txt"), "x\n").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "elsewhere"]);
        let base = run(&["rev-parse", "HEAD"]);
        let mut of = github::tests::sample();
        (of.head_sha, of.base_sha) = (head, base);
        let found = changes(dir, &of).unwrap();
        assert_eq!(found.files.len(), 1, "what main got since is not a change: {:?}", found.files);
        assert_eq!(found.files[0].path, "é.txt");
        assert!(found.patch.contains("+++ b/é.txt") && found.patch.contains("-two\n+2"), "{}", found.patch);
    }

    /// Reads real requests, for a look at what the hosts answer today:
    /// `TANDOM_LIVE_PULLS="github.com/cli/cli#1 gitlab.com/gitlab-org/cli#4207" cargo test -p tandom_core live -- --ignored --nocapture`.
    #[test]
    #[ignore = "asks GitHub and GitLab with the user's accounts"]
    fn live_requests_are_read() {
        for spec in std::env::var("TANDOM_LIVE_PULLS").unwrap_or_default().split_whitespace() {
            let (repo, number) = spec.split_once('#').unwrap();
            let (host, path) = repo.split_once('/').unwrap();
            let forge = if host.contains("gitlab") { Forge::GitLab } else { Forge::GitHub };
            let remote = Remote { forge, host: host.into(), path: path.into() };
            let number = number.parse().unwrap();
            let (of, open) = match forge {
                Forge::GitLab => (gitlab::details(&remote, number), gitlab::list_open(&remote)),
                _ => (github::details(&remote, number), github::list_open(&remote)),
            };
            let (of, open) = (of.unwrap(), open.unwrap());
            println!("{} {} by {} [{}] fork={} {:?}", of.pull.reference(), of.pull.title, of.author, of.pull.status_line(), of.fork, of.merging);
            println!("  reviewers {:?}", of.reviewers.iter().map(|r| (&r.person.name, r.state)).collect::<Vec<_>>());
            let lines = of.threads.iter().filter(|t| t.place.as_ref().is_some_and(|p| p.line.is_some())).count();
            println!("  {} threads, {lines} on a line, {} unresolved; labels {:?}; {} open requests", of.threads.len(), of.unresolved(), of.labels, open.len());
            for check in of.checks.iter().take(6) {
                println!("  check {} {:?} log={}", check.name, check.state, check.job.is_some());
            }
            if let Some(job) = of.checks.iter().filter(|c| c.state == Checks::Failing).chain(&of.checks).find_map(|c| c.job.as_ref()) {
                let log = job_log(&of, job).map(|log| failing_part(&log, 400));
                println!("  log: {:?}", log.map(|l| (l.lines().count(), l.lines().rev().take(2).map(|l| l.chars().take(100).collect::<String>()).collect::<Vec<_>>())));
            }
            assert!(!of.head_sha.is_empty() && !of.base_sha.is_empty());
        }
    }
}
