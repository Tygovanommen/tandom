//! What creating a ticket would do, worked out before it is done: where each repo's worktree goes,
//! and what is in the way. For the dialog that makes one, while the user types.
//!
//! Creating (`ops.rs`) checks everything itself again. Nothing is fetched here, so what is only on
//! the remote is not known yet; that is a [`RepoOutcome::Note`] at most, never a problem.

use std::path::{Path, PathBuf};

use crate::config::{RepoConfig, FILE_NAME};
use crate::fsutil::exists_ignore_case;
use crate::git;
use crate::links::normalize;
use crate::model::{is_valid_name, is_valid_ticket_key, ticket_folder_name, Workspace, MAIN};
use crate::ops::{self, Base, RepoChoice};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TicketCheck {
    /// Why the ticket can not be made at all, whatever its repos are.
    pub problem: Option<String>,
    /// The repos that get a worktree, in the order given. Empty when there is a `problem`.
    pub repos: Vec<RepoCheck>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoCheck {
    pub repo: String,
    pub outcome: RepoOutcome,
}

/// What a repo's worktree starts as. The texts are for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoOutcome {
    /// A new branch from the base branch, as asked.
    New,
    /// It can be made, but not quite as asked: the branch exists already, for example.
    Note(String),
    /// Its worktree can not be made.
    Problem(String),
}

/// Where `repo` is checked out in a ticket of `ws` called `key`; *instant*. In a workspace with one
/// repo that is the ticket's folder itself.
pub fn ticket_checkout(ws: &Workspace, key: &str, repo: &str) -> PathBuf {
    ops::checkout_dir(&normalize(&ws.tickets_root), ws.single_repo, &ticket_folder_name(key), repo)
}

/// *blocking* (git, but not the network). What [`create_ticket`](crate::api::create_ticket) with
/// the same arguments would run into, as far as is known here.
pub fn check_ticket(ws: &Workspace, key: &str, branch: &str, choices: &[RepoChoice]) -> TicketCheck {
    let problem = |text: String| TicketCheck { problem: Some(text), repos: Vec::new() };
    let folder = ticket_folder_name(key);
    if !is_valid_ticket_key(key) || folder.eq_ignore_ascii_case(MAIN) {
        return problem(format!("Invalid worktree name: {key}"));
    }
    let root = normalize(&ws.tickets_root);
    // the first worktree of a plain folder makes the workspace they are kept in
    let ctx = if ws.folder && !root.join(FILE_NAME).is_file() {
        None
    } else {
        match ops::load_ctx(&root) {
            Ok(ctx) => Some(ctx),
            Err(e) => return problem(e),
        }
    };
    if exists_ignore_case(&root, &folder) {
        return problem(format!("There is already a folder {folder} in {}.", root.display()));
    }
    let main = ws.tickets.iter().find(|t| t.is_main);
    let chosen: Vec<&RepoChoice> = choices.iter().filter(|choice| choice.worktree).collect();
    let check = |choice: &&RepoChoice| {
        let repo = &choice.repo;
        let clone = match &ctx {
            Some(ctx) => Some(ctx.main_repo_dir(repo)),
            None => main.and_then(|main| main.repos.iter().find(|r| r.name == *repo)).map(|r| r.dir.clone()),
        };
        let outcome = if !is_valid_name(repo) {
            Err(format!("Invalid repo name: {repo}"))
        } else {
            let config = ctx.as_ref().and_then(|ctx| ctx.repo_config(repo));
            clone
                .filter(|clone| git::is_git_dir(clone))
                .ok_or_else(|| "Its folder in main is not a git checkout.".to_string())
                .and_then(|clone| check_repo(&root, &clone, config, &ticket_checkout(ws, key, repo), branch.trim(), choice.base_branch.as_deref()))
        };
        RepoCheck { repo: repo.clone(), outcome: outcome.unwrap_or_else(RepoOutcome::Problem) }
    };
    TicketCheck { problem: None, repos: crate::parallel::map(&chosen, check) }
}

/// The repo cloned at `clone` with a worktree on `branch` at `target`; `Err` is a problem.
fn check_repo(root: &Path, clone: &Path, config: Option<&RepoConfig>, target: &Path, branch: &str, base: Option<&str>) -> Result<RepoOutcome, String> {
    let given = base.map(str::trim).filter(|b| !b.is_empty());
    let base = given.map_or_else(|| ops::configured_base(config, clone), str::to_string);
    let remotes = git::remotes(clone);
    let base = Base::parse(&base, &remotes)?;
    ops::check_branch_name(clone, branch)?;
    ops::check_branch_name(clone, &base.name)?;

    for (dir, on) in worktrees(clone) {
        // nothing is in the target folder, or it would not have come to this
        if same_place(&dir, target) {
            return Err("Git still knows a deleted worktree in this folder. Run git worktree prune in main first.".into());
        }
        if on.as_deref() == Some(branch) {
            return Err(format!("{branch} is already checked out in {}.", place(root, &dir)));
        }
    }
    if git::ref_exists(clone, &format!("refs/heads/{branch}")) {
        return Ok(RepoOutcome::Note(format!("{branch} exists already: the worktree continues on it.")));
    }
    if let Some(other) = branch_in_the_way(clone, branch) {
        return Err(format!("Git can not have {branch} next to the branch {other}."));
    }
    if git::ref_exists(clone, &format!("refs/remotes/origin/{branch}")) {
        return Ok(RepoOutcome::Note(format!("{branch} is on origin already: the worktree continues on it.")));
    }
    let has_origin = remotes.iter().any(|r| r == "origin");
    let name = &base.name;
    match ops::start_point(clone, name, base.remote.as_deref(), base.explicit) {
        Ok(Some(_)) => Ok(RepoOutcome::New),
        Ok(None) if has_origin => Ok(RepoOutcome::Note(format!("There is no branch {name} here. If origin has none either, it starts from what main is on."))),
        Ok(None) => Ok(RepoOutcome::Note(format!("There is no branch {name}: it starts from what main is on."))),
        Err(_) if base.remote.is_some() => Ok(RepoOutcome::Note(format!("{name} is not fetched yet. Creating looks for it on the remote."))),
        Err(e) => Err(e),
    }
}

/// The worktrees git knows of the repo at `clone`, itself included, with the branch each is on. Also
/// those whose folder was deleted: git keeps their branch taken until they are pruned.
fn worktrees(clone: &Path) -> Vec<(PathBuf, Option<String>)> {
    let list = git::run(clone, &["worktree", "list", "--porcelain"]);
    let mut out: Vec<(PathBuf, Option<String>)> = Vec::new();
    for line in list.stdout.lines() {
        if let Some(dir) = line.strip_prefix("worktree ") {
            out.push((dir.into(), None));
        } else if let (Some(branch), Some(last)) = (line.strip_prefix("branch refs/heads/"), out.last_mut()) {
            last.1 = Some(branch.to_string());
        }
    }
    out
}

/// A branch that keeps `branch` from being made: git can not have both `a` and `a/b`.
fn branch_in_the_way(clone: &Path, branch: &str) -> Option<String> {
    let above = branch.match_indices('/').map(|(at, _)| branch[..at].to_string());
    if let Some(name) = above.into_iter().find(|name| git::ref_exists(clone, &format!("refs/heads/{name}"))) {
        return Some(name);
    }
    let below = git::run(clone, &["for-each-ref", "--count=1", "--format=%(refname)", &format!("refs/heads/{branch}/")]);
    below.out().strip_prefix("refs/heads/").map(str::to_string)
}

/// `path` with the links in the part of it that exists followed, as git writes it.
fn real(path: &Path) -> PathBuf {
    if let Ok(real) = path.canonicalize() {
        return real;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => real(parent).join(name),
        _ => path.to_path_buf(),
    }
}

fn same_place(a: &Path, b: &Path) -> bool {
    real(a) == real(b)
}

/// `dir` for a message: from the workspace's folder when it is in there.
fn place(root: &Path, dir: &Path) -> String {
    real(dir).strip_prefix(real(root)).unwrap_or(dir).display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::create_ticket;
    use crate::config::branch_name;
    use crate::model::{load_folder_in, load_workspace};
    use crate::test_support::{commit_all, git, init_repo, write};

    /// `acme` with main/backend and main/frontend, both on `main` and without a remote.
    fn two_repos() -> (tempfile::TempDir, PathBuf, Workspace) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap().join("acme");
        for repo in ["backend", "frontend"] {
            let dir = root.join("main").join(repo);
            init_repo(&dir, "main");
            write(&dir.join("README.md"), "x\n");
            commit_all(&dir, "init");
        }
        write(&root.join(FILE_NAME), r#"{"name":"acme","repos":{"backend":{"baseBranch":"main"},"frontend":{"baseBranch":"main"}}}"#);
        let ws = load_workspace(&root).unwrap();
        (tmp, root, ws)
    }

    fn pick(repo: &str, base: Option<&str>) -> RepoChoice {
        RepoChoice { repo: repo.into(), worktree: true, base_branch: base.map(Into::into) }
    }

    /// The outcome for the backend; creating the same must agree on whether it is possible.
    fn backend(ws: &Workspace, key: &str, branch: &str, base: Option<&str>) -> RepoOutcome {
        let choices = [pick("backend", base)];
        let check = check_ticket(ws, key, branch, &choices);
        assert_eq!(check.problem, None);
        let outcome = check.repos.into_iter().next().unwrap().outcome;
        let created = create_ticket(ws, key, branch, &choices);
        assert_eq!(created.is_err(), matches!(outcome, RepoOutcome::Problem(_)), "{outcome:?} / {created:?}");
        outcome
    }

    fn text(outcome: RepoOutcome) -> String {
        match outcome {
            RepoOutcome::New => String::new(),
            RepoOutcome::Note(text) | RepoOutcome::Problem(text) => text,
        }
    }

    #[test]
    fn the_branch_and_folder_shown_are_the_ones_made() {
        let (_tmp, root, ws) = two_repos();
        let key = "LOGIN-42/login-form";
        let branch = branch_name(" feature/{ticket} ", key);
        assert_eq!(branch, "feature/LOGIN-42/login-form");
        assert_eq!(ticket_checkout(&ws, key, "backend"), root.join("LOGIN-42-login-form/backend"));
        let choices = [pick("backend", None), RepoChoice { worktree: false, ..pick("frontend", None) }];
        let check = check_ticket(&ws, key, &branch, &choices);
        assert_eq!(check, TicketCheck { problem: None, repos: vec![RepoCheck { repo: "backend".into(), outcome: RepoOutcome::New }] });
        assert!(!root.join("LOGIN-42-login-form").exists(), "checking makes nothing");

        let ticket = create_ticket(&ws, key, &branch, &choices).unwrap().ticket;
        assert_eq!(ticket.repos[0].dir, ticket_checkout(&ws, key, "backend"));
        assert_eq!(git(&ticket.repos[0].dir, &["branch", "--show-current"]), branch);
    }

    #[test]
    fn a_plain_folder_before_and_after_its_first_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let dir = base.join("app");
        init_repo(&dir, "main");
        write(&dir.join("README.md"), "x\n");
        commit_all(&dir, "init");
        let ws = load_folder_in(&dir, &base.join("home")).unwrap();
        for key in ["APP-1", "APP-2"] {
            let choices = [pick("app", None)];
            let check = check_ticket(&ws, key, key, &choices);
            assert_eq!((check.problem, &check.repos[0].outcome), (None, &RepoOutcome::New));
            let ticket = create_ticket(&ws, key, key, &choices).unwrap().ticket;
            assert_eq!(ticket.dir, ticket_checkout(&ws, key, "app"), "one repo: the folder itself");
        }
        assert!(check_ticket(&ws, "main", "x", &[pick("app", None)]).problem.is_some());
    }

    #[test]
    fn names_and_folders_that_can_not_be() {
        let (_tmp, root, ws) = two_repos();
        for key in ["", "a b", "../x", "a//b", "main", "Main"] {
            assert!(check_ticket(&ws, key, "feature/x", &[pick("backend", None)]).problem.is_some(), "{key}");
        }
        // a folder that is no worktree, and so not in the workspace's list
        std::fs::create_dir(root.join("notes")).unwrap();
        let problem = check_ticket(&ws, "Notes", "feature/Notes", &[pick("backend", None)]).problem.unwrap();
        assert!(problem.contains("already a folder Notes"), "{problem}");
        // fine as a name, but not as a branch
        for key in ["a..b", "x.lock", "x."] {
            let outcome = backend(&ws, key, &format!("feature/{key}"), None);
            assert!(text(outcome).contains("Invalid branch name"), "{key}");
        }
    }

    #[test]
    fn branches_that_are_there_already() {
        let (_tmp, root, ws) = two_repos();
        let main = root.join("main/backend");
        git(&main, &["branch", "feature/OLD-1"]);
        assert!(matches!(backend(&ws, "OLD-1", "feature/OLD-1", None), RepoOutcome::Note(text) if text.contains("exists already")));
        // now it is checked out in that worktree
        assert_eq!(text(backend(&ws, "OTHER", "feature/OLD-1", None)), "feature/OLD-1 is already checked out in OLD-1/backend.");
        assert_eq!(text(backend(&ws, "OTHER", "main", None)), "main is already checked out in main/backend.");
        // git keeps a branch in a file, so it can not be a folder too
        assert!(text(backend(&ws, "OTHER", "feature/OLD-1/more", None)).contains("next to the branch feature/OLD-1."));
        assert!(text(backend(&ws, "OTHER", "feature", None)).contains("next to the branch feature/OLD-1."));
        // only one repo has the branch: the other is not in the way
        let both = check_ticket(&ws, "OTHER", "feature/OLD-1", &[pick("backend", None), pick("frontend", None)]);
        assert!(matches!(both.repos[0].outcome, RepoOutcome::Problem(_)));
        assert_eq!(both.repos[1].outcome, RepoOutcome::New);
        // deleted by hand: git still has it
        std::fs::remove_dir_all(root.join("OLD-1")).unwrap();
        assert!(text(backend(&ws, "OLD-1", "feature/OLD-1", None)).contains("git worktree prune"));
        git(&main, &["worktree", "prune"]);
        assert!(matches!(backend(&ws, "OLD-1", "feature/OLD-1", None), RepoOutcome::Note(_)));
    }

    #[test]
    fn base_branches() {
        let (_tmp, root, ws) = two_repos();
        let main = root.join("main/backend");
        git(&main, &["branch", "develop"]);
        assert_eq!(backend(&ws, "B-1", "feature/B-1", Some("develop")), RepoOutcome::New);
        assert_eq!(backend(&ws, "B-2", "feature/B-2", Some("refs/heads/develop")), RepoOutcome::New);
        assert!(matches!(backend(&ws, "B-3", "feature/B-3", Some("nope")), RepoOutcome::Note(text) if text.contains("There is no branch nope")));
        for bad in ["refs/heads/nope", "refs/remotes/origin/main", "-x", "a b"] {
            assert!(matches!(backend(&ws, "B-4", "feature/B-4", Some(bad)), RepoOutcome::Problem(_)), "{bad}");
        }
    }

    #[test]
    fn what_only_the_remote_has_is_no_problem() {
        let (_tmp, root, ws) = two_repos();
        let main = root.join("main/backend");
        let origin = root.parent().unwrap().join("origin.git");
        git(root.parent().unwrap(), &["clone", "-q", "--bare", &main.to_string_lossy(), &origin.to_string_lossy()]);
        git(&main, &["remote", "add", "origin", &origin.to_string_lossy()]);
        // pushed by somebody else, not fetched here
        git(&origin, &["branch", "release", "main"]);
        git(&origin, &["branch", "feature/R-2", "main"]);
        assert!(text(backend(&ws, "R-1", "feature/R-1", Some("refs/remotes/origin/release"))).contains("not fetched yet"));
        git(&main, &["fetch", "-q", "origin"]);
        assert!(text(backend(&ws, "R-2", "feature/R-2", None)).contains("on origin already"));
        assert_eq!(backend(&ws, "R-3", "feature/R-3", Some("release")), RepoOutcome::New);
    }
}
