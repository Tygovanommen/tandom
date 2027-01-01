//! Name rules and workspace discovery.
//!
//! The data types: [`Workspace`], [`Ticket`], [`TicketRepo`]. Discovery only looks at the file
//! system (no git commands), so it is fast enough to run on every refresh.
//!
//! Layout, shared with the PhpStorm plugin:
//! `<ws>/.workspace.json`, `<ws>/main/<repo>/` (real clones) and `<ws>/<ticket>/<repo>/` (worktrees).
//! When `main/` is itself a git checkout the workspace has one repo, living in `main/`.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde::Serialize;

use crate::config::{WorkspaceConfig, FILE_NAME};
use crate::git::is_git_dir;

pub const MAIN: &str = "main";
/// What the place for questions without a project is called ([`load_chats`]).
const CHATS: &str = "Chats";

/// A folder with a `.workspace.json`, e.g. `~/PhpstormProjects/acme`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Workspace {
    /// Name from the config, else the folder name.
    pub name: String,
    /// The workspace folder.
    pub root: PathBuf,
    /// True when `main/` is itself the clone (one repo, no sub-folders per repo).
    pub single_repo: bool,
    /// A plain folder opened with "Open folder…" ([`load_folder`]): no `.workspace.json`. Its
    /// first ticket is the folder itself (`is_main`, named after the folder) with one repo, the
    /// folder, which need not be a git checkout. Also `single_repo`. When it is a checkout it can
    /// have tickets too; they live in [`Workspace::tickets_root`], not next to it.
    pub folder: bool,
    /// Where the tickets and the `.workspace.json` live: `root`, except for a [`folder`](Self::folder)
    /// that is a git checkout, whose tickets go in a workspace of their own that Tandom keeps for
    /// it ([`folder_tickets_root`]). Equal to `root` for a folder that can have no tickets.
    pub tickets_root: PathBuf,
    /// `main` first, then ticket folders sorted by name.
    pub tickets: Vec<Ticket>,
    /// The issue tracker's page of a ticket, `{ticket}` standing for its key
    /// (`issueUrl` in the config); see [`issue_link`].
    pub issue_url: Option<String>,
}

impl Workspace {
    /// Whether tickets can be made here: always in a workspace, in a plain folder only when it is a
    /// git checkout.
    pub fn has_tickets(&self) -> bool {
        !self.folder || self.tickets_root != self.root
    }
}

/// One folder in a workspace: `main` or a ticket such as `LOGIN-42`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Ticket {
    /// Folder name: "main" or the ticket folder.
    pub name: String,
    /// `<workspace>/<name>`. This is the cwd for Claude.
    pub dir: PathBuf,
    /// True for the `main` folder, which holds the real clones and is never finished or deleted.
    pub is_main: bool,
    /// The repos of the workspace, in config order. In a single-repo workspace: one entry whose
    /// `dir` equals the ticket `dir`.
    pub repos: Vec<TicketRepo>,
}

/// One repo inside a ticket folder.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TicketRepo {
    /// Repo name from the config, e.g. "backend".
    pub name: String,
    /// `<ticket>/<repo>` (or the ticket folder itself in a single-repo workspace).
    pub dir: PathBuf,
    pub kind: RepoKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum RepoKind {
    /// A real clone (`.git` is a folder). What `main` holds.
    Clone,
    /// A git worktree of the clone in `main` (`.git` is a file).
    Worktree,
    /// The ticket has no checkout of its own for this repo, so the clone in `main` is shown:
    /// `TicketRepo::dir` is `main/<repo>`. Nothing exists on disk in the ticket folder for it
    /// (a link `<ticket>/<repo>` that leads to `main/<repo>` is also reported like this).
    /// It is not branched for the ticket, and finishing the ticket does not touch it.
    Attached,
    /// In the config, but there is no checkout in this ticket nor in `main`. Also a
    /// `<ticket>/<repo>` that is a link to anything other than `main/<repo>`.
    Missing,
}

/// True if `name` is safe to use as a folder name for a repo or ticket:
/// `[A-Za-z0-9][A-Za-z0-9._-]*`, and never "." or "..".
pub fn is_valid_name(name: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]*$").unwrap());
    name != "." && name != ".." && re.is_match(name)
}

/// True if `key` is a ticket key: valid names separated by '/', e.g. `LOGIN-42/login-form`.
pub fn is_valid_ticket_key(key: &str) -> bool {
    key.split('/').all(is_valid_name)
}

/// The folder a ticket key gets: '/' becomes '-'.
pub fn ticket_folder_name(key: &str) -> String {
    key.replace('/', "-")
}

/// The issue key in a ticket folder's name: `LOGIN-42` for `LOGIN-42` and
/// `LOGIN-42-login-form`, `123` for `123-fix-menu` and `#123`. `None` when it has none (`main`).
pub fn issue_key(ticket: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^#?(?:([A-Za-z][A-Za-z0-9_]*-[0-9]+)|([0-9]+))(?:[^A-Za-z0-9]|$)").unwrap());
    let caps = re.captures(ticket)?;
    caps.get(1).or(caps.get(2)).map(|m| m.as_str().to_string())
}

/// The tracker page of ticket folder `ticket`: `pattern` (the workspace's `issueUrl`) with
/// `{ticket}` replaced by its [`issue_key`], or the key added at the end when the pattern has no
/// `{ticket}`. `None` for a ticket without a key, or a pattern that is not a web address.
pub fn issue_link(pattern: &str, ticket: &str) -> Option<String> {
    let pattern = pattern.trim();
    if !(pattern.starts_with("https://") || pattern.starts_with("http://")) {
        return None;
    }
    let key = issue_key(ticket)?;
    Some(if pattern.contains("{ticket}") { pattern.replace("{ticket}", &key) } else { format!("{pattern}{key}") })
}

/// Why `name` (trimmed by the caller) can not be a new workspace's name, as the dialogs say it:
/// it is empty, not a valid folder name ([`is_valid_name`]), or one of `taken` (workspace names
/// and folder names; case does not count, as on macOS).
pub fn check_workspace_name<'a>(name: &str, taken: impl IntoIterator<Item = &'a str>) -> Result<(), String> {
    if name.is_empty() {
        return Err("Give the workspace a name.".into());
    }
    if !is_valid_name(name) {
        return Err("Workspace name: use letters, digits, '-', '_' and '.', for example acme.".into());
    }
    if taken.into_iter().any(|t| t.eq_ignore_ascii_case(name)) {
        return Err(format!("A workspace called {name} already exists. Choose another name."));
    }
    Ok(())
}

/// Why `name` (trimmed by the caller) can not be a repo's name: empty, or not a valid folder name.
pub fn check_repo_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("Give the repo a name.".into());
    }
    if !is_valid_name(name) {
        return Err(format!("Repo name {name}: use letters, digits, '-', '_' and '.'."));
    }
    Ok(())
}

#[cfg(test)]
mod name_tests {
    use super::{check_repo_name, check_workspace_name, issue_key, issue_link};

    #[test]
    fn issue_keys_come_from_the_folder_name() {
        assert_eq!(issue_key("LOGIN-42").as_deref(), Some("LOGIN-42"));
        assert_eq!(issue_key("LOGIN-42-login-form").as_deref(), Some("LOGIN-42"));
        assert_eq!(issue_key("ab_c2-7.fix").as_deref(), Some("ab_c2-7"));
        assert_eq!(issue_key("123-fix-menu").as_deref(), Some("123"));
        assert_eq!(issue_key("#123").as_deref(), Some("123"));
        assert_eq!(issue_key("main"), None);
        assert_eq!(issue_key("login-form"), None);
        assert_eq!(issue_key("LOGIN-42x"), None);
    }

    #[test]
    fn issue_links_fill_in_the_key() {
        let jira = "https://acme.atlassian.net/browse/{ticket}";
        assert_eq!(issue_link(jira, "LOGIN-42-form").as_deref(), Some("https://acme.atlassian.net/browse/LOGIN-42"));
        assert_eq!(issue_link("https://github.com/acme/shop/issues/", "12-fix").as_deref(), Some("https://github.com/acme/shop/issues/12"));
        assert_eq!(issue_link(jira, "main"), None);
        assert_eq!(issue_link("javascript:alert(1)//{ticket}", "A-1"), None);
        assert_eq!(issue_link("", "A-1"), None);
    }

    #[test]
    fn workspace_names_must_be_folder_names_that_are_not_taken() {
        assert!(check_workspace_name("acme", ["shop"]).is_ok());
        assert_eq!(check_workspace_name("", []), Err("Give the workspace a name.".to_string()));
        assert!(check_workspace_name("a b", []).unwrap_err().starts_with("Workspace name: use letters"));
        assert!(check_workspace_name("..", []).is_err());
        assert_eq!(check_workspace_name("Shop", ["shop"]), Err("A workspace called Shop already exists. Choose another name.".to_string()));
    }

    #[test]
    fn repo_names_must_be_folder_names() {
        assert!(check_repo_name("api.v2_x-y").is_ok());
        assert_eq!(check_repo_name(""), Err("Give the repo a name.".to_string()));
        assert_eq!(check_repo_name("-api"), Err("Repo name -api: use letters, digits, '-', '_' and '.'.".to_string()));
        assert!(check_repo_name("a/b").is_err());
    }
}

/// Every workspace directly under `projects_dir`, sorted by name ignoring case.
/// An unreadable folder gives an empty list.
pub fn discover_workspaces(projects_dir: &Path) -> Vec<Workspace> {
    let mut out: Vec<Workspace> =
        child_dirs(projects_dir).iter().filter_map(|name| load_workspace(&projects_dir.join(name))).collect();
    out.sort_by_key(|w| w.name.to_lowercase());
    out
}

/// The workspace in folder `root`, or `None` when it has no `.workspace.json`.
/// A config that can not be read still gives a workspace, named after the folder.
pub fn load_workspace(root: &Path) -> Option<Workspace> {
    let file = root.join(FILE_NAME);
    if !file.is_file() {
        return None;
    }
    let folder = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (name, config_repos, issue_url) = match WorkspaceConfig::load(&file) {
        Ok(cfg) => {
            let issue_url = cfg.issue_url.clone().map(|u| u.trim().to_string()).filter(|u| !u.is_empty());
            (cfg.name.clone(), cfg.repos.keys().cloned().collect::<Vec<_>>(), issue_url)
        }
        Err(_) => (folder.clone(), Vec::new(), None),
    };
    let main = root.join(MAIN);
    let single_repo = is_git_dir(&main);

    let mut names = vec![MAIN.to_string()];
    names.extend(
        child_dirs(root)
            .into_iter()
            .filter(|n| n != MAIN && !n.starts_with('.') && looks_like_ticket(&root.join(n))),
    );
    let tickets = names
        .into_iter()
        .map(|ticket| {
            let dir = root.join(&ticket);
            let is_main = ticket == MAIN;
            let repos = if single_repo {
                let repo = config_repos.first().cloned().unwrap_or_else(|| name.clone());
                let kind = match (is_main, is_git_dir(&dir)) {
                    (true, _) => RepoKind::Clone,
                    (false, true) => RepoKind::Worktree,
                    (false, false) => RepoKind::Missing,
                };
                vec![TicketRepo { name: repo, dir: dir.clone(), kind }]
            } else {
                multi_repos(&config_repos, &main, &dir, is_main)
            };
            Ticket { name: ticket, dir, is_main, repos }
        })
        .collect();
    Some(Workspace { name, root: root.to_path_buf(), single_repo, folder: false, tickets_root: root.to_path_buf(), tickets, issue_url })
}

/// A folder opened on its own: its workspace when it has a `.workspace.json`, else a workspace
/// whose first ticket and one repo are the folder itself, followed by the tickets made for it
/// when it is a git checkout ([`folder_tickets_root`]). `None` when it is not a folder.
pub fn load_folder(dir: &Path) -> Option<Workspace> {
    load_folder_in(dir, &tickets_home())
}

/// [`load_folder`] with the folder workspaces under `home` instead of [`tickets_home`].
pub(crate) fn load_folder_in(dir: &Path, home: &Path) -> Option<Workspace> {
    if !dir.is_dir() {
        return None;
    }
    if let Some(ws) = load_workspace(dir) {
        return Some(ws);
    }
    let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| dir.display().to_string());
    let repo = TicketRepo { name: name.clone(), dir: dir.to_path_buf(), kind: RepoKind::Clone };
    let mut tickets = vec![Ticket { name: name.clone(), dir: dir.to_path_buf(), is_main: true, repos: vec![repo] }];
    let tickets_root = if is_git_dir(dir) { folder_tickets_root_in(dir, home) } else { dir.to_path_buf() };
    // Only when its `main` still leads to this folder: a folder moved since gets a new one.
    if tickets_root != dir && same_dir(&tickets_root.join(MAIN), dir) {
        if let Some(own) = load_workspace(&tickets_root) {
            tickets.extend(own.tickets.into_iter().filter(|t| !t.is_main).map(|mut t| {
                for r in &mut t.repos {
                    r.name = name.clone();
                }
                t
            }));
        }
    }
    Some(Workspace { name, root: dir.to_path_buf(), single_repo: true, folder: true, tickets_root, tickets, issue_url: None })
}

/// Where the agents of conversations without a project run: `~/.tandom/chats`. They need some
/// folder, and a CLI keeps its conversations per folder.
pub fn chats_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(std::env::temp_dir).join(".tandom").join("chats")
}

/// *blocking*. [`chats_dir`], made when it is not there yet, as a plain folder called Chats.
/// `None` when it can not be made.
pub fn load_chats() -> Option<Workspace> {
    load_chats_in(&chats_dir())
}

fn load_chats_in(dir: &Path) -> Option<Workspace> {
    std::fs::create_dir_all(dir).ok()?;
    let mut ws = load_folder(dir)?;
    ws.name = CHATS.to_string();
    for ticket in ws.tickets.iter_mut().filter(|ticket| ticket.is_main) {
        ticket.name = CHATS.to_string();
        for repo in &mut ticket.repos {
            repo.name = CHATS.to_string();
        }
    }
    Some(ws)
}

/// The folder that holds the workspaces Tandom keeps for the tickets of plain folders:
/// `~/.tandom/worktrees`. Not in the projects folder (they are not workspaces of their own) and
/// without spaces in the path (scripts and dev servers in a ticket run from there).
pub fn tickets_home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(std::env::temp_dir).join(".tandom").join("worktrees")
}

/// Where the tickets of plain folder `dir` go: a single-repo workspace whose `main` is a link to
/// `dir`, so making, updating and finishing tickets work as in any workspace. Named after the
/// folder plus a hash of its path, so two folders with the same name do not share one.
/// Nothing is made on disk here.
pub fn folder_tickets_root(dir: &Path) -> PathBuf {
    folder_tickets_root_in(dir, &tickets_home())
}

pub(crate) fn folder_tickets_root_in(dir: &Path, home: &Path) -> PathBuf {
    let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "folder".into());
    // FNV-1a: the same folder must give the same name in every build (std's hasher may change)
    let hash = dir.to_string_lossy().bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3));
    home.join(format!("{name}-{:08x}", hash as u32))
}

fn multi_repos(config_repos: &[String], main: &Path, dir: &Path, is_main: bool) -> Vec<TicketRepo> {
    let mut names: Vec<String> = config_repos.to_vec();
    let mut found = git_children(dir);
    if !is_main {
        found.extend(git_children(main));
    }
    for n in found {
        if !names.contains(&n) {
            names.push(n);
        }
    }
    names
        .into_iter()
        .map(|name| {
            let here = dir.join(&name);
            let in_main = main.join(&name);
            let (dir, kind) = if !is_main && here.is_symlink() {
                // A link is never a checkout of this ticket (finishing treats it as a leftover).
                // One that leads to the clone in main shows that clone; anything else is nothing.
                if is_git_dir(&in_main) && same_dir(&here, &in_main) {
                    (in_main, RepoKind::Attached)
                } else {
                    (here, RepoKind::Missing)
                }
            } else if is_git_dir(&here) {
                (here, if is_main { RepoKind::Clone } else { RepoKind::Worktree })
            } else if !is_main && is_git_dir(&in_main) {
                (in_main, RepoKind::Attached)
            } else {
                (here, RepoKind::Missing)
            };
            TicketRepo { name, dir, kind }
        })
        .collect()
}

/// True when both paths exist and lead to the same folder once links are followed.
fn same_dir(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn looks_like_ticket(dir: &Path) -> bool {
    dir.join(".idea").is_dir() || is_git_dir(dir) || !git_children(dir).is_empty()
}

/// Names of the direct child folders that are git checkouts, sorted ignoring case.
fn git_children(dir: &Path) -> Vec<String> {
    child_dirs(dir).into_iter().filter(|n| is_git_dir(&dir.join(n))).collect()
}

/// Names of the direct child folders (symlinks to folders included), sorted ignoring case.
fn child_dirs(dir: &Path) -> Vec<String> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<String> = read
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    out.sort_by_key(|n| n.to_lowercase());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    use crate::test_support::{git, init_repo};

    /// A real repo with one commit.
    fn repo(dir: &Path) {
        init_repo(dir, "main");
        git(dir, &["commit", "-q", "--allow-empty", "-m", "init"]);
    }

    fn worktree(clone: &Path, target: &Path, branch: &str) {
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        git(clone, &["worktree", "add", "-q", "-b", branch, target.to_str().unwrap()]);
    }

    fn shape(t: &Ticket) -> Vec<(String, RepoKind)> {
        t.repos.iter().map(|r| (r.name.clone(), r.kind)).collect()
    }

    fn names(ws: &Workspace) -> Vec<&str> {
        ws.tickets.iter().map(|t| t.name.as_str()).collect()
    }

    #[test]
    fn valid_names() {
        for ok in ["backend", "LOGIN-42", "a.b_c-1", "0"] {
            assert!(is_valid_name(ok), "{ok}");
        }
        for bad in ["", ".", "..", "../evil", "a/b", ".hidden", "-x", "a b", "a\\b"] {
            assert!(!is_valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn ticket_keys() {
        for ok in ["LOGIN-42", "LOGIN-42/login-form", "a/b/c"] {
            assert!(is_valid_ticket_key(ok), "{ok}");
        }
        for bad in ["", "/", "a/", "/a", "a//b", "a/../b", "a/.b", "a b"] {
            assert!(!is_valid_ticket_key(bad), "{bad}");
        }
        assert_eq!(ticket_folder_name("LOGIN-42/login-form"), "LOGIN-42-login-form");
        assert_eq!(ticket_folder_name("X-1"), "X-1");
    }

    #[test]
    fn multi_repo_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("acme");
        let main = ws.join("main");
        repo(&main.join("backend"));
        repo(&main.join("frontend"));
        repo(&main.join("extra")); // on disk, not in the config
        fs::write(ws.join(FILE_NAME), r#"{"name":"ACME","repos":{"frontend":{},"backend":{},"gone":{}}}"#).unwrap();
        worktree(&main.join("backend"), &ws.join("LOGIN-42/backend"), "feature/LOGIN-42");
        worktree(&main.join("frontend"), &ws.join("LOGIN-42/frontend"), "feature/LOGIN-42");
        worktree(&main.join("backend"), &ws.join("b-7/backend"), "feature/b-7");
        fs::create_dir_all(ws.join("idea-only/.idea")).unwrap();
        fs::create_dir_all(ws.join("notes")).unwrap(); // not a ticket
        fs::create_dir_all(ws.join(".hidden/.idea")).unwrap();
        fs::write(ws.join("file.txt"), "x").unwrap();

        let w = load_workspace(&ws).unwrap();
        assert_eq!((w.name.as_str(), w.single_repo, w.root.as_path()), ("ACME", false, ws.as_path()));
        assert_eq!(names(&w), ["main", "b-7", "idea-only", "LOGIN-42"]);
        use RepoKind::*;
        let s = |v: &[(&str, RepoKind)]| v.iter().map(|(n, k)| (n.to_string(), *k)).collect::<Vec<_>>();
        assert!(w.tickets[0].is_main && !w.tickets[1].is_main);
        assert_eq!(
            shape(&w.tickets[0]),
            s(&[("frontend", Clone), ("backend", Clone), ("gone", Missing), ("extra", Clone)])
        );
        assert_eq!(
            shape(&w.tickets[1]),
            s(&[("frontend", Attached), ("backend", Worktree), ("gone", Missing), ("extra", Attached)])
        );
        assert_eq!(
            shape(&w.tickets[3]),
            s(&[("frontend", Worktree), ("backend", Worktree), ("gone", Missing), ("extra", Attached)])
        );
        let b7 = &w.tickets[1];
        assert_eq!(b7.dir, ws.join("b-7"));
        assert_eq!(b7.repos[0].dir, main.join("frontend")); // attached: points into main
        assert_eq!(b7.repos[1].dir, ws.join("b-7/backend"));
        assert_eq!(b7.repos[2].dir, ws.join("b-7/gone"));
    }

    #[test]
    fn a_linked_repo_is_never_a_worktree() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("acme");
        let main = ws.join("main");
        repo(&main.join("backend"));
        repo(&main.join("frontend"));
        repo(&main.join("api"));
        let elsewhere = tmp.path().join("elsewhere");
        repo(&elsewhere);
        fs::write(ws.join(FILE_NAME), r#"{"repos":{"backend":{},"frontend":{},"api":{},"docs":{}}}"#).unwrap();
        let ticket = ws.join("T-1");
        worktree(&main.join("backend"), &ticket.join("backend"), "feature/T-1");
        symlink(main.join("frontend"), ticket.join("frontend")).unwrap(); // to the clone in main
        symlink(&elsewhere, ticket.join("api")).unwrap(); // to some other checkout
        symlink(ticket.join("gone"), ticket.join("docs")).unwrap(); // dangling

        let w = load_workspace(&ws).unwrap();
        let t = &w.tickets[1];
        assert_eq!(t.name, "T-1");
        let got: Vec<_> = t.repos.iter().map(|r| (r.name.as_str(), r.kind, r.dir.clone())).collect();
        assert_eq!(
            got,
            [
                ("backend", RepoKind::Worktree, ticket.join("backend")),
                ("frontend", RepoKind::Attached, main.join("frontend")),
                ("api", RepoKind::Missing, ticket.join("api")),
                ("docs", RepoKind::Missing, ticket.join("docs")),
            ]
        );
        // main itself is not affected: a clone that is linked into main still counts
        symlink(&elsewhere, main.join("docs")).unwrap();
        let w = load_workspace(&ws).unwrap();
        assert_eq!(w.tickets[0].repos[3].kind, RepoKind::Clone);
        assert_eq!(w.tickets[1].repos[3].kind, RepoKind::Missing); // the ticket's own link still dangles
    }

    #[test]
    fn single_repo_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("chat");
        repo(&ws.join("main"));
        fs::write(ws.join(FILE_NAME), r#"{"repos":{"site":{}}}"#).unwrap();
        worktree(&ws.join("main"), &ws.join("FIX-3"), "feature/FIX-3");
        fs::create_dir_all(ws.join("old/.idea")).unwrap();

        let w = load_workspace(&ws).unwrap();
        assert!(w.single_repo);
        assert_eq!(w.name, "chat");
        assert_eq!(names(&w), ["main", "FIX-3", "old"]);
        let kinds: Vec<_> = w.tickets.iter().map(|t| t.repos[0].kind).collect();
        assert_eq!(kinds, [RepoKind::Clone, RepoKind::Worktree, RepoKind::Missing]);
        for t in &w.tickets {
            assert_eq!(t.repos.len(), 1);
            assert_eq!((t.repos[0].name.as_str(), &t.repos[0].dir), ("site", &t.dir));
        }

        // without repos in the config the repo is named after the workspace
        fs::write(ws.join(FILE_NAME), "{}").unwrap();
        assert_eq!(load_workspace(&ws).unwrap().tickets[0].repos[0].name, "chat");
    }

    #[test]
    fn discovery_sorts_and_survives_bad_config() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path();
        for ws in ["zeta", "Alpha", "broken"] {
            fs::create_dir_all(p.join(ws).join("main/api/.git")).unwrap();
        }
        fs::write(p.join("zeta").join(FILE_NAME), r#"{"repos":{"api":{}}}"#).unwrap();
        fs::write(p.join("Alpha").join(FILE_NAME), "{}").unwrap();
        fs::write(p.join("broken").join(FILE_NAME), "{ not json").unwrap();
        fs::create_dir_all(p.join("plain-folder/main")).unwrap();
        fs::write(p.join(FILE_NAME), "{}").unwrap(); // the projects folder itself is not a workspace

        let found = discover_workspaces(p);
        assert_eq!(found.iter().map(|w| w.name.as_str()).collect::<Vec<_>>(), ["Alpha", "broken", "zeta"]);
        let broken = &found[1];
        assert_eq!(shape(&broken.tickets[0]), [("api".to_string(), RepoKind::Clone)]);
        assert!(load_workspace(&p.join("plain-folder")).is_none());
        assert!(discover_workspaces(&p.join("nope")).is_empty());
    }

    #[test]
    fn chats_is_a_folder_made_when_needed() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(".tandom").join("chats");
        let w = load_chats_in(&dir).unwrap();
        assert!(dir.is_dir() && w.folder && !w.has_tickets());
        assert_eq!((w.name.as_str(), w.root.as_path()), ("Chats", dir.as_path()));
        assert_eq!((w.tickets[0].name.as_str(), w.tickets[0].dir.as_path()), ("Chats", dir.as_path()));
        // again, with a file an agent left there
        fs::write(dir.join("list.md"), "x").unwrap();
        assert_eq!(load_chats_in(&dir), Some(w));
        // a file in the way
        fs::write(tmp.path().join("file"), "x").unwrap();
        assert_eq!(load_chats_in(&tmp.path().join("file")), None);
    }

    #[test]
    fn a_plain_folder_is_one_ticket_with_one_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("notes");
        fs::create_dir_all(dir.join("sub")).unwrap();
        let w = load_folder(&dir).unwrap();
        assert!(w.folder && w.single_repo);
        assert_eq!((w.name.as_str(), w.root.as_path()), ("notes", dir.as_path()));
        assert_eq!(w.tickets.len(), 1);
        let t = &w.tickets[0];
        assert!(t.is_main);
        assert_eq!((t.name.as_str(), t.dir.as_path()), ("notes", dir.as_path()));
        assert_eq!(shape(t), [("notes".to_string(), RepoKind::Clone)]);
        assert_eq!(t.repos[0].dir, dir);

        // a git checkout is opened the same way
        let repo_dir = tmp.path().join("site");
        repo(&repo_dir);
        assert!(load_folder(&repo_dir).unwrap().folder);

        // a folder with a .workspace.json is that workspace, wherever it is
        let ws = tmp.path().join("acme");
        repo(&ws.join("main/api"));
        fs::write(ws.join(FILE_NAME), r#"{"name":"ACME","repos":{"api":{}}}"#).unwrap();
        let w = load_folder(&ws).unwrap();
        assert!(!w.folder);
        assert_eq!((w.name.as_str(), w.tickets[0].dir.clone()), ("ACME", ws.join("main")));

        assert!(load_folder(&tmp.path().join("nope")).is_none());
        fs::write(tmp.path().join("file.txt"), "x").unwrap();
        assert!(load_folder(&tmp.path().join("file.txt")).is_none());
    }

    #[test]
    fn workspace_without_main_still_lists_main() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join(FILE_NAME), r#"{"name":"new","repos":{"api":{}}}"#).unwrap();
        let w = load_workspace(tmp.path()).unwrap();
        assert_eq!(names(&w), ["main"]);
        assert_eq!(shape(&w.tickets[0]), [("api".to_string(), RepoKind::Missing)]);
    }
}
