//! Creating and finishing tickets: git worktrees, copied files, links, `.workspace.json`.
//! Ported from the plugin's WorkspaceOps (createTicket, addWorktree, checkBeforeFinish,
//! finishTicket). Preparing `.idea` and undoing a workspace are not ported; creating a workspace (clone/adopt) is in `workspace_ops.rs`.
//!
//! Finishing deletes folders, so it is guarded several times over:
//! - `main`, the workspace root, and anything that is not a real folder directly inside a folder
//!   with a `.workspace.json` are refused ([`protection`]);
//! - worktrees are removed by `git worktree remove`, which refuses anything that is not a
//!   worktree, and without `force` also a worktree with changes;
//! - only real folders whose `.git` is a file count as worktrees: a symlink to `main/<repo>` or a
//!   clone inside the ticket folder is never cleaned or removed;
//! - the ticket folder itself is deleted only when nothing but IDE metadata is left in it, and
//!   never through a symlink ([`crate::copy::delete_recursively`]).
//!
//! What is on disk decides, not the `repos` list of the [`Ticket`] passed in (it may be stale).

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::config::{self, RepoConfig, WorkspaceConfig, DEFAULT_BRANCH_PATTERN, DEFAULT_COPY, FILE_NAME};
use crate::copy::{self, exists_no_follow};
use crate::fsutil::{exists_ignore_case, is_empty_dir, is_real_dir};
use crate::git::{self, RepoStatus};
use crate::links::{self, normalize, LinkScope};
use crate::model::{is_valid_name, is_valid_ticket_key, ticket_folder_name, RepoKind, Ticket, TicketRepo, Workspace, MAIN};

/// What to do with one repo when creating a ticket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoChoice {
    /// Repo name from the workspace config.
    pub repo: String,
    /// True: create a worktree on the ticket branch in `<ticket>/<repo>`. False: nothing is
    /// created on disk for this repo; the ticket then shows the clone in `main`
    /// ([`RepoKind::Attached`]). Leaving the repo out of the list does the same.
    pub worktree: bool,
    /// Branch to start from: a plain name (the local branch, else origin's) or a full ref
    /// (`refs/heads/develop`, `refs/remotes/origin/develop`). `None` uses the repo's configured
    /// base branch, else its default branch.
    pub base_branch: Option<String>,
}

/// Something that would be lost, or needs a decision, when a ticket is finished.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    /// Repo name; empty when the problem is about the ticket folder itself.
    pub repo: String,
    pub kind: ProblemKind,
    /// A sentence for the user, e.g. "3 changed files are not committed".
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ProblemKind {
    /// Modified, staged or untracked files.
    Uncommitted,
    /// Commits that are on no remote.
    Unpushed,
    /// Files in the ticket folder that belong to no repo.
    Leftover,
    /// Files git ignores (a `.env` edited in the ticket, a local database) that finishing deletes
    /// with the worktree. Only those that are not the same in `main`, so copies of `.env`,
    /// `vendor/` and `node_modules/` that were never changed are left out.
    Ignored,
    /// The check itself failed (git error).
    Error,
}

/// What [`finish_ticket`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FinishResult {
    /// True when the ticket folder is gone. False: the ticket is partly finished, see `kept`.
    pub removed: bool,
    /// Branches that were deleted because they were fully merged, as "repo: branch".
    pub deleted_branches: Vec<String>,
    /// Things that are still there, one sentence each: a worktree git would not remove, a
    /// branch that is not merged, the folder because it holds other files, a link or config
    /// entry that could not be removed. Can be non-empty when `removed` is true (for example
    /// "kept branch ... (not fully merged)").
    pub kept: Vec<String>,
    /// Everything that was done or not done, in order, one line each (the lines of `kept` are
    /// among them), e.g. "backend: worktree removed". For a details view.
    pub messages: Vec<String>,
}

// ---------------------------------------------------------------------------------------------
// Progress
// ---------------------------------------------------------------------------------------------

/// Receives progress lines; implementations forward them to a progress indicator or a log.
pub trait Log {
    /// What is being done now, e.g. "backend: creating worktree on feature/LOGIN-42".
    fn step(&mut self, text: &str);
    /// Something that went wrong without stopping the operation.
    fn warn(&mut self, text: &str);
}

/// A [`Log`] that drops everything.
pub struct NoLog;

impl Log for NoLog {
    fn step(&mut self, _text: &str) {}
    fn warn(&mut self, _text: &str) {}
}

/// A [`Log`] that keeps everything, in order.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CollectLog {
    pub steps: Vec<String>,
    pub warnings: Vec<String>,
}

impl Log for CollectLog {
    fn step(&mut self, text: &str) {
        self.steps.push(text.to_string());
    }
    fn warn(&mut self, text: &str) {
        self.warnings.push(text.to_string());
    }
}

/// A [`Log`] that hands every step to `report` the moment it happens and keeps the warnings for
/// the end. For an operation long enough that the user needs to see it is still going: `report`
/// runs on the thread doing the work, so it should only pass the line on (a channel), never wait.
pub struct ReportLog<'a> {
    report: &'a mut dyn FnMut(&str),
    pub warnings: Vec<String>,
}

impl<'a> ReportLog<'a> {
    pub fn new(report: &'a mut dyn FnMut(&str)) -> Self {
        ReportLog { report, warnings: Vec::new() }
    }
}

impl Log for ReportLog<'_> {
    fn step(&mut self, text: &str) {
        (self.report)(text);
    }
    fn warn(&mut self, text: &str) {
        self.warnings.push(text.to_string());
    }
}

// ---------------------------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------------------------

/// A workspace as it is on disk right now.
pub(crate) struct Ctx {
    /// Absolute and normalized.
    pub(crate) root: PathBuf,
    /// `main/` is itself the clone.
    pub(crate) single_repo: bool,
    pub(crate) cfg: WorkspaceConfig,
}

/// Where `repo` is checked out in folder `ticket` of the workspace at `root`; *instant*.
pub(crate) fn checkout_dir(root: &Path, single_repo: bool, ticket: &str, repo: &str) -> PathBuf {
    let dir = root.join(ticket);
    if single_repo { dir } else { dir.join(repo) }
}

impl Ctx {
    pub(crate) fn config_file(&self) -> PathBuf {
        self.root.join(FILE_NAME)
    }

    fn main_dir(&self) -> PathBuf {
        self.root.join(MAIN)
    }

    fn ticket_dir(&self, ticket: &str) -> PathBuf {
        self.root.join(ticket)
    }

    /// Where `repo` is checked out in a ticket (or main): `<ticket>/<repo>`, or the ticket folder itself.
    pub(crate) fn repo_dir(&self, ticket: &str, repo: &str) -> PathBuf {
        checkout_dir(&self.root, self.single_repo, ticket, repo)
    }

    /// The real clone of `repo`: `main/<repo>`, or `main/` in a single-repo workspace.
    pub(crate) fn main_repo_dir(&self, repo: &str) -> PathBuf {
        self.repo_dir(MAIN, repo)
    }

    /// Name of the repo of a single-repo workspace: its key in the config, else the workspace's name.
    pub(crate) fn single_repo_name(&self) -> String {
        self.cfg.repos.keys().next().cloned().unwrap_or_else(|| self.cfg.name.clone())
    }

    /// The config of `repo`; in a single-repo workspace the one repo's, whatever it is called.
    pub(crate) fn repo_config(&self, repo: &str) -> Option<&config::RepoConfig> {
        match self.cfg.repos.get(repo) {
            Some(rc) => Some(rc),
            None if self.single_repo => self.cfg.repos.iter().next().map(|(_, rc)| rc),
            None => None,
        }
    }

    /// The workspace Tandom keeps for the tickets of a plain folder (its `main` is a link to the
    /// folder): it gets no [links](links) next to it, nothing there looks for them.
    pub(crate) fn for_folder(&self) -> bool {
        fs::symlink_metadata(self.main_dir()).is_ok_and(|m| m.file_type().is_symlink())
    }

    pub(crate) fn link_scope(&self) -> LinkScope<'_> {
        LinkScope { root: &self.root, name: &self.cfg.name, single_repo: self.single_repo }
    }

    /// `path` relative to the workspace, for messages.
    fn rel(&self, path: &Path) -> String {
        path.strip_prefix(&self.root).unwrap_or(path).display().to_string()
    }
}

/// A real folder (not a link to one) whose `.git` is a file: a git worktree, never a clone.
pub(crate) fn is_worktree_dir(dir: &Path) -> bool {
    is_real_dir(dir) && fs::symlink_metadata(dir.join(".git")).map(|m| m.file_type().is_file()).unwrap_or(false)
}

// ---------------------------------------------------------------------------------------------
// Create
// ---------------------------------------------------------------------------------------------

/// Creates `<workspace>/<folder>/` with a worktree per chosen repo (`RepoChoice::worktree`), copies
/// the configured files from main, links the worktrees next to the workspace and saves the branch
/// in `.workspace.json`. Repos that fail are reported to `log`; the ticket is kept if at least one
/// worktree was created, otherwise the folder is removed again and an error returned.
///
/// A repo that is not chosen gets nothing on disk (same as the PhpStorm plugin): the ticket then
/// uses the clone in `main`.
pub fn create_ticket_logged(
    ws: &Workspace,
    key: &str,
    branch: &str,
    choices: &[RepoChoice],
    log: &mut dyn Log,
) -> Result<Ticket, String> {
    let folder = ticket_folder_name(key);
    if !is_valid_ticket_key(key) || !is_valid_name(&folder) || folder.eq_ignore_ascii_case(MAIN) {
        return Err(format!("Invalid worktree name: {key}"));
    }
    let branch = branch.trim();
    if branch.is_empty() {
        return Err("Branch name is empty".into());
    }
    if ws.folder {
        prepare_folder_tickets_root(ws)?;
    }
    let ctx = load_ctx(&ws.tickets_root)?;
    let dir = ctx.ticket_dir(&folder);
    if exists_no_follow(&dir) || exists_ignore_case(&ctx.root, &folder) {
        return Err(format!("{folder} already exists"));
    }
    let chosen: Vec<&RepoChoice> = choices.iter().filter(|c| c.worktree).collect();
    if chosen.is_empty() {
        return Err("Pick at least one repo".into());
    }

    fs::create_dir(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let mut failures = Vec::new();
    let mut created: Vec<String> = Vec::new();
    // The branch each repo started from, when it was picked: its pull request goes there.
    let mut bases: Vec<(String, String)> = Vec::new();
    for c in chosen {
        match add_worktree_in(&ctx, &folder, &c.repo, branch, c.base_branch.as_deref(), log) {
            Ok(()) => {
                created.push(c.repo.clone());
                if let Some(base) = c.base_branch.as_deref().and_then(base_name) {
                    bases.push((c.repo.clone(), base));
                }
            }
            Err(e) => {
                let line = format!("{}: {e}", c.repo);
                log.warn(&line);
                failures.push(line);
            }
        }
    }
    if created.is_empty() {
        // only what was made just now: the folder did not exist before
        copy::delete_quietly(&dir);
        return Err(format!("No worktree could be created.\n{}", failures.join("\n")));
    }
    let saved = config::update(&ctx.config_file(), |cfg| {
        cfg.set_ticket_branch(&folder, branch);
        cfg.set_ticket_bases(&folder, &bases);
        // together with the rest, so two worktrees made at once never get the same ports
        crate::isolate::reserve_ports(cfg, &ctx.root, &folder, &created);
        true
    });
    let ctx = match saved {
        Ok(cfg) => Ctx { cfg, ..ctx },
        Err(e) => {
            log.warn(&format!("Could not save the branch in {FILE_NAME}: {e}"));
            ctx
        }
    };
    crate::isolate::prepare(&ctx, &folder, &created, log);
    Ok(ticket_on_disk(&ctx, &folder))
}

/// The setup command of one repo of a new ticket, to run in its worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupRun {
    pub repo: String,
    /// The repo's worktree in the ticket.
    pub dir: PathBuf,
    /// Shell text as configured (`setup` in `.workspace.json`), trimmed; may be several lines.
    pub command: String,
}

/// What to run in `ticket`'s worktrees now that it was created: each repo with a worktree whose
/// config has a `setup` command, in the ticket's repo order. Repos shown from `main` get
/// nothing: their clone is set up already. Neither does a repo that was to get a database of its own
/// but still uses main's: its command (`migrate --seed`) would run on that one.
pub fn setup_runs(tickets_root: &Path, ticket: &Ticket) -> Vec<SetupRun> {
    let Ok(ctx) = load_ctx(tickets_root) else {
        return Vec::new();
    };
    ticket
        .repos
        .iter()
        .filter(|repo| repo.kind == RepoKind::Worktree)
        .filter_map(|repo| {
            let command = ctx.repo_config(&repo.name)?.setup.as_deref()?.trim();
            let safe = !crate::isolate::uses_mains_database_after_all(&ctx, &ticket.name, &repo.name);
            (safe && !command.is_empty()).then(|| SetupRun { repo: repo.name.clone(), dir: repo.dir.clone(), command: command.to_string() })
        })
        .collect()
}

/// The `setup` command of each repo of the workspace at `root`, as (repo, command) for the repos
/// in `repos`; an empty string when it has none.
pub fn setup_commands(root: &Path, repos: &[String]) -> Vec<(String, String)> {
    let ctx = load_ctx(root).ok();
    repos
        .iter()
        .map(|repo| {
            let command = ctx.as_ref().and_then(|ctx| ctx.repo_config(repo)).and_then(|rc| rc.setup.clone());
            (repo.clone(), command.unwrap_or_default().trim().to_string())
        })
        .collect()
}

/// Saves the `setup` command of each (repo, command); an empty one removes it. A repo without
/// an entry in `.workspace.json` gets one (with the default copy list, as it had before); the
/// one repo of a single-repo workspace uses the entry it is read from, whatever its name.
pub fn set_setup_commands(root: &Path, commands: &[(String, String)]) -> Result<(), String> {
    change_repos(root, commands, |rc, command| {
        let command = command.trim();
        rc.setup = (!command.is_empty()).then(|| command.to_string());
    })
}

/// What new worktrees of a repo get for themselves, as saved in `.workspace.json`; see `isolate.rs`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Isolation {
    /// As (setting, value with places to fill in).
    pub env: Vec<(String, String)>,
    pub database: Option<config::DatabaseConfig>,
    /// Empty: none.
    pub teardown: String,
}

/// The [`Isolation`] of each repo in `repos` of the workspace at `root`.
pub fn isolation(root: &Path, repos: &[String]) -> Vec<(String, Isolation)> {
    let ctx = load_ctx(root).ok();
    let of = |repo: &String| {
        let config = ctx.as_ref()?.repo_config(repo)?;
        Some(Isolation {
            env: config.env.iter().map(|(key, value)| (key.clone(), value.clone())).collect(),
            database: config.database.clone(),
            teardown: config.teardown.clone().unwrap_or_default(),
        })
    };
    repos.iter().map(|repo| (repo.clone(), of(repo).unwrap_or_default())).collect()
}

/// Saves the [`Isolation`] of repos. Refuses, and then saves none, when a setting or name can not be.
pub fn set_isolation(root: &Path, changes: &[(String, Isolation)], repos: &[String]) -> Result<(), String> {
    for (_, isolation) in changes {
        for (key, value) in &isolation.env {
            crate::isolate::check_setting(key, value, repos)?;
        }
        if let Some(name) = isolation.database.as_ref().and_then(|database| database.name.as_deref()) {
            crate::isolate::check_database_name(name)?;
        }
    }
    change_repos(root, changes, |rc, isolation| {
        rc.env = Default::default();
        for (key, value) in &isolation.env {
            rc.env.insert(key.clone(), value.clone());
        }
        rc.database = isolation.database.clone();
        let command = isolation.teardown.trim();
        rc.teardown = (!command.is_empty()).then(|| command.to_string());
    })
}

/// The `check` command of repo `repo` of the workspace at `root`; `None` when none is saved.
pub fn check_command(root: &Path, repo: &str) -> Option<String> {
    let ctx = load_ctx(root).ok()?;
    ctx.repo_config(repo)?.check.as_deref().map(str::trim).filter(|command| !command.is_empty()).map(str::to_string)
}

/// Saves the `check` command of `repo`, as [`set_setup_commands`] does its own; empty removes it.
pub fn set_check_command(root: &Path, repo: &str, command: &str) -> Result<(), String> {
    change_repos(root, &[(repo.to_string(), command.trim().to_string())], |rc, command| {
        rc.check = (!command.is_empty()).then(|| command.to_string());
    })
}

/// What a new worktree of each repo in `repos` gets copied from `main` (`copy` in
/// `.workspace.json`), as (repo, entries); the default list for a repo without an entry.
pub fn copy_lists(root: &Path, repos: &[String]) -> Vec<(String, Vec<String>)> {
    let ctx = load_ctx(root).ok();
    repos
        .iter()
        .map(|repo| {
            let list = ctx.as_ref().and_then(|ctx| ctx.repo_config(repo)).map(|rc| rc.copy.clone());
            (repo.clone(), list.unwrap_or_else(|| DEFAULT_COPY.iter().map(|s| s.to_string()).collect()))
        })
        .collect()
}

/// Saves what new worktrees get copied, as (repo, entries); no entries: nothing is copied.
/// Refuses an entry that leads out of the repo, and then saves none.
pub fn set_copy_lists(root: &Path, lists: &[(String, Vec<String>)]) -> Result<(), String> {
    for entry in lists.iter().flat_map(|(_, list)| list) {
        check_copy_entry(entry)?;
    }
    change_repos(root, lists, |rc, list| rc.copy = list.clone())
}

/// Why `entry` can not be in a copy list; creating a worktree would skip it without a word.
pub fn check_copy_entry(entry: &str) -> Result<(), String> {
    if is_safe_copy_entry(entry) {
        return Ok(());
    }
    Err(format!("{entry} can not be copied: give a file or folder inside the repo, such as .env or storage/app."))
}

/// Changes the entry of each (repo, value) in `.workspace.json`, which is written only when one
/// is different afterwards; see [`set_setup_commands`] for which entry that is.
fn change_repos<T>(root: &Path, changes: &[(String, T)], change: impl Fn(&mut RepoConfig, &T)) -> Result<(), String> {
    let single_repo = load_ctx(root)?.single_repo;
    crate::config::update(&root.join(FILE_NAME), |cfg| {
        let mut changed = false;
        for (repo, value) in changes {
            let key = match cfg.repos.keys().next() {
                _ if cfg.repos.get(repo).is_some() => repo.clone(),
                Some(first) if single_repo => first.clone(),
                _ if is_valid_name(repo) => repo.clone(),
                _ => continue,
            };
            let had = cfg.repos.get(&key).cloned().unwrap_or_default();
            let mut now = had.clone();
            change(&mut now, value);
            if now != had {
                *cfg.repos.entry(key) = now;
                changed = true;
            }
        }
        changed
    })
    .map(|_| ())
}

/// The branch a new worktree gets (`branchPattern`), `{ticket}` standing for its name; the
/// default when the file can not be read.
pub fn branch_pattern(root: &Path) -> String {
    WorkspaceConfig::load(&root.join(FILE_NAME)).map_or_else(|_| DEFAULT_BRANCH_PATTERN.to_string(), |cfg| cfg.branch_pattern)
}

/// Saves the [`branch_pattern`]; empty goes back to the default.
pub fn set_branch_pattern(root: &Path, pattern: &str) -> Result<(), String> {
    let pattern = pattern.trim();
    let pattern = if pattern.is_empty() { DEFAULT_BRANCH_PATTERN } else { pattern };
    check_branch_pattern(pattern)?;
    let example = pattern.replace("{ticket}", "LOGIN-42");
    if check_branch_name(root, &example).is_err() {
        return Err(format!("Git does not allow a branch called {example}."));
    }
    crate::config::update(&root.join(FILE_NAME), |cfg| {
        let changed = cfg.branch_pattern != pattern;
        cfg.branch_pattern = pattern.to_string();
        changed
    })
    .map(|_| ())
}

/// Whether `pattern` gives each worktree a branch of its own; *instant*.
pub fn check_branch_pattern(pattern: &str) -> Result<(), String> {
    if pattern.contains("{ticket}") {
        return Ok(());
    }
    Err("The branch name needs {ticket} in it, or every worktree would get the same branch.".into())
}

/// Makes the workspace that holds the tickets of plain folder `ws` ([`Workspace::tickets_root`])
/// when it is not there yet: a `.workspace.json` named after the folder and a `main` that is a
/// link to it. Refuses when there is no such place (the folder is no checkout) or its `main`
/// leads somewhere else.
pub(crate) fn prepare_folder_tickets_root(ws: &Workspace) -> Result<(), String> {
    if !ws.has_tickets() {
        return Err(format!("{} is not a git checkout, so it can't have worktrees", ws.root.display()));
    }
    let root = &ws.tickets_root;
    let main = root.join(MAIN);
    fs::create_dir_all(root).map_err(|e| format!("Could not create {}: {e}", root.display()))?;
    if !exists_no_follow(&main) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(&ws.root, &main).map_err(|e| format!("Could not create {}: {e}", main.display()))?;
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&ws.root, &main).map_err(|e| format!("Could not create {}: {e}", main.display()))?;
    }
    match (fs::canonicalize(&main), fs::canonicalize(&ws.root)) {
        (Ok(a), Ok(b)) if a == b => {}
        _ => return Err(format!("{} does not lead to {}", main.display(), ws.root.display())),
    }
    let file = root.join(FILE_NAME);
    if !file.is_file() {
        let cfg = serde_json::json!({ "name": ws.name });
        fs::write(&file, format!("{cfg:#}\n")).map_err(|e| format!("Could not write {}: {e}", file.display()))?;
    }
    Ok(())
}

/// Loads the workspace at `root` as it is on disk now. Whether it is a single-repo workspace is
/// read from disk too (`main/` is a checkout), not taken from a possibly stale [`Workspace`]:
/// a wrong flag would point at the wrong folders.
pub(crate) fn load_ctx(root: &Path) -> Result<Ctx, String> {
    let root = normalize(root);
    if !root.is_dir() {
        return Err(format!("{} is not a folder", root.display()));
    }
    let cfg = WorkspaceConfig::load(&root.join(FILE_NAME))?;
    let single_repo = git::is_git_dir(&root.join(MAIN));
    Ok(Ctx { root, single_repo, cfg })
}

/// Adds a worktree for `repo` to ticket folder `ticket`.
///
/// `base_branch` is a full ref (`refs/heads/develop`, `refs/remotes/origin/develop`), a plain name
/// (the local branch first, then origin's), or `None` for the repo's configured or default branch.
fn add_worktree_in(
    ctx: &Ctx,
    ticket: &str,
    repo: &str,
    branch: &str,
    base_branch: Option<&str>,
    log: &mut dyn Log,
) -> Result<(), String> {
    // the name becomes a folder: never "../x" or "a/b"
    if !is_valid_name(repo) {
        return Err(format!("Invalid repo name: {repo}"));
    }
    let main_repo = ctx.main_repo_dir(repo);
    if !git::is_git_dir(&main_repo) {
        return Err(format!("{} is not a git checkout", ctx.rel(&main_repo)));
    }
    let ticket_dir = ctx.ticket_dir(ticket);
    let target = ctx.repo_dir(ticket, repo);
    // a single-repo ticket is the worktree itself: its folder exists, but must still be empty
    let empty_ticket_dir = target == ticket_dir && is_empty_dir(&target);
    if exists_no_follow(&target) && !empty_ticket_dir {
        return Err(format!("{} already exists", ctx.rel(&target)));
    }

    let given = base_branch.map(str::trim).filter(|b| !b.is_empty());
    let base = match given {
        Some(b) => b.to_string(),
        None => configured_base(ctx.repo_config(repo), &main_repo),
    };
    let remotes = git::remotes(&main_repo);
    let Base { name: base, remote: base_remote, explicit } = Base::parse(&base, &remotes)?;
    check_branch_name(&main_repo, branch)?;
    check_branch_name(&main_repo, &base)?;

    let has_origin = remotes.iter().any(|r| r == "origin");
    // always fetch the base, also for a local pick (that one is still used as it is)
    let fetch_from = base_remote.clone().or_else(|| has_origin.then(|| "origin".to_string()));
    if let Some(remote) = &fetch_from {
        log.step(&format!("{repo}: fetching {remote}/{base}"));
        let fetch = git::run_timeout(&main_repo, git::FETCH_TIMEOUT, &["fetch", remote, &base]);
        if !fetch.ok() && (base_remote.is_some() || !git::ref_exists(&main_repo, &format!("refs/heads/{base}"))) {
            log.warn(&format!("{repo}: fetch failed, using the local state ({})", fetch.message()));
        }
    }
    if has_origin {
        // the ticket branch may already exist on the remote (pushed by a colleague); fails quietly when it doesn't
        // Its own step: this is a second fetch, and without one the last line stands still for
        // as long as it takes, which reads as a hang.
        log.step(&format!("{repo}: looking for {branch} on origin"));
        let refspec = format!("+refs/heads/{branch}:refs/remotes/origin/{branch}");
        git::run_timeout(&main_repo, git::FETCH_TIMEOUT, &["fetch", "origin", &refspec]);
    }

    log.step(&format!("{repo}: creating worktree on {branch}"));
    let target_arg = target.to_string_lossy().into_owned();
    let add = if git::ref_exists(&main_repo, &format!("refs/heads/{branch}")) {
        git::run_timeout(&main_repo, git::CLONE_TIMEOUT, &["worktree", "add", &target_arg, branch])
    } else if git::ref_exists(&main_repo, &format!("refs/remotes/origin/{branch}")) {
        let upstream = format!("origin/{branch}");
        git::run_timeout(
            &main_repo,
            git::CLONE_TIMEOUT,
            &["worktree", "add", "--track", "-b", branch, &target_arg, &upstream],
        )
    } else {
        let start = match start_point(&main_repo, &base, base_remote.as_deref(), explicit)? {
            Some(start) => start,
            None => {
                log.warn(&format!(
                    "{repo}: base branch '{base}' not found, branching from {}'s HEAD",
                    ctx.rel(&main_repo)
                ));
                "HEAD".to_string()
            }
        };
        git::run_timeout(
            &main_repo,
            git::CLONE_TIMEOUT,
            &["worktree", "add", "--no-track", "-b", branch, &target_arg, &start],
        )
    };
    if !add.ok() {
        // a half-made worktree (timeout, killed checkout) would block a retry with "already registered"
        git::run(&main_repo, &["worktree", "prune"]);
        return Err(format!("git worktree add failed: {}", add.message()));
    }

    let default_copy: Vec<String>;
    let copy_list: &[String] = match ctx.repo_config(repo) {
        Some(rc) => &rc.copy,
        None => {
            default_copy = DEFAULT_COPY.iter().map(|s| s.to_string()).collect();
            &default_copy
        }
    };
    for entry in copy_list {
        if !is_safe_copy_entry(entry) {
            continue;
        }
        let src = main_repo.join(entry);
        // follows links, like the plugin: a link whose target is gone is not copied
        if !src.exists() {
            continue;
        }
        log.step(&format!("{repo}: copying {entry}"));
        if let Err(e) = copy::copy(&src, &target.join(entry)) {
            log.warn(&format!("{repo}: could not copy {entry} ({e})"));
        }
    }
    if !ctx.for_folder() {
        links::create(&ctx.link_scope(), ticket, repo, &mut |w| log.warn(&w));
    }
    Ok(())
}

/// *blocking*. Makes the links of every worktree and main clone of `workspaces`, or removes them,
/// as [`links::enabled`] says now: the switch in Settings was changed. One call at a time, so
/// after a quick on and off the last one leaves them as the switch is.
pub fn apply_links(workspaces: &[Workspace]) {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    for ws in workspaces.iter().filter(|ws| !ws.folder) {
        change_links(ws, links::enabled());
    }
}

fn change_links(ws: &Workspace, on: bool) {
    let scope = LinkScope { root: &ws.root, name: &ws.name, single_repo: ws.single_repo };
    for ticket in &ws.tickets {
        // a repo a ticket has no worktree of is main's, which has its own link
        for repo in ticket.repos.iter().filter(|r| matches!(r.kind, RepoKind::Clone | RepoKind::Worktree)) {
            if on {
                links::create(&scope, &ticket.name, &repo.name, &mut |w| crate::log::error(&w));
            } else if let Err(e) = links::remove(&scope, &ticket.name, &repo.name) {
                crate::log::error(&e);
            }
        }
    }
}

/// A copy entry must stay inside the repo: no "..", no absolute path, no drive prefix.
fn is_safe_copy_entry(entry: &str) -> bool {
    use std::path::Component;
    let path = Path::new(entry);
    !entry.trim().is_empty()
        && !entry.contains("..")
        && !path.is_absolute()
        && !entry.starts_with(['/', '\\'])
        && path.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

/// The branch name of a picked base: `develop` for `develop`, `refs/heads/develop` and
/// `refs/remotes/origin/develop`.
fn base_name(base: &str) -> Option<String> {
    let base = base.trim();
    let name = match base.strip_prefix("refs/remotes/") {
        Some(rest) => rest.split_once('/').map(|(_, name)| name)?,
        None => base.strip_prefix("refs/heads/").unwrap_or(base),
    };
    (!name.is_empty()).then(|| name.to_string())
}

/// The branch to start from, taken apart.
pub(crate) struct Base {
    pub(crate) name: String,
    /// Picked from this remote (`refs/remotes/<remote>/<name>`).
    pub(crate) remote: Option<String>,
    /// Given as a full ref: it must exist.
    pub(crate) explicit: bool,
}

impl Base {
    /// `base` as in [`RepoChoice::base_branch`], `remotes` being those of the repo.
    pub(crate) fn parse(base: &str, remotes: &[String]) -> Result<Base, String> {
        if let Some(name) = base.strip_prefix("refs/heads/") {
            return Ok(Base { name: name.to_string(), remote: None, explicit: true });
        }
        let Some(rest) = base.strip_prefix("refs/remotes/") else {
            return Ok(Base { name: base.to_string(), remote: None, explicit: false });
        };
        match rest.split_once('/') {
            Some((remote, name)) if remotes.iter().any(|r| r == remote) => {
                Ok(Base { name: name.to_string(), remote: Some(remote.to_string()), explicit: true })
            }
            _ => Err(format!("Unknown remote in {base}")),
        }
    }
}

/// The base branch of a repo with config `config`, when none is picked.
pub(crate) fn configured_base(config: Option<&RepoConfig>, main_repo: &Path) -> String {
    match config.and_then(|rc| rc.base_branch.as_deref()).map(str::trim) {
        Some(base) if !base.is_empty() => base.to_string(),
        _ => git::default_branch(main_repo),
    }
}

/// Rejects names git wouldn't accept as a branch, including ones starting with '-' (read as an option).
pub(crate) fn check_branch_name(repo: &Path, name: &str) -> Result<(), String> {
    if name.is_empty() || name.starts_with('-') || !git::run(repo, &["check-ref-format", "--branch", name]).ok() {
        return Err(format!("Invalid branch name: {name}"));
    }
    Ok(())
}

/// The ref to branch from. A picked branch must exist; a plain name is the local branch, else
/// origin's, else `None` (the caller falls back to HEAD).
pub(crate) fn start_point(repo: &Path, base: &str, remote: Option<&str>, explicit: bool) -> Result<Option<String>, String> {
    if let Some(remote) = remote {
        let full = format!("refs/remotes/{remote}/{base}");
        if git::ref_exists(repo, &full) {
            return Ok(Some(full));
        }
        return Err(format!("Branch {remote}/{base} not found"));
    }
    let local = format!("refs/heads/{base}");
    if git::ref_exists(repo, &local) {
        return Ok(Some(local));
    }
    if explicit {
        return Err(format!("Branch {base} not found"));
    }
    let origin = format!("refs/remotes/origin/{base}");
    if git::ref_exists(repo, &origin) {
        return Ok(Some(origin));
    }
    Ok(None)
}

/// The ticket as it is on disk: every repo of the workspace as seen from this ticket.
fn ticket_on_disk(ctx: &Ctx, folder: &str) -> Ticket {
    let dir = ctx.ticket_dir(folder);
    let repos = if ctx.single_repo {
        let kind = if is_worktree_dir(&dir) { RepoKind::Worktree } else { RepoKind::Missing };
        vec![TicketRepo { name: ctx.single_repo_name(), dir: dir.clone(), kind }]
    } else {
        let mut names: Vec<String> = ctx.cfg.repos.keys().cloned().collect();
        for (name, _) in worktrees_in(ctx, &dir) {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        names
            .into_iter()
            .map(|name| {
                let own = dir.join(&name);
                let main = ctx.main_dir().join(&name);
                if is_worktree_dir(&own) {
                    TicketRepo { name, dir: own, kind: RepoKind::Worktree }
                } else if git::is_git_dir(&main) {
                    // not branched for this ticket: the clone in main is used
                    TicketRepo { name, dir: main, kind: RepoKind::Attached }
                } else {
                    TicketRepo { name, dir: own, kind: RepoKind::Missing }
                }
            })
            .collect()
    };
    Ticket { name: folder.to_string(), dir, is_main: false, repos }
}

/// The worktrees of the ticket folder `dir`, as (repo name, folder): repos from the config first,
/// in config order, then the others by name.
fn worktrees_in(ctx: &Ctx, dir: &Path) -> Vec<(String, PathBuf)> {
    if ctx.single_repo {
        return if is_worktree_dir(dir) { vec![(ctx.single_repo_name(), dir.to_path_buf())] } else { Vec::new() };
    }
    let mut found: Vec<String> = match fs::read_dir(dir) {
        Ok(entries) => entries
            .flatten()
            .filter(|e| is_worktree_dir(&e.path()))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(_) => Vec::new(),
    };
    found.sort();
    let mut names: Vec<String> = ctx.cfg.repos.keys().filter(|k| found.contains(k)).cloned().collect();
    for name in found {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.into_iter().map(|name| (name.clone(), dir.join(name))).collect()
}

// ---------------------------------------------------------------------------------------------
// Finish
// ---------------------------------------------------------------------------------------------

/// Why the folder `dir` of ticket `name` must never be finished, or `None` when it may be:
/// refused are `main` (in any letter case), the workspace root, anything outside it, anything that
/// is not directly inside it, a link, a folder that is the same as `main/`, and a folder that is
/// itself a workspace.
pub fn protection(ws_root: &Path, name: &str, dir: &Path) -> Option<String> {
    let root = normalize(ws_root);
    let dir = normalize(dir);
    let main = root.join(MAIN);
    if name.eq_ignore_ascii_case(MAIN) {
        return Some("The main checkout can't be finished".into());
    }
    if dir == root {
        return Some("The workspace folder itself can't be finished".into());
    }
    if !dir.starts_with(&root) {
        return Some(format!("{} is outside the workspace", dir.display()));
    }
    if dir.parent() != Some(root.as_path()) {
        return Some(format!("{} is not a worktree folder of the workspace", dir.display()));
    }
    let folder = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if folder.eq_ignore_ascii_case(MAIN) || dir == main {
        return Some("The main checkout can't be finished".into());
    }
    if folder != name || !is_valid_name(name) {
        return Some(format!("{} is not the folder of worktree {name}", dir.display()));
    }
    if !root.join(FILE_NAME).is_file() {
        return Some(format!("{} is not a workspace", root.display()));
    }
    match fs::symlink_metadata(&dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Some(format!("{} is a link, not a worktree folder", dir.display()));
        }
        Ok(meta) if !meta.is_dir() => return Some(format!("{} is not a folder", dir.display())),
        Ok(_) => {}
        // nothing there: nothing can be deleted either
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Some(format!("Could not read {}: {e}", dir.display())),
    }
    if exists_no_follow(&dir) && exists_no_follow(&main) {
        // the same folder under another name (letter case on macOS, a hard link)
        match (fs::canonicalize(&dir), fs::canonicalize(&main)) {
            (Ok(a), Ok(b)) if a != b && !a.starts_with(&b) && !b.starts_with(&a) => {}
            _ => return Some("The main checkout can't be finished".into()),
        }
    }
    if exists_no_follow(&dir.join(FILE_NAME)) {
        return Some(format!("{} is a workspace, not a worktree folder", dir.display()));
    }
    None
}

/// The workspace a ticket is in (its folder's parent), after checking that it may be finished.
fn finish_ctx(ticket: &Ticket) -> Result<(Ctx, PathBuf), String> {
    if ticket.is_main {
        return Err("The main checkout can't be finished".into());
    }
    let dir = normalize(&ticket.dir);
    let Some(root) = dir.parent().map(Path::to_path_buf) else {
        return Err(format!("{} is not a worktree folder of a workspace", dir.display()));
    };
    if let Some(reason) = protection(&root, &ticket.name, &dir) {
        return Err(reason);
    }
    let ctx = load_ctx(&root)?;
    Ok((ctx, dir))
}

/// Why the commits of worktree `wt` would be lost with it, or `None` when they are safe: its HEAD
/// is detached and has commits that no branch, tag or remote has. Nothing in the clone in `main`
/// keeps those once the worktree is gone.
pub(crate) fn orphan_commits(wt: &Path, st: &RepoStatus) -> Option<String> {
    if let Some(e) = &st.error {
        return Some(format!("could not check for commits on no branch (git error: {e})"));
    }
    if st.branch.as_deref() != Some("(detached)") {
        return None;
    }
    let count = git::run(wt, &["rev-list", "--count", "HEAD", "--not", "--branches", "--remotes", "--tags"]);
    if !count.ok() {
        return Some(format!("could not check the commits of the detached HEAD ({})", count.message()));
    }
    match count.out().parse::<u32>() {
        Ok(0) => None,
        Ok(n) => Some(format!("{n} commit(s) are on no branch (detached HEAD) and would be lost; create a branch for them first")),
        Err(_) => Some("could not check the commits of the detached HEAD".into()),
    }
}

/// True when `dir/.idea/shelf` holds something: changes shelved in PhpStorm. They are work that
/// git does not know about, unlike the rest of `.idea`.
pub(crate) fn has_shelf(dir: &Path) -> bool {
    let shelf = dir.join(".idea").join("shelf");
    is_real_dir(&shelf) && !is_empty_dir(&shelf)
}

pub(crate) const SHELF_MESSAGE: &str = "shelved changes in .idea/shelf";

/// Entries of the ticket folder that are neither worktrees nor IDE metadata, sorted. An `.idea`
/// with shelved changes is listed as `.idea/shelf`.
pub fn leftovers(ticket_dir: &Path, worktree_names: &[String]) -> Vec<String> {
    if !is_real_dir(ticket_dir) {
        return Vec::new();
    }
    let entries = match fs::read_dir(ticket_dir) {
        Ok(entries) => entries,
        Err(_) => return vec!["(unreadable)".into()],
    };
    let mut out = Vec::new();
    for entry in entries {
        match entry {
            Ok(e) => {
                let name = e.file_name().to_string_lossy().into_owned();
                if name == ".idea" && has_shelf(ticket_dir) {
                    out.push(".idea/shelf".into());
                } else if name != ".idea" && name != ".DS_Store" && !worktree_names.contains(&name) {
                    out.push(name);
                }
            }
            Err(_) => out.push("(unreadable)".into()),
        }
    }
    out.sort();
    out
}

/// What finishing `ticket` would lose, per worktree: a git error, uncommitted changes, commits
/// that exist on no remote. Plus, for the folder (`repo` empty): "has no worktrees", and files in
/// a multi-repo ticket folder that belong to no worktree (the folder is then kept).
/// `main` gives an empty list; it can't be finished.
pub fn check_before_finish(ticket: &Ticket) -> Vec<Problem> {
    if ticket.is_main || ticket.name.eq_ignore_ascii_case(MAIN) {
        return Vec::new();
    }
    let (ctx, dir) = match finish_ctx(ticket) {
        Ok(found) => found,
        Err(e) => return vec![Problem { repo: String::new(), kind: ProblemKind::Error, message: e }],
    };
    let mut problems = Vec::new();
    let worktrees = worktrees_in(&ctx, &dir);
    if worktrees.is_empty() {
        problems.push(Problem { repo: String::new(), kind: ProblemKind::Error, message: "has no worktrees".into() });
    }
    let repos: Vec<String> = worktrees.iter().map(|(name, _)| name.clone()).collect();
    let read = |(name, wt): &(String, PathBuf)| {
        let as_made = |file: &str| crate::isolate::is_unchanged(&ctx, &ticket.name, &repos, name, file);
        worktree_problems(name, wt, &ctx.main_repo_dir(name), &as_made)
    };
    for found in crate::parallel::map(&worktrees, read) {
        problems.extend(found);
    }
    // a single-repo ticket folder is the worktree: everything in it is the repo's
    if !ctx.single_repo {
        let names: Vec<String> = worktrees.iter().map(|(n, _)| n.clone()).collect();
        let other = leftovers(&dir, &names);
        if !other.is_empty() {
            problems.push(Problem {
                repo: String::new(),
                kind: ProblemKind::Leftover,
                message: format!("also contains {} (the folder will be kept)", other.join(", ")),
            });
        }
    }
    problems
}

/// What would be lost, or is worth knowing, when worktree `wt` of repo `name` is removed.
/// `main_repo` is the clone it belongs to; `as_made` tells whether an ignored file that differs from
/// main's is still as Tandom made it.
pub(crate) fn worktree_problems(name: &str, wt: &Path, main_repo: &Path, as_made: &dyn Fn(&str) -> bool) -> Vec<Problem> {
    let problem = |kind: ProblemKind, message: String| Problem { repo: name.to_string(), kind, message };
    let st = RepoStatus::read(wt);
    if let Some(e) = &st.error {
        return vec![problem(ProblemKind::Error, format!("git error: {e}"))];
    }
    let mut problems = Vec::new();
    if let Some(message) = orphan_commits(wt, &st) {
        problems.push(problem(ProblemKind::Error, message));
    }
    if st.changed > 0 {
        problems.push(problem(ProblemKind::Uncommitted, not_committed(st.changed)));
    }
    if has_shelf(wt) {
        problems.push(problem(ProblemKind::Uncommitted, SHELF_MESSAGE.into()));
    }
    if st.unpushed > 0 {
        problems.push(problem(ProblemKind::Unpushed, format!("{} commit(s) not pushed to any remote", st.unpushed)));
    }
    match ignored_local_files(wt, main_repo).map(|files| files.into_iter().filter(|file| !as_made(file)).collect::<Vec<_>>()) {
        Ok(ignored) if ignored.is_empty() => {}
        Ok(ignored) => problems.push(problem(ProblemKind::Ignored, format!("ignored by git, will be deleted: {}", name_list(&ignored, 5)))),
        Err(e) => problems.push(problem(ProblemKind::Ignored, format!("could not check for files that git ignores ({e}); they will be deleted"))),
    }
    problems
}

/// Files and folders in worktree `wt` that git ignores and that are not the same in `main_repo`
/// (the clone the ticket's copies came from): a file that differs or is not there, a folder
/// that is not there or has files (uploads, a database) that main's does not. Sorted, relative
/// to `wt`, folders with a trailing `/`.
fn ignored_local_files(wt: &Path, main_repo: &Path) -> Result<Vec<String>, String> {
    let listed = git::run(wt, &["ls-files", "-z", "--others", "--ignored", "--exclude-standard", "--directory"]);
    if !listed.ok() {
        return Err(listed.message());
    }
    let mut found: Vec<String> = listed
        .stdout
        .split('\0')
        .filter(|entry| !entry.is_empty())
        .filter(|entry| {
            let (here, there) = (wt.join(entry), main_repo.join(entry));
            if entry.ends_with('/') {
                !there.is_dir() || (!is_generated(entry) && has_files_of_its_own(&here, &there, &mut MAX_COMPARED.clone()))
            } else {
                // a file that is the same in main loses nothing; a link is never followed
                // sizes first, so a big database is only read when it may be the same
                let same_size = matches!((fs::metadata(&here), fs::metadata(&there)), (Ok(a), Ok(b)) if a.len() == b.len());
                !(exists_no_follow(&there) && same_size && fs::read(&here).ok().is_some_and(|bytes| fs::read(&there).ok() == Some(bytes)))
            }
        })
        // the IDE's own files (PhpStorm makes `.idea/` in every worktree; its shelf is checked
        // on its own) and Finder's
        .filter(|entry| *entry != ".idea/" && !entry.rsplit('/').find(|part| !part.is_empty()).is_some_and(|name| name == ".DS_Store"))
        .map(str::to_string)
        .collect();
    found.sort();
    Ok(found)
}

/// Folders a tool fills and can fill again: they differ all the time without anything to lose.
const GENERATED_DIRS: &[&str] = &[
    "node_modules", "vendor", "target", "dist", "build", "out", "coverage", "cache", "tmp", "logs", "__pycache__", ".idea", ".next", ".nuxt",
    ".output", ".cache", ".turbo", ".vite", ".gradle", ".venv", "venv", ".pytest_cache", ".phpunit.cache",
];

/// Entries of one ignored folder that are looked at for [`has_files_of_its_own`].
const MAX_COMPARED: usize = 20_000;

fn is_generated(entry: &str) -> bool {
    entry.trim_end_matches('/').rsplit('/').next().is_some_and(|name| GENERATED_DIRS.contains(&name))
}

/// Whether folder `here` has a file that folder `there` has not, by name. `left` counts down the
/// entries that may still be looked at; at zero the answer is no.
fn has_files_of_its_own(here: &Path, there: &Path, left: &mut usize) -> bool {
    for entry in fs::read_dir(here).into_iter().flatten().flatten() {
        if *left == 0 {
            return false;
        }
        *left -= 1;
        let name = entry.file_name();
        let name_text = name.to_string_lossy();
        if name_text == ".DS_Store" || is_generated(&name_text) {
            continue;
        }
        let other = there.join(&name);
        let differs = if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            has_files_of_its_own(&entry.path(), &other, left)
        } else {
            !exists_no_follow(&other)
        };
        if differs {
            return true;
        }
    }
    false
}

/// "a, b, c and 4 more".
fn name_list(names: &[String], show: usize) -> String {
    if names.len() <= show {
        return names.join(", ");
    }
    format!("{} and {} more", names[..show].join(", "), names.len() - show)
}

/// Everything [`finish_ticket_logged`] did and did not do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FinishReport {
    /// True when the ticket folder is gone.
    pub removed: bool,
    /// True when nothing at all was removed because a worktree has uncommitted or shelved changes
    /// (or its state could not be read) and `force` was off, or because a worktree has commits on
    /// no branch (also with `force`). `messages` says which.
    pub refused: bool,
    /// One line per thing done or not done, in order, e.g. "backend: worktree removed".
    pub messages: Vec<String>,
    /// Branches deleted because they were fully merged, as "repo: branch".
    pub deleted_branches: Vec<String>,
    /// The lines of `messages` about things that are still there: a worktree that could not be
    /// removed, a branch that is not merged, a folder with leftover files, a link or config entry
    /// that could not be removed.
    pub kept: Vec<String>,
}

impl FinishReport {
    fn done(&mut self, text: String) {
        self.messages.push(text);
    }
    fn keep(&mut self, text: String) {
        self.messages.push(text.clone());
        self.kept.push(text);
    }
}

/// Removes the ticket's worktrees and folder. This is what [`crate::api::finish_ticket`] runs.
///
/// `Err`: the ticket is protected (see [`protection`]), or `force` is off and a worktree has
/// uncommitted changes, or a worktree has commits on a detached HEAD that are on no branch (also
/// with `force`); in all cases nothing was removed. `Ok` with `removed` false: something
/// could not be removed or was kept on purpose; `kept` says what. Commits that are not pushed do
/// not stop a finish: they stay on their branch in the clone in `main`.
///
/// `drop_databases`: also drop the databases that were made for the worktree.
pub fn finish_ticket(ticket: &Ticket, force: bool, delete_merged: bool, drop_databases: bool) -> Result<FinishResult, String> {
    let report = finish_ticket_logged(ticket, force, delete_merged, drop_databases, &mut NoLog)?;
    if report.refused {
        return Err(format!("Nothing was removed. Commit or discard these changes first:\n{}", report.messages.join("\n")));
    }
    Ok(FinishResult {
        removed: report.removed,
        deleted_branches: report.deleted_branches,
        kept: report.kept,
        messages: report.messages,
    })
}

/// Removes the ticket's worktrees (`git worktree remove`), their links, and then its folder.
/// With `force`, uncommitted work in the worktrees is discarded. With `delete_merged`,
/// `git branch -d` is tried on each worktree's branch (it only succeeds for merged branches).
/// A repo's `teardown` command runs before its worktree goes; when it fails, that is reported and
/// the rest goes on.
///
/// Without `force`, a worktree with uncommitted changes stops everything before anything is
/// removed (`refused`). The folder is only deleted when nothing but IDE metadata (`.idea`,
/// `.DS_Store`) is left in it.
pub fn finish_ticket_logged(
    ticket: &Ticket,
    force: bool,
    delete_merged: bool,
    drop_databases: bool,
    log: &mut dyn Log,
) -> Result<FinishReport, String> {
    let (ctx, dir) = finish_ctx(ticket)?;
    let name = ticket.name.as_str();
    let mut report = FinishReport::default();
    let worktrees = worktrees_in(&ctx, &dir);
    let statuses: Vec<RepoStatus> = crate::parallel::map(&worktrees, |(_, wt)| RepoStatus::read(wt));
    // commits on no branch would be gone with the worktree; `force` is only about uncommitted changes
    for ((repo, wt), st) in worktrees.iter().zip(&statuses) {
        if let Some(reason) = orphan_commits(wt, st) {
            report.keep(format!("{repo}: {reason}"));
        }
    }
    if !report.messages.is_empty() {
        report.refused = true;
        return Ok(report);
    }
    if !force {
        // all or nothing: don't remove the clean worktrees and leave a half-finished ticket behind
        for ((repo, wt), st) in worktrees.iter().zip(&statuses) {
            if let Some(e) = &st.error {
                report.keep(format!("{repo}: git error: {e}"));
            } else if st.changed > 0 {
                report.keep(format!("{repo}: {}", not_committed(st.changed)));
            } else if has_shelf(wt) {
                report.keep(format!("{repo}: {SHELF_MESSAGE}"));
            }
        }
        if !report.messages.is_empty() {
            report.refused = true;
            return Ok(report);
        }
    }

    let mut all_removed = true;
    for ((repo, wt), st) in worktrees.iter().zip(&statuses) {
        let main_repo = ctx.main_repo_dir(repo);
        let main_is_git = git::is_git_dir(&main_repo);
        if crate::isolate::teardown_command(&ctx, repo).is_some() {
            log.step(&format!("{repo}: running its teardown command"));
        }
        match crate::isolate::teardown(&ctx, name, repo) {
            Some(Ok(())) => report.done(format!("{repo}: teardown command done")),
            Some(Err(e)) => {
                let line = format!("{repo}: the teardown command failed ({e})");
                log.warn(&line);
                report.keep(line);
            }
            None => {}
        }
        log.step(&format!("{repo}: removing worktree"));
        // untracked IDE metadata isn't work (RepoStatus skips it too), but would make git refuse the removal
        git::run(wt, &["clean", "-f", "-d", "-q", "--", ".idea", ".DS_Store", "*/.DS_Store"]);
        let wt_arg = wt.to_string_lossy().into_owned();
        let mut args = vec!["worktree", "remove"];
        if force {
            args.push("--force");
        }
        args.push(&wt_arg);
        let rm = git::run_timeout(if main_is_git { &main_repo } else { wt }, git::CLONE_TIMEOUT, &args);
        if !rm.ok() {
            all_removed = false;
            let line = format!("{repo}: worktree not removed ({})", rm.message());
            log.warn(&line);
            report.keep(line);
            continue;
        }
        report.done(format!("{repo}: worktree removed"));
        match links::remove(&ctx.link_scope(), name, repo) {
            Ok(Some(link)) => report.done(format!("{repo}: removed link {link}")),
            Ok(None) => {}
            Err(e) => {
                let line = format!("{repo}: link not removed ({e})");
                log.warn(&line);
                report.keep(line);
            }
        }
        if delete_merged && main_is_git {
            if let Some(branch) = st.branch.as_deref().filter(|b| !b.is_empty() && !b.starts_with('(') && !b.starts_with('-')) {
                if git::run(&main_repo, &["branch", "-d", branch]).ok() {
                    report.done(format!("{repo}: deleted branch {branch}"));
                    report.deleted_branches.push(format!("{repo}: {branch}"));
                } else {
                    report.keep(format!("{repo}: kept branch {branch} (not fully merged)"));
                }
            }
        }
    }
    if !all_removed {
        return Ok(report);
    }

    for made in crate::isolate::made(&ctx.cfg, name).iter().filter(|_| !drop_databases) {
        report.keep(format!("{}: kept the database {}", made.repo, made.name));
    }
    if drop_databases {
        for done in crate::isolate::drop_databases(&ctx, name) {
            match done {
                Ok(line) => report.done(line),
                Err(line) => {
                    log.warn(&line);
                    report.keep(line);
                }
            }
        }
    }

    if ctx.single_repo {
        git::run(&ctx.main_dir(), &["worktree", "prune"]);
    } else {
        let mut repos: Vec<String> = ctx.cfg.repos.keys().cloned().collect();
        for (repo, _) in &worktrees {
            if !repos.contains(repo) {
                repos.push(repo.clone());
            }
        }
        for repo in repos {
            let main_repo = ctx.main_repo_dir(&repo);
            if git::is_git_dir(&main_repo) {
                git::run(&main_repo, &["worktree", "prune"]);
            }
        }
    }

    // only delete when nothing but IDE metadata is left: never someone's notes or a non-ticket folder
    let other = leftovers(&dir, &[]);
    if !other.is_empty() {
        report.keep(format!("Kept {}/ because it still contains {}", ctx.rel(&dir), other.join(", ")));
        return Ok(report);
    }
    log.step(&format!("Removing {}", ctx.rel(&dir)));
    if let Err(e) = copy::delete_recursively(&dir) {
        log.warn(&e);
        report.keep(e);
        return Ok(report);
    }
    report.removed = true;
    if let Err(e) = config::update(&ctx.config_file(), |cfg| cfg.remove_ticket(name)) {
        let line = format!("Could not update {FILE_NAME}: {e}");
        log.warn(&line);
        report.keep(line);
    }
    Ok(report)
}


/// "1 file not committed", "3 files not committed".
fn not_committed(changed: u32) -> String {
    format!("{changed} {} not committed", if changed == 1 { "file" } else { "files" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    use crate::test_support::{commit_all, git, init_repo, write};

    /// A local bare repo with one commit on `branch`: the "origin".
    fn bare_repo(tmp: &Path, name: &str, branch: &str) -> PathBuf {
        let seed = tmp.join(format!("{name}-seed"));
        init_repo(&seed, branch);
        write(&seed.join(".gitignore"), ".env\n.env.local\nvendor/\nnode_modules/\n");
        write(&seed.join("README.md"), &format!("# {name}\n"));
        commit_all(&seed, "init");
        let bare = tmp.join(format!("{name}.git"));
        git(tmp, &["clone", "-q", "--bare", &seed.to_string_lossy(), &bare.to_string_lossy()]);
        bare
    }

    fn clone(remote: &Path, target: &Path) {
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        git(target.parent().unwrap(), &["clone", "-q", &remote.to_string_lossy(), &target.to_string_lossy()]);
        git(target, &["config", "user.name", "t"]);
        git(target, &["config", "user.email", "t@t"]);
    }

    struct Fx {
        _tmp: tempfile::TempDir,
        /// Where the workspace is in, and so where its links go.
        parent: PathBuf,
        root: PathBuf,
        ws: Workspace,
    }

    impl Fx {
        fn main(&self, repo: &str) -> PathBuf {
            self.root.join(MAIN).join(repo)
        }
        fn config(&self) -> Value {
            serde_json::from_str(&fs::read_to_string(self.root.join(FILE_NAME)).unwrap()).unwrap()
        }
        fn ticket(&self, name: &str) -> Ticket {
            ticket_on_disk(&load_ctx(&self.root).unwrap(), name)
        }
    }

    /// `<tmp>/p/acme` with main/backend (origin's branch: develop) and main/frontend (main).
    fn two_repos() -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        // canonical, so paths compare equal on macOS (/var is a link to /private/var)
        let base = fs::canonicalize(tmp.path()).unwrap();
        let parent = base.join("p");
        let root = parent.join("acme");
        let backend = bare_repo(&base, "remote-backend", "develop");
        let frontend = bare_repo(&base, "remote-frontend", "main");
        clone(&backend, &root.join("main/backend"));
        clone(&frontend, &root.join("main/frontend"));
        write(
            &root.join(FILE_NAME),
            r#"{
  "name": "acme",
  "branchPattern": "feature/{ticket}",
  "repos": {
    "backend": { "baseBranch": "develop", "copy": [".env", "vendor", "../outside.txt", "missing.txt"] },
    "frontend": { "baseBranch": "main" }
  },
  "keepMe": { "a": 1 }
}
"#,
        );
        let ws = Workspace { name: "acme".into(), root: root.clone(), single_repo: false, folder: false, tickets_root: root.clone(), tickets: Vec::new(), issue_url: None };
        Fx { _tmp: tmp, parent, root, ws }
    }

    /// `<tmp>/p/solo` whose `main/` is the clone itself.
    fn single_repo() -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(tmp.path()).unwrap();
        let parent = base.join("p");
        let root = parent.join("solo");
        let remote = bare_repo(&base, "remote-solo", "main");
        clone(&remote, &root.join("main"));
        write(&root.join(FILE_NAME), r#"{"name":"solo","repos":{"solo":{"baseBranch":"main"}}}"#);
        let ws = Workspace { name: "solo".into(), root: root.clone(), single_repo: true, folder: false, tickets_root: root.clone(), tickets: Vec::new(), issue_url: None };
        Fx { _tmp: tmp, parent, root, ws }
    }

    fn create_ticket(ws: &Workspace, key: &str, branch: &str, choices: &[RepoChoice]) -> Result<Ticket, String> {
        create_ticket_logged(ws, key, branch, choices, &mut NoLog)
    }

    fn pick(repo: &str) -> RepoChoice {
        RepoChoice { repo: repo.into(), worktree: true, base_branch: None }
    }

    fn pick_from(repo: &str, base: &str) -> RepoChoice {
        RepoChoice { repo: repo.into(), worktree: true, base_branch: Some(base.into()) }
    }

    fn skip(repo: &str) -> RepoChoice {
        RepoChoice { repo: repo.into(), worktree: false, base_branch: None }
    }

    // ------------------------------------------------------------------------------- create

    #[test]
    fn create_ticket_in_two_repos() {
        let fx = two_repos();
        let mut log = CollectLog::default();
        let t = create_ticket_logged(&fx.ws, "LOGIN-42", "feature/LOGIN-42", &[pick("backend"), pick("frontend")], &mut log)
            .unwrap();
        assert!(log.warnings.is_empty(), "{:?}", log.warnings);
        assert_eq!(t.name, "LOGIN-42");
        assert_eq!(t.dir, fx.root.join("LOGIN-42"));
        assert!(!t.is_main);
        for repo in ["backend", "frontend"] {
            let wt = t.dir.join(repo);
            assert_eq!(git(&wt, &["branch", "--show-current"]), "feature/LOGIN-42", "{repo}");
            assert!(wt.join(".git").is_file(), "{repo} is a worktree (.git file)");
            assert!(wt.join("README.md").is_file());
        }
        let kinds: Vec<_> = t.repos.iter().map(|r| (r.name.as_str(), r.dir.clone(), r.kind)).collect();
        assert_eq!(
            kinds,
            vec![
                ("backend", t.dir.join("backend"), RepoKind::Worktree),
                ("frontend", t.dir.join("frontend"), RepoKind::Worktree)
            ]
        );
        // branched from origin's develop, not tracking it
        assert_eq!(git(&fx.main("backend"), &["rev-parse", "origin/develop"]), git(&t.dir.join("backend"), &["rev-parse", "HEAD"]));
        assert_eq!(RepoStatus::read(&t.dir.join("backend")).upstream, None);
        // saved, and the rest of the file kept
        let cfg = fx.config();
        assert_eq!(cfg["tickets"]["LOGIN-42"]["branch"], "feature/LOGIN-42");
        assert_eq!(cfg["keepMe"]["a"], 1);
        assert_eq!(cfg["repos"]["backend"]["baseBranch"], "develop");
        // linked next to the workspace
        let link = fx.parent.join("acme-login-42-backend");
        assert!(link.is_symlink());
        assert_eq!(links::resolve(&link).unwrap(), t.dir.join("backend"));
        assert!(fx.parent.join("acme-login-42-frontend").is_symlink());
        assert!(check_before_finish(&t).is_empty(), "{:?}", check_before_finish(&t));
    }

    #[test]
    fn api_signature_and_slash_keys() {
        let fx = two_repos();
        let t = create_ticket(&fx.ws, "LOGIN-42/login-form", " feature/LOGIN-42/login-form ", &[pick("backend"), skip("frontend")])
            .unwrap();
        assert_eq!(t.name, "LOGIN-42-login-form");
        assert_eq!(git(&t.dir.join("backend"), &["branch", "--show-current"]), "feature/LOGIN-42/login-form");
        assert_eq!(fx.config()["tickets"]["LOGIN-42-login-form"]["branch"], "feature/LOGIN-42/login-form");
        // the repo that was not picked gets nothing on disk, and no link; the ticket uses main's clone
        assert!(!exists_no_follow(&t.dir.join("frontend")));
        assert!(!exists_no_follow(&fx.parent.join("acme-login-42-login-form-frontend")));
        let fe = t.repos.iter().find(|r| r.name == "frontend").unwrap();
        assert_eq!((fe.kind, fe.dir.clone()), (RepoKind::Attached, fx.main("frontend")));

        // later the frontend joins the ticket
        let ctx = load_ctx(&fx.ws.root).unwrap();
        add_worktree_in(&ctx, &t.name, "frontend", "feature/LOGIN-42/login-form", None, &mut NoLog).unwrap();
        assert_eq!(git(&t.dir.join("frontend"), &["branch", "--show-current"]), "feature/LOGIN-42/login-form");
        assert!(fx.parent.join("acme-login-42-login-form-frontend").is_symlink());
        // but not twice, and never into main
        assert!(add_worktree_in(&ctx, &t.name, "frontend", "feature/other", None, &mut NoLog).is_err());
        assert!(add_worktree_in(&ctx, "main", "frontend", "feature/other", None, &mut NoLog).is_err());
        assert!(add_worktree_in(&ctx, &t.name, "../frontend", "feature/other", None, &mut NoLog).is_err());
    }

    #[test]
    fn existing_local_branch_is_reused() {
        let fx = two_repos();
        let main = fx.main("backend");
        git(&main, &["checkout", "-q", "-b", "feature/OLD-1"]);
        write(&main.join("old.txt"), "work\n");
        commit_all(&main, "old work");
        let old_head = git(&main, &["rev-parse", "HEAD"]);
        git(&main, &["checkout", "-q", "develop"]);
        assert_ne!(old_head, git(&main, &["rev-parse", "HEAD"]));

        let t = create_ticket(&fx.ws, "OLD-1", "feature/OLD-1", &[pick("backend")]).unwrap();
        let wt = t.dir.join("backend");
        assert_eq!(git(&wt, &["branch", "--show-current"]), "feature/OLD-1");
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), old_head, "the branch's own commit, not the base's");
        assert!(wt.join("old.txt").is_file());
    }

    #[test]
    fn remote_only_branch_is_tracked() {
        let fx = two_repos();
        let main = fx.main("backend");
        // a colleague pushed the branch with a commit; main/backend has not fetched it yet
        let other = fx.parent.join("colleague");
        clone(Path::new(&git(&main, &["remote", "get-url", "origin"])), &other);
        git(&other, &["checkout", "-q", "-b", "feature/REMOTE-1"]);
        write(&other.join("theirs.txt"), "x\n");
        commit_all(&other, "theirs");
        git(&other, &["push", "-q", "origin", "feature/REMOTE-1"]);
        let their_head = git(&other, &["rev-parse", "HEAD"]);
        assert!(!git::ref_exists(&main, "refs/remotes/origin/feature/REMOTE-1"));

        let t = create_ticket(&fx.ws, "REMOTE-1", "feature/REMOTE-1", &[pick("backend")]).unwrap();
        let st = RepoStatus::read(&t.dir.join("backend"));
        assert_eq!(st.branch.as_deref(), Some("feature/REMOTE-1"));
        assert_eq!(st.upstream.as_deref(), Some("origin/feature/REMOTE-1"), "tracks the remote branch");
        assert_eq!(git(&t.dir.join("backend"), &["rev-parse", "HEAD"]), their_head);
    }

    #[test]
    fn base_branch_forms() {
        let fx = two_repos();
        let main = fx.main("backend");
        // local develop gets a commit origin doesn't have; origin gets a branch not checked out locally
        write(&main.join("local.txt"), "x\n");
        commit_all(&main, "local");
        git(&main, &["push", "-q", "origin", "origin/develop:refs/heads/release/1.0"]);
        let local = git(&main, &["rev-parse", "refs/heads/develop"]);
        let origin = git(&main, &["rev-parse", "refs/remotes/origin/develop"]);
        assert_ne!(local, origin);
        let head = |t: &Ticket| git(&t.dir.join("backend"), &["rev-parse", "HEAD"]);

        let t = create_ticket(&fx.ws, "R-1", "feature/R-1", &[pick_from("backend", "refs/remotes/origin/develop")]).unwrap();
        assert_eq!(head(&t), origin, "picked origin/develop");
        let t = create_ticket(&fx.ws, "L-1", "feature/L-1", &[pick_from("backend", "refs/heads/develop")]).unwrap();
        assert_eq!(head(&t), local, "picked local develop as it is");
        let t = create_ticket(&fx.ws, "P-1", "feature/P-1", &[pick_from("backend", "develop")]).unwrap();
        assert_eq!(head(&t), local, "plain name: local first");
        let t = create_ticket(&fx.ws, "P-2", "feature/P-2", &[pick_from("backend", "release/1.0")]).unwrap();
        assert_eq!(head(&t), origin, "plain name without a local branch: origin's (fetched)");
        let t = create_ticket(&fx.ws, "D-1", "feature/D-1", &[pick("backend")]).unwrap();
        assert_eq!(head(&t), local, "no pick: the configured base, local first");
        // the picked base is remembered by name, for pull requests; no pick saves nothing
        assert_eq!(fx.config()["tickets"]["R-1"]["bases"]["backend"], "develop");
        assert_eq!(fx.config()["tickets"]["P-2"]["bases"]["backend"], "release/1.0");
        assert!(fx.config()["tickets"]["D-1"].get("bases").is_none());
        let cfg = WorkspaceConfig::load(&fx.root.join(FILE_NAME)).unwrap();
        assert_eq!(cfg.base_branch("P-2", "backend").as_deref(), Some("release/1.0"));
        assert_eq!(cfg.base_branch("D-1", "backend").as_deref(), Some("develop"));

        for missing in ["refs/heads/nope", "refs/remotes/origin/nope", "refs/remotes/upstream/develop", "refs/remotes/origin", "-x"] {
            let err = create_ticket(&fx.ws, "X-1", "feature/X-1", &[pick_from("backend", missing)]).unwrap_err();
            assert!(err.contains("No worktree could be created"), "{missing}: {err}");
            assert!(!exists_no_follow(&fx.root.join("X-1")), "nothing left for {missing}");
            assert!(!git::ref_exists(&main, "refs/heads/feature/X-1"));
        }
        assert!(fx.config()["tickets"].get("X-1").is_none());

        // a plain base that exists nowhere: HEAD, with a warning
        let mut log = CollectLog::default();
        let t = create_ticket_logged(&fx.ws, "H-1", "feature/H-1", &[pick_from("backend", "nowhere")], &mut log).unwrap();
        assert_eq!(head(&t), local);
        assert!(log.warnings.iter().any(|w| w.contains("base branch 'nowhere' not found")), "{:?}", log.warnings);
    }

    #[test]
    fn copy_list_is_applied() {
        let fx = two_repos();
        let be = fx.main("backend");
        write(&be.join(".env"), "APP_ENV=local\n");
        write(&be.join("vendor/acme/lib.php"), "<?php\n");
        write(&be.join("auth.json"), "{}\n"); // not in backend's list
        write(&fx.root.join("main/outside.txt"), "not for copying\n"); // "../outside.txt" is in the list
        let fe = fx.main("frontend"); // no list: the default one
        write(&fe.join(".env.local"), "X=1\n");
        write(&fe.join("node_modules/x.js"), "x\n");
        fs::create_dir_all(fe.join("node_modules/.bin")).unwrap();
        std::os::unix::fs::symlink("../x.js", fe.join("node_modules/.bin/x")).unwrap();

        let mut log = CollectLog::default();
        let t = create_ticket_logged(&fx.ws, "C-1", "feature/C-1", &[pick("backend"), pick("frontend")], &mut log).unwrap();
        assert!(log.warnings.is_empty(), "{:?}", log.warnings);
        assert_eq!(fs::read_to_string(t.dir.join("backend/.env")).unwrap(), "APP_ENV=local\n");
        assert!(t.dir.join("backend/vendor/acme/lib.php").is_file(), "vendor copied");
        assert!(!t.dir.join("backend/auth.json").exists(), "only what the list says");
        assert!(!t.dir.join("outside.txt").exists(), "an entry with .. is skipped");
        assert_eq!(fs::read_to_string(t.dir.join("frontend/.env.local")).unwrap(), "X=1\n");
        assert!(t.dir.join("frontend/node_modules/x.js").is_file());
        assert!(t.dir.join("frontend/node_modules/.bin/x").is_symlink(), "node_modules symlink kept");
        // copies are ignored files: the worktrees are clean
        assert!(check_before_finish(&t).is_empty(), "{:?}", check_before_finish(&t));
        // main's files are still there
        assert!(be.join("vendor/acme/lib.php").is_file() && fe.join("node_modules/x.js").is_file());
    }

    #[test]
    fn setup_commands_are_saved_and_given_for_new_worktrees() {
        let fx = two_repos();
        let repos = ["backend".to_string(), "frontend".to_string()];
        assert_eq!(setup_commands(&fx.root, &repos), vec![("backend".into(), String::new()), ("frontend".into(), String::new())]);
        set_setup_commands(&fx.root, &[("backend".into(), "  composer install\nphp artisan migrate ".into()), ("frontend".into(), "npm ci".into())]).unwrap();
        let cfg = WorkspaceConfig::load(&fx.root.join(FILE_NAME)).unwrap();
        assert_eq!(cfg.repos.get("backend").unwrap().copy, vec![".env", "vendor", "../outside.txt", "missing.txt"], "rest of the entry kept");
        assert!(cfg.extra.contains_key("keepMe"));

        // only repos that got a worktree are set up
        let t = create_ticket(&fx.ws, "S-1", "feature/S-1", &[pick("backend"), skip("frontend")]).unwrap();
        let runs = setup_runs(&fx.root, &t);
        assert_eq!(runs, vec![SetupRun { repo: "backend".into(), dir: t.dir.join("backend"), command: "composer install\nphp artisan migrate".into() }]);

        // emptied: removed from the file, nothing to run
        set_setup_commands(&fx.root, &[("backend".into(), " ".into())]).unwrap();
        assert!(WorkspaceConfig::load(&fx.root.join(FILE_NAME)).unwrap().repos.get("backend").unwrap().setup.is_none());
        let t = create_ticket(&fx.ws, "S-2", "feature/S-2", &[pick("backend"), pick("frontend")]).unwrap();
        assert_eq!(setup_runs(&fx.root, &t).iter().map(|r| r.repo.as_str()).collect::<Vec<_>>(), vec!["frontend"]);
    }

    #[test]
    fn copy_lists_are_saved_and_used() {
        let fx = two_repos();
        let repos = ["backend".to_string(), "frontend".to_string()];
        assert_eq!(copy_lists(&fx.root, &repos)[0].1, vec![".env", "vendor", "../outside.txt", "missing.txt"]);
        write(&fx.root.join("main/backend/.env"), "A=1\n");
        write(&fx.root.join("main/backend/storage/key.pem"), "key\n");

        // one bad entry: nothing is saved
        assert!(set_copy_lists(&fx.root, &[("frontend".into(), vec![]), ("backend".into(), vec!["../x".into()])]).is_err());
        assert!(!copy_lists(&fx.root, &repos)[1].1.is_empty());

        set_setup_commands(&fx.root, &[("backend".into(), "composer install".into())]).unwrap();
        set_copy_lists(&fx.root, &[("backend".into(), vec!["storage/key.pem".into()]), ("frontend".into(), vec![])]).unwrap();
        assert_eq!(copy_lists(&fx.root, &repos), vec![("backend".into(), vec!["storage/key.pem".into()]), ("frontend".into(), vec![])]);
        assert_eq!(setup_commands(&fx.root, &repos)[0].1, "composer install", "the rest of the entry is kept");
        let t = create_ticket(&fx.ws, "C-1", "feature/C-1", &[pick("backend"), pick("frontend")]).unwrap();
        assert!(t.dir.join("backend/storage/key.pem").is_file());
        assert!(!t.dir.join("backend/.env").exists() && !t.dir.join("frontend/node_modules").exists());
    }

    #[test]
    fn branch_pattern_is_checked_and_saved() {
        let fx = two_repos();
        assert_eq!(branch_pattern(&fx.root), "feature/{ticket}");
        set_branch_pattern(&fx.root, " fix/{ticket} ").unwrap();
        assert_eq!(branch_pattern(&fx.root), "fix/{ticket}");
        for bad in ["feature", "my branch/{ticket}", "-{ticket}", "a..{ticket}"] {
            assert!(set_branch_pattern(&fx.root, bad).is_err(), "{bad}");
        }
        assert_eq!(branch_pattern(&fx.root), "fix/{ticket}");
        set_branch_pattern(&fx.root, "").unwrap();
        assert_eq!(branch_pattern(&fx.root), DEFAULT_BRANCH_PATTERN);
    }

    #[test]
    fn links_can_be_taken_away_and_put_back() {
        let fx = two_repos();
        let t = create_ticket(&fx.ws, "L-1", "feature/L-1", &[pick("backend"), skip("frontend")]).unwrap();
        let ws = crate::model::load_workspace(&fx.root).unwrap();
        let made = |name: &str| fx.parent.join(name).is_symlink();
        change_links(&ws, true);
        let names = ["acme-backend", "acme-frontend", "acme-l-1-backend"];
        assert!(names.into_iter().all(made));
        assert!(!made("acme-l-1-frontend"), "that one is only in main");
        change_links(&ws, false);
        assert!(!names.into_iter().any(made));
        assert!(t.dir.join("backend/.git").exists() && fx.root.join("main/backend/.git").exists());
        change_links(&ws, true);
        assert!(names.into_iter().all(made));
    }

    #[test]
    fn setup_command_of_a_single_repo_workspace() {
        let fx = single_repo();
        // its repo is named after the folder by discovery; the entry in the file is "solo"
        set_setup_commands(&fx.root, &[("other-name".into(), "composer install".into())]).unwrap();
        let cfg = WorkspaceConfig::load(&fx.root.join(FILE_NAME)).unwrap();
        assert_eq!(cfg.repos.keys().collect::<Vec<_>>(), vec!["solo"], "no second entry");
        assert_eq!(cfg.repos.get("solo").unwrap().setup.as_deref(), Some("composer install"));
        let t = create_ticket(&fx.ws, "S-1", "feature/S-1", &[pick("solo")]).unwrap();
        let runs = setup_runs(&fx.root, &t);
        assert_eq!(runs.len(), 1);
        assert_eq!((runs[0].dir.as_path(), runs[0].command.as_str()), (t.dir.as_path(), "composer install"));
    }

    #[test]
    fn setup_command_of_a_plain_folder() {
        let fx = single_repo();
        let folder = fx.parent.join("shop");
        fs::rename(fx.root.join("main"), &folder).unwrap();
        let home = fx.parent.join("worktrees-home");
        let ws = crate::model::load_folder_in(&folder, &home).unwrap();
        assert!(ws.folder && ws.has_tickets());
        assert_eq!(crate::api::setup_commands(&ws), vec![("shop".into(), String::new())], "no workspace of its own yet");
        // its workspace is made on the first save
        crate::api::set_setup_commands(&ws, &[("shop".into(), "composer install".into())]).unwrap();
        assert_eq!(crate::api::setup_commands(&ws), vec![("shop".into(), "composer install".into())]);
        let t = create_ticket(&ws, "F-1", "feature/F-1", &[pick("shop")]).unwrap();
        let runs = setup_runs(&ws.tickets_root, &t);
        assert_eq!(runs.len(), 1, "{runs:?}");
        assert_eq!((runs[0].dir.as_path(), runs[0].command.as_str()), (t.dir.as_path(), "composer install"));
    }

    #[test]
    fn unsafe_copy_entries() {
        for ok in [".env", "vendor", "storage/app", "./.env"] {
            assert!(is_safe_copy_entry(ok), "{ok}");
        }
        for bad in ["", " ", "..", "../x", "a/../b", "/etc/passwd", "\\x", "a..b"] {
            assert!(!is_safe_copy_entry(bad), "{bad}");
        }
    }

    #[test]
    fn single_repo_workspace() {
        let fx = single_repo();
        write(&fx.root.join("main/.env"), "APP_ENV=local\n");
        let t = create_ticket(&fx.ws, "T-1", "feature/T-1", &[pick("solo")]).unwrap();
        assert_eq!(t.dir, fx.root.join("T-1"));
        assert!(t.dir.join(".git").is_file(), "the ticket folder is the worktree");
        assert!(t.dir.join("README.md").is_file() && t.dir.join(".env").is_file());
        assert_eq!(t.repos, vec![TicketRepo { name: "solo".into(), dir: t.dir.clone(), kind: RepoKind::Worktree }]);
        assert_eq!(RepoStatus::read(&t.dir).branch.as_deref(), Some("feature/T-1"));
        assert_eq!(links::resolve(&fx.parent.join("solo-t-1")).unwrap(), t.dir);
        assert_eq!(fx.config()["tickets"]["T-1"]["branch"], "feature/T-1");
        // untracked .idea is not a change, and does not stop a finish
        write(&t.dir.join(".idea/workspace.xml"), "<project/>");
        assert!(check_before_finish(&t).is_empty(), "{:?}", check_before_finish(&t));

        let done = finish_ticket(&t, false, true, true).unwrap();
        assert!(done.removed, "{done:?}");
        assert_eq!(done.deleted_branches, vec!["solo: feature/T-1"]);
        assert!(!exists_no_follow(&t.dir), "ticket folder gone");
        assert!(!exists_no_follow(&fx.parent.join("solo-t-1")), "ticket link gone");
        assert!(fx.root.join("main/README.md").is_file() && fx.root.join("main/.git").is_dir(), "main untouched");
        assert!(fx.root.join("main/.env").is_file());
        assert!(fx.config().get("tickets").is_none_or(|t| t.get("T-1").is_none()));

        // uncommitted work still blocks Finish
        let t2 = create_ticket(&fx.ws, "T-2", "feature/T-2", &[pick("solo")]).unwrap();
        write(&t2.dir.join("work.php"), "<?php\n");
        assert!(finish_ticket(&t2, false, true, true).is_err());
        assert!(t2.dir.join("work.php").is_file(), "work kept");
        assert!(git::ref_exists(&fx.root.join("main"), "refs/heads/feature/T-2"));

        // a stale flag on the Workspace does not send the worktree to T-3/solo
        let stale = Workspace { single_repo: false, ..fx.ws.clone() };
        let t3 = create_ticket(&stale, "T-3", "feature/T-3", &[pick("solo")]).unwrap();
        assert!(t3.dir.join(".git").is_file() && !t3.dir.join("solo").exists());
    }

    #[test]
    fn a_plain_folder_gets_tickets_in_a_workspace_of_its_own() {
        let tmp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(tmp.path()).unwrap();
        let remote = bare_repo(&base, "remote-app", "main");
        let dir = base.join("p/app");
        clone(&remote, &dir);
        write(&dir.join(".env"), "APP_ENV=local\n");
        let home = base.join("home");
        let ws = crate::model::load_folder_in(&dir, &home).unwrap();
        assert!(ws.folder && ws.has_tickets());
        assert!(ws.tickets_root.starts_with(&home) && ws.tickets.len() == 1);

        // through the api, which the app calls
        let t = crate::api::create_ticket(&ws, "APP-1", "feature/APP-1", &[pick("app")]).unwrap().ticket;
        assert_eq!(t.dir, ws.tickets_root.join("APP-1"));
        assert!(t.dir.join(".git").is_file() && t.dir.join(".env").is_file());
        assert_eq!(RepoStatus::read(&t.dir).branch.as_deref(), Some("feature/APP-1"));
        assert_eq!(fs::canonicalize(ws.tickets_root.join(MAIN)).unwrap(), dir);
        assert!(!dir.join("APP-1").exists(), "nothing lands in the folder itself");
        assert_eq!(fs::read_dir(&home).unwrap().count(), 1, "no links next to it");

        // the folder lists it, with the folder's own name for the repo
        let again = crate::model::load_folder_in(&dir, &home).unwrap();
        assert_eq!(again.root, dir);
        assert_eq!(again.tickets.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["app", "APP-1"]);
        assert_eq!(again.tickets[1].repos, vec![TicketRepo { name: "app".into(), dir: t.dir.clone(), kind: RepoKind::Worktree }]);
        assert_eq!(saved_branch(&again, "APP-1"), "feature/APP-1");

        let done = finish_ticket(&again.tickets[1], false, true, true).unwrap();
        assert!(done.removed, "{done:?}");
        assert!(dir.join(".git").is_dir() && dir.join(".env").is_file(), "the folder is untouched");
        assert_eq!(crate::model::load_folder_in(&dir, &home).unwrap().tickets.len(), 1);

        // a folder that is no checkout has no tickets
        let plain = base.join("p/notes");
        fs::create_dir_all(&plain).unwrap();
        let notes = crate::model::load_folder_in(&plain, &home).unwrap();
        assert!(!notes.has_tickets());
        assert!(create_ticket(&notes, "N-1", "feature/N-1", &[pick("notes")]).is_err());
        assert!(!exists_no_follow(&plain.join("N-1")));
    }

    fn saved_branch(ws: &Workspace, ticket: &str) -> String {
        let cfg = WorkspaceConfig::load(&ws.tickets_root.join(FILE_NAME)).unwrap();
        cfg.tickets.get(ticket).and_then(|t| t.get("branch")).and_then(|b| b.as_str()).unwrap_or_default().to_string()
    }

    #[test]
    fn invalid_tickets_are_rejected() {
        let fx = two_repos();
        let before: Vec<_> = fs::read_dir(&fx.root).unwrap().flatten().map(|e| e.file_name()).collect();
        for bad in ["", "a b", "../x", "..", ".hidden", "main", "MAIN", "Main", "/a", "a/", "a//b", "a/../b", "a/.x", "a\\b", "-x"] {
            let err = create_ticket(&fx.ws, bad, "feature/x", &[pick("backend")]).unwrap_err();
            assert!(err.contains("Invalid worktree name"), "'{bad}': {err}");
        }
        for bad_branch in ["", "  ", "--orphan", "-b", "a..b", "a b", "x.lock"] {
            assert!(create_ticket(&fx.ws, "BAD-1", bad_branch, &[pick("backend")]).is_err(), "branch '{bad_branch}'");
            assert!(!exists_no_follow(&fx.root.join("BAD-1")), "nothing created for branch '{bad_branch}'");
        }
        // no repo picked
        assert_eq!(create_ticket(&fx.ws, "N-1", "feature/N-1", &[]).unwrap_err(), "Pick at least one repo");
        assert!(create_ticket(&fx.ws, "N-1", "feature/N-1", &[skip("backend")]).is_err());
        assert!(!exists_no_follow(&fx.root.join("N-1")));
        // repos that don't exist, or would leave the workspace
        for repo in ["nope", "../backend", "", "main/backend"] {
            assert!(create_ticket(&fx.ws, "N-2", "feature/N-2", &[pick(repo)]).is_err(), "repo '{repo}'");
            assert!(!exists_no_follow(&fx.root.join("N-2")));
        }
        // the folder exists already, also in another letter case, also as a plain file
        fs::create_dir(fx.root.join("docs")).unwrap();
        write(&fx.root.join("docs/notes.md"), "keep\n");
        write(&fx.root.join("TODO"), "keep\n");
        for taken in ["docs", "DOCS", "Docs", "TODO", "todo"] {
            let err = create_ticket(&fx.ws, taken, "feature/x", &[pick("backend")]).unwrap_err();
            assert!(err.contains("already exists"), "{taken}: {err}");
        }
        assert!(fx.root.join("docs/notes.md").is_file() && fx.root.join("TODO").is_file());
        // not a workspace
        let nowhere = Workspace { root: fx.parent.clone(), tickets_root: fx.parent.clone(), ..fx.ws.clone() };
        assert!(create_ticket(&nowhere, "Z-1", "feature/Z-1", &[pick("backend")]).is_err());
        assert!(!exists_no_follow(&fx.parent.join("Z-1")));

        let mut after: Vec<_> = fs::read_dir(&fx.root).unwrap().flatten().map(|e| e.file_name()).collect();
        after.retain(|n| n != "docs" && n != "TODO");
        assert_eq!(before.len(), after.len(), "{after:?}");
        assert!(fx.config().get("tickets").is_none(), "nothing saved");
        assert_eq!(git(&fx.main("backend"), &["worktree", "list"]).lines().count(), 1);
    }

    #[test]
    fn a_failing_repo_is_reported_and_the_ticket_kept() {
        let fx = two_repos();
        let mut log = CollectLog::default();
        let t = create_ticket_logged(&fx.ws, "HALF-1", "feature/HALF-1", &[pick("nope"), pick("frontend")], &mut log).unwrap();
        assert!(t.dir.join("frontend/.git").is_file());
        assert!(log.warnings.iter().any(|w| w.starts_with("nope: ") && w.contains("not a git checkout")), "{:?}", log.warnings);
        assert_eq!(fx.config()["tickets"]["HALF-1"]["branch"], "feature/HALF-1");
        let be = t.repos.iter().find(|r| r.name == "backend").unwrap();
        assert_eq!(be.kind, RepoKind::Attached);
    }

    // ------------------------------------------------------------------------------- finish

    /// LOGIN-42 in both repos: backend has a commit that is not pushed, frontend is untouched.
    fn with_ticket() -> (Fx, Ticket) {
        let fx = two_repos();
        let t = create_ticket(&fx.ws, "LOGIN-42", "feature/LOGIN-42", &[pick("backend"), pick("frontend")]).unwrap();
        write(&t.dir.join("backend/new.txt"), "hi\n");
        commit_all(&t.dir.join("backend"), "work");
        (fx, t)
    }

    #[test]
    fn check_names_ignored_files_that_would_be_lost() {
        let (fx, t) = with_ticket();
        // the exclude file is shared by the clone and its worktrees
        write(&fx.root.join("main/backend/.git/info/exclude"), ".env\n*.sqlite\nnode_modules/\ncache/\n");
        write(&fx.root.join("main/backend/.env"), "APP_KEY=1\n");
        fs::create_dir_all(fx.root.join("main/backend/node_modules/x")).unwrap();
        // the same as in main: nothing lost
        write(&t.dir.join("backend/.env"), "APP_KEY=1\n");
        fs::create_dir_all(t.dir.join("backend/node_modules/x")).unwrap();
        write(&t.dir.join("backend/.DS_Store"), "");
        let ignored = |t: &Ticket| -> Vec<String> {
            check_before_finish(t).into_iter().filter(|p| p.kind == ProblemKind::Ignored).map(|p| format!("{}: {}", p.repo, p.message)).collect()
        };
        assert!(ignored(&t).is_empty());
        // changed in the ticket, or only there
        write(&t.dir.join("backend/.env"), "APP_KEY=2\n");
        write(&t.dir.join("backend/database.sqlite"), "db");
        write(&t.dir.join("backend/cache/a.txt"), "a");
        assert_eq!(ignored(&t), vec!["backend: ignored by git, will be deleted: .env, cache/, database.sqlite"]);
        // a folder main has too, with a file of its own; not in what a tool fills
        fs::create_dir_all(fx.root.join("main/backend/cache")).unwrap();
        write(&fx.root.join("main/backend/.git/info/exclude"), ".env\n*.sqlite\nnode_modules/\ncache/\nuploads/\n");
        write(&fx.root.join("main/backend/uploads/old.png"), "o");
        write(&t.dir.join("backend/uploads/old.png"), "o");
        write(&t.dir.join("backend/node_modules/x/new.js"), "n");
        assert_eq!(ignored(&t), vec!["backend: ignored by git, will be deleted: .env, database.sqlite"]);
        write(&t.dir.join("backend/uploads/2026/new.png"), "n");
        assert_eq!(ignored(&t), vec!["backend: ignored by git, will be deleted: .env, database.sqlite, uploads/"]);
        assert_eq!(name_list(&["a".into(), "b".into(), "c".into()], 2), "a, b and 1 more");
    }

    #[test]
    fn new_files_count_as_work_whatever_git_is_told_to_show() {
        let (_fx, t) = with_ticket();
        git::run(&t.dir.join("backend"), &["config", "status.showUntrackedFiles", "no"]);
        write(&t.dir.join("backend/unsaved.txt"), "x");
        assert!(check_before_finish(&t).iter().any(|p| p.kind == ProblemKind::Uncommitted));
        assert!(finish_ticket(&t, false, false, true).is_err());
        assert!(t.dir.join("backend/unsaved.txt").exists());
    }

    #[test]
    fn finish_deletes_the_ignored_files_it_warned_about() {
        let (fx, t) = with_ticket();
        write(&fx.root.join("main/backend/.git/info/exclude"), "*.sqlite\n");
        write(&t.dir.join("backend/database.sqlite"), "db");
        assert!(check_before_finish(&t).iter().any(|p| p.kind == ProblemKind::Ignored));
        // a warning, not a refusal: the finish goes through and the file goes with the worktree
        let done = finish_ticket(&t, false, false, true).unwrap();
        assert!(done.removed, "{:?}", done.messages);
        assert!(!t.dir.exists());
        assert!(!fx.root.join("main/backend/database.sqlite").exists(), "main is never touched");
    }

    #[test]
    fn check_reports_uncommitted_unpushed_and_leftovers() {
        let (fx, t) = with_ticket();
        let problems = check_before_finish(&t);
        assert_eq!(
            problems,
            vec![Problem {
                repo: "backend".into(),
                kind: ProblemKind::Unpushed,
                message: "1 commit(s) not pushed to any remote".into()
            }]
        );
        write(&t.dir.join("frontend/scratch.txt"), "x\n");
        write(&t.dir.join("frontend/README.md"), "changed\n");
        write(&t.dir.join("NOTES.txt"), "mine\n");
        fs::create_dir(t.dir.join("scratch")).unwrap();
        write(&t.dir.join(".idea/misc.xml"), "<project/>");
        write(&t.dir.join(".DS_Store"), "");
        let problems = check_before_finish(&t);
        let lines: Vec<_> = problems.iter().map(|p| (p.repo.as_str(), p.kind, p.message.as_str())).collect();
        assert_eq!(
            lines,
            vec![
                ("backend", ProblemKind::Unpushed, "1 commit(s) not pushed to any remote"),
                ("frontend", ProblemKind::Uncommitted, "2 files not committed"),
                ("", ProblemKind::Leftover, "also contains NOTES.txt, scratch (the folder will be kept)"),
            ]
        );
        // main: nothing to report, it can't be finished anyway
        let main = Ticket { name: "main".into(), dir: fx.root.join("main"), is_main: true, repos: Vec::new() };
        assert!(check_before_finish(&main).is_empty());
        // a folder without worktrees
        fs::create_dir(fx.root.join("EMPTY-1")).unwrap();
        let empty = check_before_finish(&fx.ticket("EMPTY-1"));
        assert_eq!(empty.len(), 1);
        assert_eq!(empty[0].message, "has no worktrees");
        // a broken worktree is a git error
        write(&t.dir.join("backend/.git"), "gitdir: /nowhere\n");
        assert!(check_before_finish(&t).iter().any(|p| p.repo == "backend" && p.kind == ProblemKind::Error));
    }

    #[test]
    fn finish_refuses_uncommitted_changes_and_removes_nothing() {
        let (fx, t) = with_ticket();
        write(&t.dir.join("frontend/scratch.txt"), "x\n");
        write(&t.dir.join(".idea/misc.xml"), "<project/>");

        let report = finish_ticket_logged(&t, false, true, true, &mut NoLog).unwrap();
        assert!(report.refused && !report.removed, "{report:?}");
        assert_eq!(report.messages, vec!["frontend: 1 file not committed"]);
        assert!(report.deleted_branches.is_empty());
        let err = finish_ticket(&t, false, true, true).unwrap_err();
        assert!(err.contains("frontend: 1 file not committed"), "{err}");

        // all or nothing: the clean backend worktree is kept too
        assert!(t.dir.join("backend/.git").is_file() && t.dir.join("backend/new.txt").is_file());
        assert!(t.dir.join("frontend/scratch.txt").is_file());
        assert!(t.dir.join(".idea/misc.xml").is_file());
        assert!(fx.parent.join("acme-login-42-backend").is_symlink() && fx.parent.join("acme-login-42-frontend").is_symlink());
        for repo in ["backend", "frontend"] {
            assert!(git::ref_exists(&fx.main(repo), "refs/heads/feature/LOGIN-42"), "{repo} branch kept");
            assert!(git(&fx.main(repo), &["worktree", "list"]).contains("LOGIN-42"), "{repo} worktree registered");
        }
        assert_eq!(fx.config()["tickets"]["LOGIN-42"]["branch"], "feature/LOGIN-42");
    }

    #[test]
    fn finish_with_force_removes_everything_but_unmerged_branches() {
        let (fx, t) = with_ticket();
        write(&t.dir.join("frontend/scratch.txt"), "x\n");
        write(&t.dir.join("backend/README.md"), "changed\n");
        write(&t.dir.join(".idea/misc.xml"), "<project/>");
        write(&t.dir.join(".DS_Store"), "");
        let work = git(&t.dir.join("backend"), &["rev-parse", "HEAD"]);

        let mut log = CollectLog::default();
        let report = finish_ticket_logged(&t, true, true, true, &mut log).unwrap();
        assert!(report.removed && !report.refused, "{report:?}");
        assert!(log.warnings.is_empty(), "{:?}", log.warnings);
        assert!(!exists_no_follow(&t.dir), "LOGIN-42 folder gone");
        assert_eq!(report.kept, vec!["backend: kept branch feature/LOGIN-42 (not fully merged)"]);
        assert_eq!(report.deleted_branches, vec!["frontend: feature/LOGIN-42"]);
        for line in ["backend: worktree removed", "backend: removed link acme-login-42-backend", "frontend: worktree removed"] {
            assert!(report.messages.iter().any(|m| m == line), "{line} in {:?}", report.messages);
        }
        // the unpushed commit is still on its branch in main's clone
        assert_eq!(git(&fx.main("backend"), &["rev-parse", "refs/heads/feature/LOGIN-42"]), work);
        assert!(!git::ref_exists(&fx.main("frontend"), "refs/heads/feature/LOGIN-42"), "merged branch deleted");
        for repo in ["backend", "frontend"] {
            assert!(!git(&fx.main(repo), &["worktree", "list"]).contains("LOGIN-42"), "{repo} worktree pruned");
            assert!(fx.main(repo).join("README.md").is_file() && fx.main(repo).join(".git").is_dir(), "main/{repo} intact");
            assert!(!exists_no_follow(&fx.parent.join(format!("acme-login-42-{repo}"))), "{repo} link removed");
        }
        let cfg = fx.config();
        assert!(cfg.get("tickets").is_none_or(|t| t.get("LOGIN-42").is_none()), "ticket forgotten");
        assert_eq!(cfg["keepMe"]["a"], 1);
        assert_eq!(git(&fx.main("backend"), &["status", "--porcelain"]), "", "main/backend unchanged");
    }

    #[test]
    fn unpushed_commits_alone_do_not_stop_a_finish() {
        let (fx, t) = with_ticket();
        let done = finish_ticket(&t, false, false, true).unwrap();
        assert!(done.removed && done.kept.is_empty() && done.deleted_branches.is_empty(), "{done:?}");
        assert!(git::ref_exists(&fx.main("backend"), "refs/heads/feature/LOGIN-42"), "the commits stay on the branch");
        assert!(git::ref_exists(&fx.main("frontend"), "refs/heads/feature/LOGIN-42"), "delete_merged was off");
    }

    #[test]
    fn finish_keeps_a_folder_with_leftovers() {
        let (fx, t) = with_ticket();
        write(&t.dir.join("NOTES.txt"), "mine\n");
        write(&t.dir.join("scratch/deep/file.txt"), "mine too\n");
        write(&t.dir.join(".idea/misc.xml"), "<project/>");

        let done = finish_ticket(&t, true, false, true).unwrap();
        assert!(!done.removed, "{done:?}");
        assert_eq!(done.kept, vec!["Kept LOGIN-42/ because it still contains NOTES.txt, scratch"]);
        assert_eq!(fs::read_to_string(t.dir.join("NOTES.txt")).unwrap(), "mine\n");
        assert!(t.dir.join("scratch/deep/file.txt").is_file());
        assert!(t.dir.join(".idea/misc.xml").is_file(), "the kept folder keeps its .idea too");
        assert!(!exists_no_follow(&t.dir.join("backend")) && !exists_no_follow(&t.dir.join("frontend")), "worktrees gone");
        assert_eq!(fx.config()["tickets"]["LOGIN-42"]["branch"], "feature/LOGIN-42", "still a folder: still listed");

        // a folder that never was a ticket: nothing in it is deleted, forced or not
        write(&fx.root.join("docs/notes.md"), "keep me\n");
        let docs = fx.ticket("docs");
        for force in [false, true] {
            let done = finish_ticket(&docs, force, true, true).unwrap();
            assert!(!done.removed, "{done:?}");
            assert!(fx.root.join("docs/notes.md").is_file());
        }
    }

    #[test]
    fn finish_never_touches_main() {
        let (fx, _t) = with_ticket();
        let main_dir = fx.root.join("main");
        write(&main_dir.join(".idea/misc.xml"), "<project/>");
        let ticket = |name: &str, dir: PathBuf, is_main: bool| Ticket {
            name: name.into(),
            dir,
            is_main,
            repos: vec![TicketRepo { name: "backend".into(), dir: main_dir.join("backend"), kind: RepoKind::Worktree }],
        };
        let mut refused = vec![
            ticket("main", main_dir.clone(), true),
            ticket("main", main_dir.clone(), false),
            ticket("MAIN", fx.root.join("MAIN"), false),
            ticket("Main", main_dir.clone(), false),
            // a wrong name for main's folder, also through ".."
            ticket("LOGIN-42", main_dir.clone(), false),
            ticket("x", fx.root.join("x/../main"), false),
            ticket("main", fx.root.join("LOGIN-42/../main"), false),
            // is_main set on a ticket folder: believed
            ticket("LOGIN-42", fx.root.join("LOGIN-42"), true),
        ];
        // a link to main under a ticket's name is not a ticket
        std::os::unix::fs::symlink(&main_dir, fx.root.join("ALIAS-1")).unwrap();
        refused.push(ticket("ALIAS-1", fx.root.join("ALIAS-1"), false));
        for t in &mut refused {
            for force in [false, true] {
                assert!(finish_ticket(t, force, true, true).is_err(), "{} at {} finished", t.name, t.dir.display());
            }
            assert!(finish_ctx(t).is_err());
        }
        for repo in ["backend", "frontend"] {
            assert!(fx.main(repo).join(".git").is_dir() && fx.main(repo).join("README.md").is_file(), "main/{repo} intact");
        }
        assert!(main_dir.join(".idea/misc.xml").is_file());
        assert!(fx.root.join("LOGIN-42/backend/new.txt").is_file(), "the ticket is still there");
        assert!(git::ref_exists(&fx.main("backend"), "refs/heads/develop"));
        assert_eq!(fx.config()["tickets"]["LOGIN-42"]["branch"], "feature/LOGIN-42");
    }

    #[test]
    fn finish_never_touches_paths_outside_the_workspace() {
        let (fx, t) = with_ticket();
        // only IDE metadata inside: would be deleted if it were a ticket folder
        let outside = fx.parent.join("outside");
        write(&outside.join(".idea/misc.xml"), "<project/>");
        let other_ws = fx.parent.join("other");
        write(&other_ws.join(FILE_NAME), r#"{"name":"other"}"#);
        write(&other_ws.join(".idea/misc.xml"), "<project/>");
        let nested = t.dir.join("backend");
        write(&fx.root.join("deep/er/.idea/misc.xml"), "<project/>");

        let ticket = |name: &str, dir: PathBuf| Ticket { name: name.into(), dir, is_main: false, repos: Vec::new() };
        let refused = [
            // next to the workspace: its parent is no workspace
            ticket("outside", outside.clone()),
            // the workspace root itself, also spelled through a ticket
            ticket("acme", fx.root.clone()),
            ticket("LOGIN-42", fx.root.join("LOGIN-42/..")),
            // another workspace's root
            ticket("other", other_ws.clone()),
            // deeper than a ticket folder: a worktree, and a plain folder
            ticket("backend", nested.clone()),
            ticket("er", fx.root.join("deep/er")),
            // escapes through ".."
            ticket("outside", fx.root.join("../outside")),
            ticket("outside", fx.root.join("LOGIN-42/../../outside")),
            // the name is not the folder's
            ticket("LOGIN-42", outside.clone()),
            ticket("outside", fx.root.join("LOGIN-42")),
            // the file system root
            ticket("x", PathBuf::from("/")),
        ];
        for t in &refused {
            assert!(finish_ticket(t, true, true, true).is_err(), "{} at {} finished", t.name, t.dir.display());
            assert!(finish_ticket(t, false, false, true).is_err());
            assert!(finish_ctx(t).is_err());
            assert!(check_before_finish(t).iter().all(|p| p.kind == ProblemKind::Error));
            assert!(!check_before_finish(t).is_empty());
        }
        assert!(outside.join(".idea/misc.xml").is_file());
        assert!(other_ws.join(".idea/misc.xml").is_file() && other_ws.join(FILE_NAME).is_file());
        assert!(fx.root.join("deep/er/.idea/misc.xml").is_file());
        assert!(nested.join("new.txt").is_file() && nested.join(".git").is_file());
        assert!(fx.root.join(FILE_NAME).is_file() && fx.main("backend").join(".git").is_dir());
        assert!(!finish_ctx(&t).is_err(), "the real ticket may be finished");

        // the rule itself, with the workspace given
        let root = fx.root.as_path();
        assert!(protection(root, "LOGIN-42", &fx.root.join("LOGIN-42")).is_none());
        assert!(protection(root, "GONE-1", &fx.root.join("GONE-1")).is_none(), "a folder that is gone: nothing to lose");
        assert!(protection(root, "outside", &outside).unwrap().contains("outside the workspace"));
        assert!(protection(root, "acme", root).is_some());
        assert!(protection(root, "backend", &nested).unwrap().contains("not a worktree folder"));
        assert!(protection(root, "main", &fx.root.join("main")).is_some());
        assert!(protection(root, "LOGIN-42", &fx.root.join("main")).is_some());
        assert!(protection(&outside, "x", &outside.join("x")).unwrap().contains("not a workspace"));
    }

    #[test]
    fn a_link_to_main_inside_a_ticket_is_not_a_worktree() {
        use std::os::unix::fs::symlink;
        let fx = two_repos();
        let t = create_ticket(&fx.ws, "PAY-7", "feature/PAY-7", &[pick("backend")]).unwrap();
        // the frontend "attached" by a link to main's clone, which has untracked IDE files
        symlink(fx.main("frontend"), t.dir.join("frontend")).unwrap();
        write(&fx.main("frontend").join(".idea/misc.xml"), "<project/>");
        write(&fx.main("frontend").join("wip.txt"), "uncommitted in main\n");
        // and a real clone someone put in the ticket folder
        let stray = t.dir.join("stray");
        fs::create_dir(&stray).unwrap();
        git(&stray, &["init", "-q", "-b", "main"]);
        write(&stray.join("precious.txt"), "keep\n");

        // main's uncommitted file is not this ticket's problem; the link and the clone are leftovers
        let problems = check_before_finish(&t);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(problems[0].message, "also contains frontend, stray (the folder will be kept)");

        let done = finish_ticket(&t, true, true, true).unwrap();
        assert!(!done.removed, "{done:?}");
        assert!(!exists_no_follow(&t.dir.join("backend")), "the real worktree is removed");
        assert!(t.dir.join("frontend").is_symlink(), "the link is left alone");
        assert!(stray.join("precious.txt").is_file() && stray.join(".git").is_dir(), "the clone is left alone");
        let fe = fx.main("frontend");
        assert!(fe.join(".idea/misc.xml").is_file(), "git clean did not run in main");
        assert!(fe.join("wip.txt").is_file() && fe.join("README.md").is_file() && fe.join(".git").is_dir());
        assert_eq!(git(&fe, &["branch", "--show-current"]), "main");
    }

    #[test]
    fn finish_removes_only_its_own_links() {
        use std::os::unix::fs::symlink;
        let fx = two_repos();
        // something the user already has under a link's name is never touched
        let taken = fx.parent.join("acme-t-1-frontend");
        write(&taken.join("mine.txt"), "keep\n");
        let mut log = CollectLog::default();
        let t = create_ticket_logged(&fx.ws, "T-1", "feature/T-1", &[pick("backend"), pick("frontend")], &mut log).unwrap();
        assert!(log.warnings.iter().any(|w| w.contains("acme-t-1-frontend") && w.contains("already exists")), "{:?}", log.warnings);
        assert!(!taken.is_symlink() && taken.join("mine.txt").is_file(), "existing folder untouched");
        // the backend link now points somewhere else
        let link = fx.parent.join("acme-t-1-backend");
        assert!(link.is_symlink());
        fs::remove_file(&link).unwrap();
        symlink(&taken, &link).unwrap();

        let done = finish_ticket(&t, true, false, true).unwrap();
        assert!(done.removed, "{done:?}");
        assert!(link.is_symlink(), "foreign link kept");
        assert!(taken.join("mine.txt").is_file(), "user's folder still untouched");
    }

    #[test]
    fn finish_stops_when_a_worktree_can_not_be_removed() {
        let (fx, t) = with_ticket();
        // a locked worktree is refused by git, also with one --force
        git(&fx.main("backend"), &["worktree", "lock", &t.dir.join("backend").to_string_lossy()]);
        let mut log = CollectLog::default();
        let report = finish_ticket_logged(&t, true, true, true, &mut log).unwrap();
        assert!(!report.removed && !report.refused, "{report:?}");
        assert!(report.kept.iter().any(|m| m.starts_with("backend: worktree not removed")), "{report:?}");
        assert!(log.warnings.iter().any(|m| m.starts_with("backend: worktree not removed")));
        assert!(t.dir.join("backend/new.txt").is_file(), "the locked worktree is intact");
        assert!(!exists_no_follow(&t.dir.join("frontend")), "the other one was removed");
        assert!(t.dir.is_dir());
        assert_eq!(fx.config()["tickets"]["LOGIN-42"]["branch"], "feature/LOGIN-42");
        assert!(fx.parent.join("acme-login-42-backend").is_symlink());
    }

    // ------------------------------------------------------------------------------- review

    #[test]
    fn finish_never_drops_commits_on_a_detached_head() {
        let (fx, t) = with_ticket();
        let wt = t.dir.join("backend");
        git(&wt, &["checkout", "-q", "--detach"]);
        write(&wt.join("detached.txt"), "only here\n");
        commit_all(&wt, "detached work");
        let orphan = git(&wt, &["rev-parse", "HEAD"]);
        assert_eq!(git(&fx.main("backend"), &["branch", "-a", "--contains", &orphan]), "", "on no branch");

        let problems = check_before_finish(&t);
        assert!(
            problems.iter().any(|p| p.repo == "backend" && p.kind == ProblemKind::Error && p.message.contains("on no branch")),
            "{problems:?}"
        );
        // the worktree is clean, but removing it would leave the commit unreachable: refused, forced or not
        for force in [false, true] {
            let err = finish_ticket(&t, force, true, true).unwrap_err();
            assert!(err.contains("backend: 1 commit(s) are on no branch"), "{err}");
            assert!(wt.join("detached.txt").is_file() && t.dir.join("frontend/.git").is_file(), "nothing removed");
            assert!(git::ref_exists(&fx.main("frontend"), "refs/heads/feature/LOGIN-42"));
        }

        // on a branch they are safe, and the finish goes through
        git(&wt, &["switch", "-q", "-c", "feature/rescued"]);
        let done = finish_ticket(&t, false, true, true).unwrap();
        assert!(done.removed, "{done:?}");
        assert_eq!(git(&fx.main("backend"), &["rev-parse", "refs/heads/feature/rescued"]), orphan);

        // a detached HEAD without commits of its own does not stop a finish
        let t = create_ticket(&fx.ws, "DET-2", "feature/DET-2", &[pick("frontend")]).unwrap();
        git(&t.dir.join("frontend"), &["checkout", "-q", "--detach"]);
        assert!(check_before_finish(&t).is_empty(), "{:?}", check_before_finish(&t));
        assert!(finish_ticket(&t, false, false, true).unwrap().removed);
    }

    #[test]
    fn shelved_changes_are_not_deleted_silently() {
        let (_fx, t) = with_ticket();
        // .idea is untracked metadata to git, but PhpStorm keeps shelved changes in it
        let wt = t.dir.join("frontend");
        write(&wt.join(".idea/workspace.xml"), "<project/>");
        write(&wt.join(".idea/shelf/Fix_login/shelved.patch"), "diff --git a/x b/x\n");
        write(&t.dir.join(".idea/shelf/Whole_ticket/shelved.patch"), "diff --git a/y b/y\n");
        fs::create_dir_all(t.dir.join("backend/.idea/shelf")).unwrap(); // an empty shelf is nothing

        let problems = check_before_finish(&t);
        let lines: Vec<_> = problems.iter().map(|p| (p.repo.as_str(), p.kind, p.message.as_str())).collect();
        assert_eq!(
            lines,
            vec![
                ("backend", ProblemKind::Unpushed, "1 commit(s) not pushed to any remote"),
                ("frontend", ProblemKind::Uncommitted, "shelved changes in .idea/shelf"),
                ("", ProblemKind::Leftover, "also contains .idea/shelf (the folder will be kept)"),
            ]
        );
        let err = finish_ticket(&t, false, false, true).unwrap_err();
        assert!(err.contains("frontend: shelved changes in .idea/shelf"), "{err}");
        assert!(wt.join(".idea/shelf/Fix_login/shelved.patch").is_file() && t.dir.join("backend/.git").is_file());

        // forced: the worktree's shelf goes with the worktree (the user confirmed), the ticket folder's is kept
        let done = finish_ticket(&t, true, false, true).unwrap();
        assert!(!done.removed, "{done:?}");
        assert_eq!(done.kept, vec!["Kept LOGIN-42/ because it still contains .idea/shelf"]);
        assert!(t.dir.join(".idea/shelf/Whole_ticket/shelved.patch").is_file());
        assert!(!exists_no_follow(&wt));
    }

    /// A submodule's `.git` is a file too, so it looks like a worktree; git must still refuse it.
    #[test]
    fn a_plain_clone_with_a_submodule_is_never_removed() {
        let fx = two_repos();
        let tools = fx.root.join("tools");
        fs::create_dir(&tools).unwrap();
        git(&tools, &["init", "-q", "-b", "main"]);
        write(&tools.join("a.txt"), "a\n");
        commit_all(&tools, "init");
        let remote = git(&fx.main("backend"), &["remote", "get-url", "origin"]);
        git(&tools, &["-c", "protocol.file.allow=always", "submodule", "add", "-q", &remote, "lib"]);
        commit_all(&tools, "submodule");
        assert!(tools.join("lib/.git").is_file());
        write(&tools.join("lib/wip.txt"), "wip\n");

        // discovery lists the clone like a ticket, so it can be offered for finishing
        let ws = crate::model::load_workspace(&fx.root).unwrap();
        let listed = ws.tickets.iter().find(|t| t.name == "tools").expect("listed");
        assert!(finish_ticket(listed, false, true, true).is_err(), "uncommitted work in the submodule");
        let done = finish_ticket(listed, true, true, true).unwrap();
        assert!(!done.removed && done.deleted_branches.is_empty(), "{done:?}");
        assert!(done.kept.iter().any(|k| k.starts_with("lib: worktree not removed")), "{done:?}");
        assert!(tools.join("lib/wip.txt").is_file() && tools.join("lib/README.md").is_file());
        assert!(tools.join("a.txt").is_file() && tools.join(".git").is_dir());
        assert_eq!(git(&tools.join("lib"), &["status", "--porcelain"]), "?? wip.txt");
    }

    #[test]
    fn a_stale_ticket_whose_folder_was_replaced_is_refused() {
        use std::os::unix::fs::symlink;
        let (fx, t) = with_ticket();
        let outside = fx.parent.join("outside");
        write(&outside.join(".idea/misc.xml"), "<project/>"); // only metadata: deletable if it were a ticket
        let moved = fx.parent.join("moved-away");
        fs::rename(&t.dir, &moved).unwrap();

        // replaced by a link to a folder outside the workspace
        symlink(&outside, &t.dir).unwrap();
        assert!(finish_ticket(&t, true, true, true).is_err());
        assert!(outside.join(".idea/misc.xml").is_file());
        fs::remove_file(&t.dir).unwrap();

        // replaced by a workspace of its own
        write(&t.dir.join(FILE_NAME), "{}");
        write(&t.dir.join(".idea/misc.xml"), "<project/>");
        assert!(finish_ticket(&t, true, true, true).unwrap_err().contains("is a workspace"));
        assert!(t.dir.join(".idea/misc.xml").is_file());
        fs::remove_dir_all(&t.dir).unwrap();

        // replaced by a plain folder with the user's files: kept, and the moved worktrees are not touched
        write(&t.dir.join("notes.md"), "mine\n");
        let done = finish_ticket(&t, true, true, true).unwrap();
        assert!(!done.removed && t.dir.join("notes.md").is_file(), "{done:?}");
        assert!(moved.join("backend/new.txt").is_file() && moved.join("frontend/README.md").is_file());
        assert!(git::ref_exists(&fx.main("backend"), "refs/heads/feature/LOGIN-42"));
    }

    #[test]
    fn deleting_merged_branches_never_drops_commits() {
        let (fx, t) = with_ticket();
        let be = t.dir.join("backend");
        let work = git(&be, &["rev-parse", "HEAD"]);
        // frontend: a commit that was pushed, so its branch counts as merged into its upstream
        let fe = t.dir.join("frontend");
        write(&fe.join("pushed.txt"), "x\n");
        commit_all(&fe, "pushed work");
        git(&fe, &["push", "-q", "-u", "origin", "feature/LOGIN-42"]);
        let pushed = git(&fe, &["rev-parse", "HEAD"]);

        let done = finish_ticket(&t, false, true, true).unwrap();
        assert!(done.removed, "{done:?}");
        // the branch with commits that exist nowhere else is kept
        assert_eq!(git(&fx.main("backend"), &["rev-parse", "refs/heads/feature/LOGIN-42"]), work);
        assert_eq!(done.kept, vec!["backend: kept branch feature/LOGIN-42 (not fully merged)"]);
        // the pushed one is deleted locally, its commit is still on the remote
        assert_eq!(done.deleted_branches, vec!["frontend: feature/LOGIN-42"]);
        assert_eq!(git(&fx.main("frontend"), &["rev-parse", "refs/remotes/origin/feature/LOGIN-42"]), pushed);
        let remote = git(&fx.main("frontend"), &["remote", "get-url", "origin"]);
        assert_eq!(git(Path::new(&remote), &["rev-parse", "refs/heads/feature/LOGIN-42"]), pushed);
    }
}
