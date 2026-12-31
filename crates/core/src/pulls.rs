//! Pull requests (GitHub, Bitbucket) and merge requests (GitLab) of a ticket's branches: finding
//! the one of a branch with its checks and review state, and opening a new one.
//!
//! As in [`crate::forge`], the account is the one of the host's own CLI (`gh`, `glab`), or git's
//! login for bitbucket.org ([`crate::forge::bitbucket`]), so this app stores no tokens; a repo
//! whose `origin` is on none of these hosts simply has no pull requests.
//! Every call goes to the host by name (`gh -R host/owner/repo`, `glab api` with
//! `GITLAB_HOST`), never through the CLI's own idea of the current repo, so a fork or a second
//! remote can not send it elsewhere.
//!
//! All functions block (network): call them from a background thread.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::config::{WorkspaceConfig, FILE_NAME};
use crate::forge::{first_line, run_cli, Forge};
use crate::http::encode;
use crate::{env, git, gitops};

/// How long an upload may take.
const UPLOAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrState {
    Open,
    Draft,
    Merged,
    Closed,
}

/// The checks (GitHub), pipeline (GitLab) or build statuses (Bitbucket) of the request's last
/// commit, together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checks {
    /// No checks at all.
    None,
    Pending,
    Passing,
    Failing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Review {
    Approved,
    ChangesRequested,
    /// A review is required and was not given yet.
    Required,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequest {
    pub forge: Forge,
    /// The number on GitHub, the `iid` on GitLab, the `id` on Bitbucket.
    pub number: u64,
    pub title: String,
    /// The web page.
    pub url: String,
    /// The branch it goes into.
    pub base: String,
    pub state: PrState,
    pub checks: Checks,
    pub review: Option<Review>,
}

impl PullRequest {
    /// `#12` on GitHub and Bitbucket, `!12` on GitLab, as the hosts write them.
    pub fn reference(&self) -> String {
        match self.forge {
            Forge::GitHub | Forge::Bitbucket => format!("#{}", self.number),
            Forge::GitLab => format!("!{}", self.number),
        }
    }

    /// Open or draft: still to be merged.
    pub fn is_open(&self) -> bool {
        matches!(self.state, PrState::Open | PrState::Draft)
    }

    /// One line about where it stands: "Open · checks passing · approved".
    pub fn status_line(&self) -> String {
        let mut parts = vec![match self.state {
            PrState::Open => "Open",
            PrState::Draft => "Draft",
            PrState::Merged => "Merged",
            PrState::Closed => "Closed",
        }
        .to_string()];
        if self.is_open() {
            match self.checks {
                Checks::None => {}
                Checks::Pending => parts.push("checks running".into()),
                Checks::Passing => parts.push("checks passing".into()),
                Checks::Failing => parts.push("checks failing".into()),
            }
            match self.review {
                None => {}
                Some(Review::Approved) => parts.push("approved".into()),
                Some(Review::ChangesRequested) => parts.push("changes requested".into()),
                Some(Review::Required) => parts.push("review required".into()),
            }
        }
        parts.join(" · ")
    }
}

/// "pull request" on GitHub and Bitbucket, "merge request" on GitLab.
pub fn noun(forge: Forge) -> &'static str {
    match forge {
        Forge::GitHub | Forge::Bitbucket => "pull request",
        Forge::GitLab => "merge request",
    }
}

/// Where a repo's pull requests live: its `origin` (else its first remote).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub forge: Forge,
    pub host: String,
    /// `owner/name`, or `group/subgroup/name` on GitLab.
    pub path: String,
}

/// *blocking* (runs git; for a host that is not obviously GitHub, GitLab or Bitbucket, asks the CLIs which
/// of them is logged in to it). Errors say why the repo has no pull requests.
pub fn remote_of(repo: &Path) -> Result<Remote, String> {
    let remotes = git::remotes(repo);
    let Some(name) = remotes.iter().find(|r| *r == "origin").or(remotes.first()) else {
        return Err("This repo has no remote.".into());
    };
    let url = git::run(repo, &["remote", "get-url", name]).out();
    let Some((host, path)) = parse_remote_url(&url) else {
        return Err(format!("{name} ({url}) is not on GitHub, GitLab or Bitbucket."));
    };
    let lower = host.to_lowercase();
    let forge = if lower == crate::forge::bitbucket::HOST {
        Forge::Bitbucket
    } else if lower.contains("bitbucket") {
        return Err(format!("{host} is a self-hosted Bitbucket; only bitbucket.org is supported."));
    } else if lower.contains("github") {
        Forge::GitHub
    } else if lower.contains("gitlab") {
        Forge::GitLab
    } else if logged_in(Forge::GitHub, &host) {
        Forge::GitHub
    } else if logged_in(Forge::GitLab, &host) {
        Forge::GitLab
    } else {
        return Err(format!("{host} is not GitHub, GitLab or Bitbucket, or you are not signed in to it (Settings → Git accounts)."));
    };
    Ok(Remote { forge, host, path })
}

fn logged_in(forge: Forge, host: &str) -> bool {
    let Some(cli) = env::find(forge.cli()) else {
        return false;
    };
    // --active: without it gh fails when any other account on the host has a stale token
    let args: &[&str] = match forge {
        Forge::GitHub => &["auth", "status", "--active", "--hostname", host],
        Forge::GitLab => &["auth", "status", "--hostname", host],
        Forge::Bitbucket => return false,
    };
    run_cli(&cli, args, None).0
}

/// Host and path of a remote URL: `https://host[:port]/a/b(.git)`, `ssh://user@host[:port]/a/b`
/// and `user@host:a/b`. `None` for a local path or anything without both.
fn parse_remote_url(url: &str) -> Option<(String, String)> {
    let url = url.trim();
    let (host, path) = if let Some((_, rest)) = url.split_once("://") {
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit('@').next()?;
        (host.split(':').next()?.to_string(), path.to_string())
    } else {
        let (before, path) = url.split_once(':')?;
        if before.contains('/') || before.is_empty() {
            return None;
        }
        (before.rsplit('@').next()?.to_string(), path.to_string())
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path).trim_matches('/');
    (!host.is_empty() && path.contains('/')).then(|| (host, path.to_string()))
}

/// Whether [`attach`] works there. Bitbucket has no way to add a file to a description.
pub fn can_attach(forge: Forge) -> bool {
    matches!(forge, Forge::GitHub | Forge::GitLab)
}

/// *blocking*. Puts the picture or video at `file` at the end of the description of the GitHub pull
/// request or GitLab merge request at `url`, where it is shown (a video in a player).
pub(crate) fn attach(url: &str, file: &Path) -> Result<(), String> {
    if let Some((host, project, number)) = merge_request_of(url) {
        return attach_gitlab(&host, &project, number, file);
    }
    let cli = cli(Forge::GitHub)?;
    let file = file.to_str().ok_or("The name of the file can not be read.")?;
    let (ok, out, err) = crate::forge::run_cli_within(&cli, &["pr", "edit", url, "--attach", file], None, None, UPLOAD_TIMEOUT);
    if ok {
        return Ok(());
    }
    Err(attach_error(cli_error(Forge::GitHub, &out, &err)))
}

/// Host, project path and number of a merge request's page; `None` for any other page.
fn merge_request_of(url: &str) -> Option<(String, String, u64)> {
    let (project, number) = url.split_once("/-/merge_requests/")?;
    let (host, path) = parse_remote_url(project)?;
    let number = number.split(['/', '?', '#']).next()?.parse().ok()?;
    Some((host, path, number))
}

/// GitLab takes the file into the project first, and answers with the Markdown that shows it.
fn attach_gitlab(host: &str, project: &str, number: u64, file: &Path) -> Result<(), String> {
    let cli = cli(Forge::GitLab)?;
    let file = file.to_str().ok_or("The name of the file can not be read.")?;
    let call = |args: &[&str], input: Option<Vec<u8>>| -> Result<Value, String> {
        let (ok, out, err) = crate::forge::run_cli_within(&cli, args, Some(host), input, UPLOAD_TIMEOUT);
        if !ok {
            return Err(attach_error(cli_error(Forge::GitLab, &out, &err)));
        }
        serde_json::from_str(&out).map_err(|e| format!("Unexpected answer from glab: {e}"))
    };
    let project = format!("projects/{}", encode(project));
    let request = format!("{project}/merge_requests/{number}");
    let uploaded = call(&["api", "--method", "POST", &format!("{project}/uploads"), "--form", &format!("file=@{file}")], None)?;
    let shown = text(&uploaded, "markdown");
    if shown.is_empty() {
        return Err("GitLab did not say where the video is.".into());
    }
    // read after the upload, which can take minutes: someone may have edited it meanwhile
    let now = call(&["api", &request], None)?;
    let body = serde_json::json!({ "description": with_attachment(&text(&now, "description"), &shown) });
    call(&["api", "--method", "PUT", &request, "--input", "-", "-H", "Content-Type: application/json"], Some(body.to_string().into_bytes()))?;
    Ok(())
}

fn with_attachment(description: &str, shown: &str) -> String {
    match description.trim_end() {
        "" => shown.to_string(),
        text => format!("{text}\n\n{shown}"),
    }
}

/// `gh` learned `--attach` in 2.99 (September 2026).
fn attach_error(error: String) -> String {
    if error.contains("unknown flag: --form") {
        "This needs a newer GitLab CLI. Update it with `brew upgrade glab`.".into()
    } else if error.contains("unknown flag") {
        "This needs GitHub CLI 2.99 or newer. Update it with `brew upgrade gh`.".into()
    } else {
        error
    }
}

pub(crate) fn cli(forge: Forge) -> Result<PathBuf, String> {
    env::find(forge.cli()).ok_or_else(|| {
        format!("{} is not installed. Install it with `{}`, then sign in in Settings → Git accounts.", forge.cli(), forge.install_hint())
    })
}

/// The CLI's complaint, with the host's own error text when it sent one.
pub(crate) fn cli_error(forge: Forge, out: &str, err: &str) -> String {
    let mut message = first_line(err);
    if let Ok(json) = serde_json::from_str::<Value>(out) {
        let detail = json
            .get("errors")
            .and_then(Value::as_array)
            .and_then(|errors| errors.iter().find_map(|e| e.get("message").and_then(Value::as_str).or(e.as_str())))
            .or_else(|| json.get("message").and_then(Value::as_str))
            .map(str::to_string)
            .or_else(|| json.get("message").and_then(Value::as_array).map(|m| m.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")));
        if let Some(detail) = detail.filter(|d| !d.is_empty()) {
            // gh puts a plain error in both places
            message = if message.is_empty() {
                detail
            } else if message.contains(&detail) {
                message
            } else {
                format!("{message}: {detail}")
            };
        }
    }
    if message.is_empty() {
        message = first_line(out);
    }
    if message.to_lowercase().contains("auth login") || message.contains("401") {
        message = format!("{message} (log in with `{} auth login`)", forge.cli());
    }
    if message.is_empty() {
        format!("{} failed.", forge.cli())
    } else {
        message
    }
}

// ----- finding -------------------------------------------------------------------------------------

const GITHUB_FIELDS: &str = "number,title,url,state,isDraft,reviewDecision,statusCheckRollup,baseRefName";

/// *blocking* (one or two requests). The pull request of `branch` in `repo`: the open one, else
/// the last merged, else the last closed. `Ok(None)` when there is none, or the repo is not on
/// GitHub or GitLab.
pub fn find(repo: &Path, branch: &str) -> Result<Option<PullRequest>, String> {
    let Ok(remote) = remote_of(repo) else {
        return Ok(None);
    };
    find_on(&remote, branch)
}

fn find_on(remote: &Remote, branch: &str) -> Result<Option<PullRequest>, String> {
    if remote.forge == Forge::Bitbucket {
        return Ok(pick(crate::forge::bitbucket::pulls_of(&remote.path, branch)?));
    }
    let cli = cli(remote.forge)?;
    match remote.forge {
        Forge::GitHub => {
            let target = format!("{}/{}", remote.host, remote.path);
            let args = ["pr", "list", "-R", &target, "--head", branch, "--state", "all", "--limit", "20", "--json", GITHUB_FIELDS];
            let (ok, out, err) = run_cli(&cli, &args, None);
            if !ok {
                return Err(cli_error(remote.forge, &out, &err));
            }
            Ok(pick(parse_github_list(&out)?))
        }
        Forge::GitLab => {
            let project = encode(&remote.path);
            let list = format!("projects/{project}/merge_requests?source_branch={}&state=all&per_page=20", encode(branch));
            let (ok, out, err) = run_cli(&cli, &["api", &list], Some(&remote.host));
            if !ok {
                return Err(cli_error(remote.forge, &out, &err));
            }
            let Some(mut pr) = pick(parse_gitlab_list(&out)?) else {
                return Ok(None);
            };
            // The list has no pipeline; the request itself has its last one.
            if pr.is_open() {
                let one = format!("projects/{project}/merge_requests/{}", pr.number);
                let (ok, out, _) = run_cli(&cli, &["api", &one], Some(&remote.host));
                if let Some(json) = ok.then(|| serde_json::from_str::<Value>(&out).ok()).flatten() {
                    pr.checks = gitlab_pipeline(&json);
                }
                // Who approved is a request of its own; the merge status only says what is missing.
                if pr.review.is_none() {
                    let (ok, out, _) = run_cli(&cli, &["api", &format!("{one}/approvals")], Some(&remote.host));
                    if ok && serde_json::from_str::<Value>(&out).is_ok_and(|json| gitlab_approved(&json)) {
                        pr.review = Some(Review::Approved);
                    }
                }
            }
            Ok(Some(pr))
        }
        Forge::Bitbucket => unreachable!("asked above"),
    }
}

/// The open one first, then the newest merged, then the newest (the hosts list newest first).
fn pick(prs: Vec<PullRequest>) -> Option<PullRequest> {
    let open = prs.iter().position(PullRequest::is_open);
    let merged = prs.iter().position(|p| p.state == PrState::Merged);
    let ix = open.or(merged).or((!prs.is_empty()).then_some(0))?;
    prs.into_iter().nth(ix)
}

pub(crate) fn text(item: &Value, key: &str) -> String {
    item.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn parse_github_list(out: &str) -> Result<Vec<PullRequest>, String> {
    let json: Value = serde_json::from_str(out).map_err(|e| format!("Unexpected answer from gh: {e}"))?;
    Ok(json.as_array().map(|items| items.iter().map(parse_github).collect()).unwrap_or_default())
}

pub(crate) fn parse_github(item: &Value) -> PullRequest {
    let draft = item.get("isDraft").and_then(Value::as_bool).unwrap_or(false);
    let state = match text(item, "state").as_str() {
        "MERGED" => PrState::Merged,
        "CLOSED" => PrState::Closed,
        _ if draft => PrState::Draft,
        _ => PrState::Open,
    };
    let review = match text(item, "reviewDecision").as_str() {
        "APPROVED" => Some(Review::Approved),
        "CHANGES_REQUESTED" => Some(Review::ChangesRequested),
        "REVIEW_REQUIRED" => Some(Review::Required),
        _ => None,
    };
    PullRequest {
        forge: Forge::GitHub,
        number: item.get("number").and_then(Value::as_u64).unwrap_or(0),
        title: text(item, "title"),
        url: text(item, "url"),
        base: text(item, "baseRefName"),
        state,
        checks: github_checks(item.get("statusCheckRollup")),
        review,
    }
}

/// GitHub's check runs and commit statuses together: failing when one failed, else running
/// when one is not done, else passing.
pub(crate) fn github_checks(rollup: Option<&Value>) -> Checks {
    let Some(items) = rollup.and_then(Value::as_array).filter(|items| !items.is_empty()) else {
        return Checks::None;
    };
    let mut pending = false;
    for item in items {
        // A CheckRun has status and conclusion, a StatusContext a state.
        let state = text(item, "state");
        let status = text(item, "status");
        let conclusion = text(item, "conclusion");
        let failed = matches!(state.as_str(), "FAILURE" | "ERROR")
            || matches!(conclusion.as_str(), "FAILURE" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" | "STARTUP_FAILURE");
        if failed {
            return Checks::Failing;
        }
        let running = matches!(state.as_str(), "PENDING" | "EXPECTED") || (!status.is_empty() && status != "COMPLETED");
        pending |= running;
    }
    if pending {
        Checks::Pending
    } else {
        Checks::Passing
    }
}

fn parse_gitlab_list(out: &str) -> Result<Vec<PullRequest>, String> {
    let json: Value = serde_json::from_str(out).map_err(|e| format!("Unexpected answer from glab: {e}"))?;
    Ok(json.as_array().map(|items| items.iter().map(parse_gitlab).collect()).unwrap_or_default())
}

pub(crate) fn parse_gitlab(item: &Value) -> PullRequest {
    let draft = item.get("draft").or(item.get("work_in_progress")).and_then(Value::as_bool).unwrap_or(false);
    let state = match text(item, "state").as_str() {
        "merged" => PrState::Merged,
        "closed" | "locked" => PrState::Closed,
        _ if draft => PrState::Draft,
        _ => PrState::Open,
    };
    let review = match text(item, "detailed_merge_status").as_str() {
        "not_approved" => Some(Review::Required),
        "requested_changes" => Some(Review::ChangesRequested),
        _ => None,
    };
    PullRequest {
        forge: Forge::GitLab,
        number: item.get("iid").and_then(Value::as_u64).unwrap_or(0),
        title: text(item, "title"),
        url: text(item, "web_url"),
        base: text(item, "target_branch"),
        state,
        checks: gitlab_pipeline(item),
        review,
    }
}

/// Whether someone approved and no approval is missing. `approved` alone is also true for a
/// project that asks for none.
pub(crate) fn gitlab_approved(approvals: &Value) -> bool {
    approvals.get("approved").and_then(Value::as_bool) == Some(true)
        && approvals.get("approved_by").and_then(Value::as_array).is_some_and(|by| !by.is_empty())
}

pub(crate) fn gitlab_pipeline(item: &Value) -> Checks {
    let status = item.get("head_pipeline").or(item.get("pipeline")).and_then(|p| p.get("status")).and_then(Value::as_str);
    match status {
        None | Some("skipped" | "manual") => Checks::None,
        Some("success") => Checks::Passing,
        Some("failed" | "canceled") => Checks::Failing,
        Some(_) => Checks::Pending,
    }
}

// ----- creating ------------------------------------------------------------------------------------

/// What one repo of a ticket needs for a new pull request, for the Create dialog.
#[derive(Debug, Clone, PartialEq)]
pub struct PullPlan {
    /// The current branch; `None` on a detached HEAD.
    pub branch: Option<String>,
    /// Where the pull request would go.
    pub base: String,
    pub remote: Result<Remote, String>,
    /// Subjects of the commits on the branch that are not on the base, oldest first.
    pub commits: Vec<String>,
    /// The branch is not on the remote yet, or has commits that are not.
    pub needs_push: bool,
    /// The open pull request of the branch, when it has one.
    pub existing: Option<PullRequest>,
    /// Why the host could not be asked for an existing one.
    pub error: Option<String>,
}

impl PullPlan {
    /// Why no pull request can be made for this repo, as the dialog says it; `None` when one can.
    pub fn blocked(&self) -> Option<String> {
        let branch = self.branch.as_deref();
        match (&self.remote, branch) {
            (Err(why), _) => Some(why.clone()),
            (_, None) => Some("Not on a branch (detached HEAD).".into()),
            (_, Some(b)) if b == self.base => Some(format!("On {b}, the base branch itself.")),
            (Ok(_), _) if self.existing.is_some() => {
                Some(format!("Has {} already.", self.existing.as_ref().map(PullRequest::reference).unwrap_or_default()))
            }
            _ if self.error.is_some() => self.error.clone(),
            _ if self.commits.is_empty() => Some(format!("No commits that {} does not have.", self.base)),
            _ => None,
        }
    }
}

/// *blocking* (git, one request to the host). What a pull request of `repo`'s current branch
/// into `base` would hold.
pub fn plan(repo: &Path, base: &str) -> PullPlan {
    let branch = git::current_branch(repo);
    let remote = remote_of(repo);
    let base_ref = if git::ref_exists(repo, &format!("refs/remotes/origin/{base}")) { format!("origin/{base}") } else { base.to_string() };
    let log = git::run(repo, &["log", "--reverse", "--no-merges", "--format=%s", &format!("{base_ref}..HEAD"), "--"]);
    let commits: Vec<String> = if log.ok() { log.out().lines().map(str::to_string).filter(|l| !l.is_empty()).collect() } else { Vec::new() };
    let needs_push = match gitops::upstream(repo) {
        None => true,
        Some(_) => gitops::count(repo, "@{upstream}..HEAD").unwrap_or(0) > 0,
    };
    let (existing, error) = match (&remote, &branch) {
        (Ok(remote), Some(branch)) => match find_on(remote, branch) {
            Ok(pr) => (pr.filter(PullRequest::is_open), None),
            Err(e) => (None, Some(e)),
        },
        _ => (None, None),
    };
    PullPlan { branch, base: base.to_string(), remote, commits, needs_push, existing, error }
}

/// A pull request to open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPull {
    pub branch: String,
    pub base: String,
    pub title: String,
    pub body: String,
    pub draft: bool,
}

/// *blocking* (network). Pushes the branch when the remote does not have all of it yet, then opens
/// the pull request. Never forces a push: a rejected one is the error.
pub fn create(repo: &Path, new: &NewPull) -> Result<PullRequest, String> {
    let remote = remote_of(repo)?;
    // before the push: without an account there is nothing to push for
    match remote.forge {
        Forge::Bitbucket => crate::forge::bitbucket::check_login()?,
        forge => drop(cli(forge)?),
    }
    if new.title.trim().is_empty() {
        return Err("Give it a title.".into());
    }
    if git::current_branch(repo).as_deref() != Some(new.branch.as_str()) {
        return Err(format!("{} is not checked out any more.", new.branch));
    }
    let unpushed = match gitops::upstream(repo) {
        None => true,
        Some(_) => gitops::count(repo, "@{upstream}..HEAD").unwrap_or(0) > 0,
    };
    if unpushed {
        gitops::push(repo).map_err(|e| format!("Push failed: {}", e.message))?;
    }
    if remote.forge == Forge::Bitbucket {
        return crate::forge::bitbucket::create_pull(&remote.path, new);
    }
    let cli = cli(remote.forge)?;
    let title = new.title.trim();
    let (ok, out, err) = match remote.forge {
        Forge::GitHub => {
            let endpoint = format!("repos/{}/pulls", remote.path);
            let fields = [
                format!("head={}", new.branch),
                format!("base={}", new.base),
                format!("title={title}"),
                format!("body={}", new.body),
            ];
            let mut args = vec!["api", "--hostname", &remote.host, "--method", "POST", &endpoint];
            for field in &fields {
                args.extend(["-f", field.as_str()]);
            }
            args.extend(["-F", if new.draft { "draft=true" } else { "draft=false" }]);
            run_cli(&cli, &args, None)
        }
        Forge::GitLab => {
            let endpoint = format!("projects/{}/merge_requests", encode(&remote.path));
            let title = if new.draft { format!("Draft: {title}") } else { title.to_string() };
            let fields = [
                format!("source_branch={}", new.branch),
                format!("target_branch={}", new.base),
                format!("title={title}"),
                format!("description={}", new.body),
            ];
            let mut args = vec!["api", "--method", "POST", &endpoint];
            for field in &fields {
                args.extend(["-f", field.as_str()]);
            }
            run_cli(&cli, &args, Some(&remote.host))
        }
        Forge::Bitbucket => unreachable!("opened above"),
    };
    if !ok {
        return Err(cli_error(remote.forge, &out, &err));
    }
    let json: Value = serde_json::from_str(&out).map_err(|e| format!("Unexpected answer from {}: {e}", remote.forge.cli()))?;
    Ok(match remote.forge {
        Forge::GitHub => PullRequest {
            forge: Forge::GitHub,
            number: json.get("number").and_then(Value::as_u64).unwrap_or(0),
            title: text(&json, "title"),
            url: text(&json, "html_url"),
            base: json.get("base").map(|b| text(b, "ref")).unwrap_or_else(|| new.base.clone()),
            state: if json.get("draft").and_then(Value::as_bool).unwrap_or(false) { PrState::Draft } else { PrState::Open },
            checks: Checks::None,
            review: None,
        },
        Forge::GitLab | Forge::Bitbucket => parse_gitlab(&json),
    })
}

/// The title and description a new pull request starts with: the one commit's subject, else the
/// issue's title when it is known, else the ticket's name. The issue key goes in front when it is not
/// in there yet; the description lists the commits and links the issue.
pub fn default_text(ticket: &str, issue_title: Option<&str>, issue_link: Option<&str>, commits: &[String]) -> (String, String) {
    let key = crate::model::issue_key(ticket);
    let mut title = match commits {
        [one] => one.clone(),
        _ => issue_title.unwrap_or(ticket).to_string(),
    };
    if let Some(key) = &key {
        if !title.contains(key.as_str()) {
            title = format!("{key} {title}");
        }
    }
    let mut body = String::new();
    if let Some(link) = issue_link {
        body.push_str(link);
        body.push_str("\n\n");
    }
    if commits.len() > 1 {
        for commit in commits {
            body.push_str("- ");
            body.push_str(commit);
            body.push('\n');
        }
    }
    (title, body.trim_end().to_string())
}

/// *blocking* (reads the config and git). The branch repo `repo` (folder `repo_dir`) of ticket
/// folder `ticket` in workspace `root` started from: as saved when the ticket was made, else the
/// repo's base branch from the config, else origin's default branch, else the branch of the clone
/// in `main/`, else `main`. Never the branch `repo_dir` is on itself when that is a worktree.
pub fn base_branch(root: &Path, ticket: &str, repo: &str, repo_dir: &Path) -> String {
    if let Some(base) = WorkspaceConfig::load(&root.join(FILE_NAME)).ok().and_then(|cfg| cfg.base_branch(ticket, repo)) {
        return base;
    }
    if let Some(head) = git::origin_head(repo_dir) {
        return head;
    }
    let main = root.join(crate::model::MAIN);
    let clone = [main.join(repo), main].into_iter().find(|dir| git::is_git_dir(dir));
    let own = git::current_branch(repo_dir);
    match clone.and_then(|dir| git::current_branch(&dir).map(|branch| (dir, branch))) {
        // A worktree on the clone's own branch would be its own base.
        Some((dir, branch)) if dir == repo_dir || own.as_deref() != Some(branch.as_str()) => branch,
        _ => "main".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_gh_is_told_to_update() {
        assert!(attach_error("unknown flag: --attach".into()).contains("brew upgrade gh"));
        assert!(attach_error("unknown flag: --form".into()).contains("brew upgrade glab"));
        assert_eq!(attach_error("HTTP 403".into()), "HTTP 403");
    }

    #[test]
    fn a_merge_request_is_known_by_its_page() {
        let of = |host: &str, path: &str, number| Some((host.to_string(), path.to_string(), number));
        assert_eq!(merge_request_of("https://gitlab.com/acme/web/shop/-/merge_requests/561"), of("gitlab.com", "acme/web/shop", 561));
        assert_eq!(merge_request_of("https://git.acme.nl/a/b/-/merge_requests/7/diffs?x=1"), of("git.acme.nl", "a/b", 7));
        assert_eq!(merge_request_of("https://github.com/acme/shop/pull/12"), None);
    }

    #[test]
    fn a_video_goes_after_the_description() {
        assert_eq!(with_attachment("", "![v](/u/v.mp4)"), "![v](/u/v.mp4)");
        assert_eq!(with_attachment("Why.\n", "![v](/u/v.mp4)"), "Why.\n\n![v](/u/v.mp4)");
    }

    #[test]
    fn remote_urls_give_host_and_path() {
        let parse = |url: &str| parse_remote_url(url);
        let both = |h: &str, p: &str| Some((h.to_string(), p.to_string()));
        assert_eq!(parse("https://github.com/acme/shop.git"), both("github.com", "acme/shop"));
        assert_eq!(parse("https://user:pw@git.acme.nl:8443/group/sub/api/"), both("git.acme.nl", "group/sub/api"));
        assert_eq!(parse("git@github.com:acme/shop.git"), both("github.com", "acme/shop"));
        assert_eq!(parse("ssh://git@gitlab.acme.nl:2222/a/b.git"), both("gitlab.acme.nl", "a/b"));
        assert_eq!(parse("/Users/me/origin.git"), None);
        assert_eq!(parse("../origin"), None);
        assert_eq!(parse("https://github.com/"), None);
    }

    #[test]
    fn github_requests_are_read() {
        let out = r#"[
            {"number":7,"title":"Old","url":"u7","state":"CLOSED","isDraft":false,"reviewDecision":"","statusCheckRollup":[],"baseRefName":"main"},
            {"number":5,"title":"Done","url":"u5","state":"MERGED","isDraft":false,"reviewDecision":"APPROVED","statusCheckRollup":[],"baseRefName":"main"},
            {"number":9,"title":"Now","url":"u9","state":"OPEN","isDraft":true,"reviewDecision":"REVIEW_REQUIRED","baseRefName":"develop",
             "statusCheckRollup":[{"__typename":"CheckRun","status":"COMPLETED","conclusion":"SUCCESS"},{"__typename":"StatusContext","state":"PENDING"}]}
        ]"#;
        let prs = parse_github_list(out).unwrap();
        assert_eq!(prs[1].state, PrState::Merged);
        let pr = pick(prs.clone()).unwrap();
        assert_eq!((pr.number, pr.state, pr.checks, pr.review), (9, PrState::Draft, Checks::Pending, Some(Review::Required)));
        assert_eq!(pr.base, "develop");
        assert_eq!(pr.reference(), "#9");
        assert_eq!(pr.status_line(), "Draft · checks running · review required");
        // without an open one, the merged one
        assert_eq!(pick(prs[..2].to_vec()).unwrap().number, 5);
        assert_eq!(pick(prs[..1].to_vec()).unwrap().number, 7);
        assert_eq!(pick(Vec::new()), None);
        assert_eq!(prs[0].status_line(), "Closed");
    }

    #[test]
    fn github_checks_add_up() {
        let checks = |json: &str| github_checks(Some(&serde_json::from_str(json).unwrap()));
        assert_eq!(checks("[]"), Checks::None);
        assert_eq!(checks(r#"[{"status":"COMPLETED","conclusion":"SKIPPED"},{"status":"COMPLETED","conclusion":"SUCCESS"}]"#), Checks::Passing);
        assert_eq!(checks(r#"[{"status":"IN_PROGRESS","conclusion":""},{"status":"COMPLETED","conclusion":"SUCCESS"}]"#), Checks::Pending);
        assert_eq!(checks(r#"[{"status":"IN_PROGRESS"},{"state":"ERROR"}]"#), Checks::Failing);
        assert_eq!(checks(r#"[{"state":"SUCCESS"}]"#), Checks::Passing);
        assert_eq!(github_checks(None), Checks::None);
    }

    #[test]
    fn gitlab_requests_are_read() {
        let out = r#"[{"iid":3,"title":"Draft: Login","web_url":"w3","state":"opened","draft":true,"target_branch":"develop","detailed_merge_status":"not_approved"},
                      {"iid":2,"title":"x","web_url":"w2","state":"merged","draft":false,"target_branch":"develop"}]"#;
        let pr = pick(parse_gitlab_list(out).unwrap()).unwrap();
        assert_eq!((pr.number, pr.state, pr.review), (3, PrState::Draft, Some(Review::Required)));
        assert_eq!(pr.reference(), "!3");
        let detail: Value = serde_json::from_str(r#"{"head_pipeline":{"status":"failed"}}"#).unwrap();
        assert_eq!(gitlab_pipeline(&detail), Checks::Failing);
        let running: Value = serde_json::from_str(r#"{"head_pipeline":{"status":"running"}}"#).unwrap();
        assert_eq!(gitlab_pipeline(&running), Checks::Pending);
        assert_eq!(gitlab_pipeline(&Value::Null), Checks::None);
    }

    #[test]
    fn errors_keep_the_hosts_reason() {
        let out = r#"{"message":"Validation Failed","errors":[{"resource":"PullRequest","code":"custom","message":"A pull request already exists for acme:feature/x."}]}"#;
        assert_eq!(
            cli_error(Forge::GitHub, out, "gh: Validation Failed (HTTP 422)\n"),
            "gh: Validation Failed (HTTP 422): A pull request already exists for acme:feature/x."
        );
        let out = r#"{"message":["Another open merge request already exists for this source branch: !3"]}"#;
        assert_eq!(cli_error(Forge::GitHub, r#"{"message":"Head branch was modified."}"#, "gh: Head branch was modified. (HTTP 409)"), "gh: Head branch was modified. (HTTP 409)");
        assert_eq!(cli_error(Forge::GitLab, out, ""), "Another open merge request already exists for this source branch: !3");
        assert!(cli_error(Forge::GitHub, "", "To get started with GitHub CLI, please run:  gh auth login").contains("log in with `gh auth login`"));
        assert_eq!(cli_error(Forge::GitLab, "", ""), "glab failed.");
    }

    #[test]
    fn query_values_are_encoded() {
        assert_eq!(encode("feature/LOGIN-42"), "feature%2FLOGIN-42");
        assert_eq!(encode("group/sub api"), "group%2Fsub%20api");
    }

    #[test]
    fn the_default_text_names_the_issue() {
        let link = Some("https://acme.atlassian.net/browse/LOGIN-42");
        let (title, body) = default_text("LOGIN-42-form", Some("Login form"), link, &["Add the login form".into()]);
        assert_eq!(title, "LOGIN-42 Add the login form");
        assert_eq!(body, "https://acme.atlassian.net/browse/LOGIN-42");
        let (title, body) = default_text("LOGIN-42", None, None, &["LOGIN-42: a".into(), "b".into()]);
        assert_eq!(title, "LOGIN-42");
        assert_eq!(body, "- LOGIN-42: a\n- b");
        let (title, _) = default_text("LOGIN-42", None, None, &["LOGIN-42: one".into()]);
        assert_eq!(title, "LOGIN-42: one");
        assert_eq!(default_text("LOGIN-42", Some("Login form"), None, &["a".into(), "b".into()]).0, "LOGIN-42 Login form");
        assert_eq!(default_text("cleanup", None, None, &[]).0, "cleanup");
    }

    #[test]
    fn the_base_of_a_worktree_is_the_branch_of_its_clone() {
        use crate::test_support::{commit_all, git, init_repo, write};
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let clone = root.join("main").join("web");
        init_repo(&clone, "develop");
        write(&clone.join("a.txt"), "a\n");
        commit_all(&clone, "init");
        let ticket = root.join("T-1").join("web");
        git(&clone, &["worktree", "add", "-q", "-b", "feature/T-1", ticket.to_str().unwrap()]);
        // no config, no origin: the clone's branch, not the worktree's own
        assert_eq!(base_branch(&root, "T-1", "web", &ticket), "develop");
        assert_eq!(base_branch(&root, "main", "web", &clone), "develop");
        // the config wins
        std::fs::write(root.join(FILE_NAME), r#"{"repos":{"web":{"baseBranch":"release"}}}"#).unwrap();
        assert_eq!(base_branch(&root, "T-1", "web", &ticket), "release");
    }

    #[test]
    fn a_plan_counts_the_commits_on_the_branch() {
        use crate::test_support::{commit_all, git, init_repo, write};
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let repo = root.join("r");
        init_repo(&repo, "main");
        write(&repo.join("a.txt"), "a\n");
        commit_all(&repo, "init");
        git(&repo, &["switch", "-q", "-c", "feature/x"]);
        write(&repo.join("b.txt"), "b\n");
        commit_all(&repo, "first");
        write(&repo.join("c.txt"), "c\n");
        commit_all(&repo, "second");
        let plan = plan(&repo, "main");
        assert_eq!(plan.branch.as_deref(), Some("feature/x"));
        assert_eq!(plan.commits, ["first", "second"]);
        assert!(plan.needs_push);
        // no remote: no pull requests, and the dialog says why
        assert_eq!(plan.blocked().as_deref(), Some("This repo has no remote."));
        let none = PullPlan { remote: Ok(Remote { forge: Forge::GitHub, host: "h".into(), path: "a/b".into() }), commits: Vec::new(), ..plan.clone() };
        assert_eq!(none.blocked().as_deref(), Some("No commits that main does not have."));
        let ready = PullPlan { commits: vec!["x".into()], ..none.clone() };
        assert_eq!(ready.blocked(), None);
    }
}
