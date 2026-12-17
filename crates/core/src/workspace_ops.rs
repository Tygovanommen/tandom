//! Creating a workspace, and adding repos to one: clone a URL, or adopt a clone that is already
//! on disk by moving it into `main/`. Ported from the plugin's WorkspaceOps (`createWorkspace`,
//! `moveAsideForWorkspace`, `addRepoByClone`, `adoptRepo`, `newRepoTarget`, `registerRepo`,
//! `detectDefaultBranch`). Undo Workspace is not ported, but `adoptedFrom` is written the same
//! way, so the plugin's Undo Workspace can still move an adopted clone back.
//!
//! Layout: one repo goes in `main/` itself (a single-repo workspace); with more, each gets
//! `main/<name>`. A single-repo workspace can not take a second repo.
//!
//! Guards, as in the plugin: names must be valid folder names; an existing workspace or a folder
//! with something in it is never used; a link, a worktree, a folder that is not a git checkout,
//! and a checkout that belongs to another workspace are never adopted.
//!
//! All or nothing: when a step fails, what this call made is undone (clones deleted, adopted
//! folders moved back to where they were, links and config entries removed, the folders it made
//! removed when empty). Nothing that was there before is ever deleted.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::{self, RepoConfig, WorkspaceConfig, DEFAULT_BRANCH_PATTERN, FILE_NAME};
use crate::copy::{self, exists_no_follow, remove_link};
use crate::git;
use crate::links::{self, normalize, LinkScope};
use crate::model::{is_valid_name, MAIN};
use crate::ops::Log;

/// One repo for a new workspace (or for [`add_repos`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewRepo {
    /// `git clone <url>` into the workspace.
    Clone { name: String, url: String },
    /// Move the existing clone at `path` into the workspace. Its worktrees keep working
    /// (`git worktree repair`); its old path is saved as `adoptedFrom` in `.workspace.json`.
    Adopt { name: String, path: PathBuf },
}

impl NewRepo {
    /// The repo's name in the workspace: its folder `main/<name>` and its key in the config.
    pub fn name(&self) -> &str {
        match self {
            NewRepo::Clone { name, .. } | NewRepo::Adopt { name, .. } => name,
        }
    }
}

/// What a repo field holds: a git URL or an existing folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoSource {
    Url(String),
    /// Absolute, `~` expanded. The folder existed when the text was read.
    Folder(PathBuf),
}

/// Reads what the user typed in a repo field, like the plugin does: `https://…`, `ssh://…`,
/// `git@host:org/repo` and `user@host:path` are URLs; otherwise an existing folder (`~/` is the
/// home folder; absolute paths only) is a folder, except a bare repository, which is cloned
/// like a URL; otherwise text ending in `.git` is a URL. `None`: empty, or neither.
pub fn parse_source(text: &str) -> Option<RepoSource> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if looks_like_url(text) {
        return Some(RepoSource::Url(text.to_string()));
    }
    let expanded = match text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\")) {
        Some(rest) => dirs::home_dir().map(|home| home.join(rest)),
        None if text == "~" => dirs::home_dir(),
        None => Some(PathBuf::from(text)),
    };
    // only absolute paths: the app's working folder means nothing to the user
    if let Some(path) = expanded.filter(|p| p.is_absolute()) {
        let path = normalize(&path);
        if path.is_dir() {
            // a bare repository (a local "remote") is cloned, not moved
            if !git::is_git_dir(&path) && path.join("HEAD").is_file() && path.join("objects").is_dir() {
                return Some(RepoSource::Url(path.to_string_lossy().into_owned()));
            }
            return Some(RepoSource::Folder(path));
        }
    }
    text.ends_with(".git").then(|| RepoSource::Url(text.to_string()))
}

fn looks_like_url(text: &str) -> bool {
    if text.contains("://") || text.starts_with("git@") {
        return true;
    }
    // scp-like "user@host:path"
    match (text.find('@'), text.find(':')) {
        (Some(at), Some(colon)) => at > 0 && colon > at + 1 && !text[..colon].contains(['/', '\\']),
        _ => false,
    }
}

/// Names suggested for a source: the workspace and the repo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuggestedNames {
    pub workspace: String,
    pub repo: String,
}

/// Names for a URL or folder, as the plugin suggests them: `…/billebly-api.git` gives workspace
/// `billebly` and repo `api` (split at the last '-' or '_'); without one both are the whole
/// name. Characters a folder name can not have become '-'. Empty strings when nothing is usable.
pub fn suggest_names(source: &str) -> SuggestedNames {
    let base = source_base_name(source);
    let cut = base.rfind(['-', '_']).filter(|&cut| cut > 0 && cut < base.len() - 1);
    match cut {
        Some(cut) => SuggestedNames { workspace: base[..cut].to_string(), repo: base[cut + 1..].to_string() },
        None => SuggestedNames { workspace: base.clone(), repo: base },
    }
}

/// The last part of a URL or path, without `.git`, made into a valid name (or empty).
fn source_base_name(source: &str) -> String {
    let trimmed = source.trim().trim_end_matches(['/', '\\']);
    let last = trimmed.rsplit(['/', '\\', ':']).next().unwrap_or("");
    let last = last.strip_suffix(".git").unwrap_or(last);
    let mut out = String::new();
    for c in last.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_start_matches(|c: char| !c.is_ascii_alphanumeric()).trim_end_matches('-').to_string();
    if is_valid_name(&out) {
        out
    } else {
        String::new()
    }
}

// ---------------------------------------------------------------------------------------------
// Checks
// ---------------------------------------------------------------------------------------------

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).map(|m| m.file_type().is_symlink()).unwrap_or(false)
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).map(|m| m.file_type().is_dir()).unwrap_or(false)
}

fn is_empty_dir(dir: &Path) -> bool {
    is_real_dir(dir) && fs::read_dir(dir).map(|mut entries| entries.next().is_none()).unwrap_or(false)
}

fn is_workspace_root(dir: &Path) -> bool {
    dir.join(FILE_NAME).is_file()
}

/// True if `parent` has an entry called `name` in another letter case only.
fn exists_other_case(parent: &Path, name: &str) -> bool {
    let wanted = name.to_lowercase();
    match fs::read_dir(parent) {
        Ok(entries) => entries.flatten().any(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n != name && n.to_lowercase() == wanted
        }),
        Err(_) => false,
    }
}

/// Both are the same real folder (also when only the letter case differs on macOS), neither a link.
pub fn is_same_folder(a: &Path, b: &Path) -> bool {
    if is_symlink(a) || is_symlink(b) || !a.is_dir() || !b.is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (fs::metadata(a), fs::metadata(b)) {
            (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        match (fs::canonicalize(a), fs::canonicalize(b)) {
            (Ok(x), Ok(y)) => x.to_string_lossy().to_lowercase() == y.to_string_lossy().to_lowercase(),
            _ => false,
        }
    }
}

/// The name of the workspace that contains `path` (a ticket folder, a repo inside one, ...).
fn containing_workspace(path: &Path) -> Option<String> {
    let mut p = Some(path);
    for _ in 0..4 {
        let dir = p?;
        if is_workspace_root(dir) {
            let name = WorkspaceConfig::load(&dir.join(FILE_NAME))
                .map(|c| c.name)
                .unwrap_or_else(|_| dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
            return Some(name);
        }
        p = dir.parent();
    }
    None
}

/// Refuses what must never be moved: a link, a folder that is not a clone, a worktree, and a
/// checkout of another workspace (moving it would break that workspace's worktrees).
pub fn check_adoptable(source: &Path) -> Result<(), String> {
    if is_symlink(source) {
        return Err(format!("{} is a link; adopt the folder it points to", source.display()));
    }
    if !source.is_dir() {
        return Err(format!("{} is not a folder", source.display()));
    }
    if !git::is_git_dir(source) {
        return Err(format!("{} is not a git checkout", source.display()));
    }
    if fs::symlink_metadata(source.join(".git")).map(|m| !m.file_type().is_dir()).unwrap_or(true) {
        return Err(format!("{} is itself a worktree; adopt the main clone instead", source.display()));
    }
    if let Some(owner) = containing_workspace(source) {
        return Err(format!("{} belongs to workspace {owner}; clone it by URL instead", source.display()));
    }
    Ok(())
}

/// A repo that passed the checks.
#[derive(Debug, Clone)]
struct Prepared {
    key: String,
    source: Source,
}

#[derive(Debug, Clone)]
enum Source {
    Url(String),
    /// `path`: where it is now; `came_from`: where the user had it (differs once moved aside).
    Folder { path: PathBuf, came_from: PathBuf },
}

/// Checks names and sources before anything is touched. `root` is the workspace folder (it may
/// not exist yet); `existing` are the repo names it already has.
fn prepare(repos: &[NewRepo], root: &Path, existing: &[String]) -> Result<Vec<Prepared>, String> {
    let mut out: Vec<Prepared> = Vec::new();
    for repo in repos {
        let key = repo.name().trim().to_string();
        if !is_valid_name(&key) {
            return Err(if key.is_empty() {
                "A repo has no name".to_string()
            } else {
                format!("Invalid repo name: {key}. Use letters, digits, '.', '-' and '_'.")
            });
        }
        if existing.iter().any(|k| k.eq_ignore_ascii_case(&key)) {
            return Err(format!("The workspace already has a repo called {key}"));
        }
        if out.iter().any(|p| p.key.eq_ignore_ascii_case(&key)) {
            return Err(format!("There are two repos called {key}"));
        }
        let source = match repo {
            NewRepo::Clone { url, .. } => {
                let url = url.trim();
                if url.is_empty() {
                    return Err(format!("{key}: no URL to clone"));
                }
                if url.starts_with('-') || url.contains(['\n', '\r']) {
                    return Err(format!("{key}: invalid URL {url}"));
                }
                Source::Url(url.to_string())
            }
            NewRepo::Adopt { path, .. } => {
                let source = normalize(path);
                check_adoptable(&source).map_err(|e| format!("{key}: {e}"))?;
                if root.starts_with(&source) && source != root {
                    return Err(format!("{key}: can't move {} into a folder inside it", source.display()));
                }
                let twice = out.iter().any(|p| matches!(&p.source, Source::Folder { path, .. } if is_same_folder(path, &source)));
                if twice {
                    return Err(format!("{} is chosen twice", source.display()));
                }
                Source::Folder { path: source.clone(), came_from: source }
            }
        };
        out.push(Prepared { key, source });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Undo
// ---------------------------------------------------------------------------------------------

/// What this call made, to take back when a later step fails.
#[derive(Default)]
struct Undo {
    /// The workspace folder, when this call made it.
    root: Option<PathBuf>,
    /// `main/`, when this call made it.
    main: Option<PathBuf>,
    /// `.workspace.json`, when this call wrote it (create); else entries are restored.
    config_file: Option<PathBuf>,
    /// Config entries changed in an existing workspace: key and what was there before.
    config_entries: Vec<(PathBuf, String, Option<RepoConfig>)>,
    /// Folders `git clone` made.
    cloned: Vec<PathBuf>,
    /// Adopted clones: where they are now, where they came from.
    adopted: Vec<(PathBuf, PathBuf)>,
    /// The checkout renamed to make room for the workspace folder: where it is, where it was.
    moved_aside: Option<(PathBuf, PathBuf)>,
    /// Links made next to the workspace.
    links: Vec<PathBuf>,
}

impl Undo {
    /// Undoes everything, last step first. Returns what could not be undone, one sentence each.
    fn rollback(self) -> Vec<String> {
        let mut problems = Vec::new();
        for link in self.links.iter().rev() {
            if is_symlink(link) {
                if let Err(e) = remove_link(link) {
                    problems.push(format!("could not remove link {}: {e}", link.display()));
                }
            }
        }
        // The user's clones go back first, so nothing of theirs is inside what is deleted next.
        let mut user_data_inside = false;
        for (now, from) in self.adopted.iter().rev() {
            if exists_no_follow(from) {
                problems.push(format!("{} is still at {} ({} is taken)", from.display(), now.display(), from.display()));
                user_data_inside = true;
                continue;
            }
            match fs::rename(now, from) {
                Ok(()) => {
                    let _ = git::run(from, &["worktree", "repair"]);
                }
                Err(e) => {
                    problems.push(format!("could not move {} back to {}: {e}", now.display(), from.display()));
                    user_data_inside = true;
                }
            }
        }
        if !user_data_inside {
            for dir in self.cloned.iter().rev() {
                if let Err(e) = copy::delete_recursively(dir) {
                    problems.push(e);
                }
            }
        }
        for (file, key, before) in self.config_entries.iter().rev() {
            let restored = config::update(file, |c| {
                match before {
                    Some(rc) => c.repos.insert(key.clone(), rc.clone()),
                    None => c.repos.remove(key),
                }
                true
            });
            if let Err(e) = restored {
                problems.push(format!("could not remove {key} from {}: {e}", file.display()));
            }
        }
        if let Some(file) = &self.config_file {
            let _ = fs::remove_file(file.with_file_name(format!("{FILE_NAME}.tmp")));
            if let Err(e) = fs::remove_file(file) {
                if e.kind() != io::ErrorKind::NotFound {
                    problems.push(format!("could not remove {}: {e}", file.display()));
                }
            }
        }
        // Only empty folders are removed: anything left in them stays.
        for dir in [&self.main, &self.root].into_iter().flatten() {
            if let Err(e) = fs::remove_dir(dir) {
                if e.kind() != io::ErrorKind::NotFound {
                    problems.push(format!("left {} in place: {e}", dir.display()));
                }
            }
        }
        if let Some((aside, original)) = &self.moved_aside {
            if exists_no_follow(original) {
                problems.push(format!("{} is still at {}", original.display(), aside.display()));
            } else if let Err(e) = fs::rename(aside, original) {
                problems.push(format!("could not move {} back to {}: {e}", aside.display(), original.display()));
            } else {
                let _ = git::run(original, &["worktree", "repair"]);
            }
        }
        problems
    }

    /// `error`, plus what could not be undone.
    fn fail(self, error: String) -> String {
        let problems = self.rollback();
        if problems.is_empty() {
            format!("{error}. Nothing was changed.")
        } else {
            format!("{error}. Not everything could be undone: {}.", problems.join("; "))
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Create
// ---------------------------------------------------------------------------------------------

/// Creates workspace `name` in `projects_dir` with `repos`, see the module docs. Returns the
/// workspace folder (`projects_dir/name`). Progress goes to `log.step`, warnings (a link that
/// could not be made, a failed `git worktree repair`) to `log.warn`.
pub fn create_workspace_logged(
    projects_dir: &Path,
    name: &str,
    repos: &[NewRepo],
    log: &mut dyn Log,
) -> Result<PathBuf, String> {
    let name = name.trim();
    if !is_valid_name(name) {
        return Err(if name.is_empty() {
            "The workspace has no name".to_string()
        } else {
            format!("Invalid workspace name: {name}. Use letters, digits, '.', '-' and '_'.")
        });
    }
    let parent = normalize(projects_dir);
    if !parent.is_dir() {
        return Err(format!("The projects folder {} does not exist", parent.display()));
    }
    let root = parent.join(name);
    if is_workspace_root(&root) {
        return Err(format!("{} already is a workspace", root.display()));
    }
    let mut prepared = prepare(repos, &root, &[])?;
    let single = prepared.len() == 1;

    // A clone that is to be adopted may be the folder the workspace gets (workspace "example"
    // made from ~/PhpstormProjects/example): it is renamed aside first.
    let aside_ix = prepared
        .iter()
        .position(|p| matches!(&p.source, Source::Folder { path, .. } if is_same_folder(&root, path)));
    if aside_ix.is_none() {
        if exists_no_follow(&root) && !is_empty_dir(&root) {
            return Err(format!("{} already exists and is not empty", root.display()));
        }
        if !exists_no_follow(&root) && exists_other_case(&parent, name) {
            return Err(format!("{} already has a folder called {name} in another letter case", parent.display()));
        }
    }

    let mut undo = Undo::default();
    let config_file = root.join(FILE_NAME);
    let made = (|| -> Result<(), String> {
        if let Some(ix) = aside_ix {
            if let Source::Folder { path, came_from } = &mut prepared[ix].source {
                let aside = aside_path(path);
                log.step(&format!("Moving {} aside to make room for the workspace", file_name(path)));
                fs::rename(&*path, &aside).map_err(|e| format!("Could not move {} aside: {e}", path.display()))?;
                undo.moved_aside = Some((aside.clone(), came_from.clone()));
                *path = aside;
            }
        }
        if !exists_no_follow(&root) {
            fs::create_dir(&root).map_err(|e| format!("Could not create {}: {e}", root.display()))?;
            undo.root = Some(root.clone());
        }
        let main = root.join(MAIN);
        fs::create_dir(&main).map_err(|e| format!("Could not create {}: {e}", main.display()))?;
        undo.main = Some(main);
        let cfg = WorkspaceConfig {
            name: name.to_string(),
            branch_pattern: DEFAULT_BRANCH_PATTERN.to_string(),
            repos: Default::default(),
            tickets: Default::default(),
            extra: Default::default(),
        };
        undo.config_file = Some(config_file.clone());
        cfg.save(&config_file)?;
        let target = Target { root: &root, name, single, config_file: &config_file, track_config: false };
        for repo in &prepared {
            add_one(&target, repo, &mut undo, log)?;
        }
        Ok(())
    })();
    match made {
        Ok(()) => Ok(projects_dir.join(name)),
        Err(error) => Err(undo.fail(error)),
    }
}

/// Adds `repos` to the workspace in `root`, each in `main/<name>`. Refused for a single-repo
/// workspace. All or nothing, like [`create_workspace_logged`].
pub fn add_repos_logged(root: &Path, repos: &[NewRepo], log: &mut dyn Log) -> Result<(), String> {
    let root = normalize(root);
    let config_file = root.join(FILE_NAME);
    let cfg = WorkspaceConfig::load(&config_file)?;
    let main = root.join(MAIN);
    if git::is_git_dir(&main) {
        return Err(format!("{} has its one repo in main/ itself; other repos can't be added to it", cfg.name));
    }
    if repos.is_empty() {
        return Err("Choose at least one repo".to_string());
    }
    let mut existing: Vec<String> = cfg.repos.keys().cloned().collect();
    if let Ok(entries) = fs::read_dir(&main) {
        existing.extend(entries.flatten().map(|e| e.file_name().to_string_lossy().into_owned()));
    }
    let prepared = prepare(repos, &root, &existing)?;
    let mut undo = Undo::default();
    let made = (|| -> Result<(), String> {
        if !exists_no_follow(&main) {
            fs::create_dir(&main).map_err(|e| format!("Could not create {}: {e}", main.display()))?;
            undo.main = Some(main.clone());
        }
        let target = Target { root: &root, name: &cfg.name, single: false, config_file: &config_file, track_config: true };
        for repo in &prepared {
            add_one(&target, repo, &mut undo, log)?;
        }
        Ok(())
    })();
    made.map_err(|error| undo.fail(error))
}

/// The workspace a repo is added to.
struct Target<'a> {
    root: &'a Path,
    /// The workspace's name: the prefix of its links.
    name: &'a str,
    /// The repo goes in `main/` itself.
    single: bool,
    config_file: &'a Path,
    /// Remember config entries to restore on failure (an existing workspace).
    track_config: bool,
}

/// Clones or moves one repo into the workspace, registers it and links it.
fn add_one(ws: &Target, repo: &Prepared, undo: &mut Undo, log: &mut dyn Log) -> Result<(), String> {
    let key = repo.key.as_str();
    let main = ws.root.join(MAIN);
    let target = if ws.single { main.clone() } else { main.join(key) };
    if ws.single {
        if !is_empty_dir(&main) {
            return Err("main/ is not empty; give the repo a name to put it in main/<name>".to_string());
        }
    } else if exists_no_follow(&target) || exists_other_case(&main, key) {
        return Err(format!("{MAIN}/{key} already exists"));
    }

    let (url, adopted_from) = match &repo.source {
        Source::Url(url) => {
            log.step(&format!("Cloning {url}"));
            // also a half-finished clone goes on failure; in main/ itself the folder was empty
            undo.cloned.push(target.clone());
            let leaf = file_name(&target);
            let parent = target.parent().unwrap_or(ws.root);
            let cloned = git::run_timeout(parent, git::CLONE_TIMEOUT, &["clone", "--", url, &leaf]);
            if !cloned.ok() {
                let message = cloned.message();
                let why: Vec<&str> = message.lines().filter(|l| !l.starts_with("Cloning into")).collect();
                let why = if why.is_empty() { "git exited with an error".to_string() } else { why.join(" ") };
                return Err(format!("{key}: git clone failed: {why}"));
            }
            (Some(url.clone()), None)
        }
        Source::Folder { path, came_from } => {
            check_adoptable(path).map_err(|e| format!("{key}: {e}"))?;
            log.step(&format!("Moving {} to {}", file_name(path), rel(ws.root, &target)));
            if ws.single {
                // the empty main/ made for it (checked above)
                fs::remove_dir(&target).map_err(|e| format!("Could not replace {}: {e}", target.display()))?;
            }
            if let Err(e) = fs::rename(path, &target) {
                if ws.single {
                    let _ = fs::create_dir(&target);
                }
                let hint = if e.kind() == io::ErrorKind::CrossesDevices { "; it is on another disk, clone it by URL instead" } else { "" };
                return Err(format!("Could not move {} to {}: {e}{hint}", path.display(), target.display()));
            }
            undo.adopted.push((target.clone(), path.clone()));
            let repair = git::run(&target, &["worktree", "repair"]);
            if !repair.ok() {
                log.warn(&format!("{key}: git worktree repair: {}", repair.message()));
            }
            let origin = git::run(&target, &["remote", "get-url", "origin"]);
            (origin.ok().then(|| origin.out()).filter(|u| !u.is_empty()), Some(came_from.clone()))
        }
    };

    register(ws, key, &target, url, adopted_from, undo)?;

    // An adopted clone's link usually lands on its old path (klant-x-backend), so tools that
    // knew that path keep working.
    let scope = LinkScope { root: ws.root, name: ws.name, single_repo: ws.single };
    let made = links::create(&scope, MAIN, key, &mut |warning| log.warn(&warning));
    if let (Some(link), Some(dir)) = (made, links::links_dir(&scope)) {
        undo.links.push(dir.join(link));
    }
    Ok(())
}

/// Writes the repo's entry in `.workspace.json`, re-reading the file first.
fn register(
    ws: &Target,
    key: &str,
    checkout: &Path,
    url: Option<String>,
    adopted_from: Option<PathBuf>,
    undo: &mut Undo,
) -> Result<(), String> {
    let base = detect_default_branch(checkout);
    if ws.track_config {
        let before = WorkspaceConfig::load(ws.config_file)?.repos.get(key).cloned();
        undo.config_entries.push((ws.config_file.to_path_buf(), key.to_string(), before));
    }
    config::update(ws.config_file, |c| {
        let rc = c.repos.entry(key.to_string());
        rc.url = url;
        if let Some(from) = &adopted_from {
            rc.adopted_from = Some(from.display().to_string());
        }
        if rc.base_branch.as_deref().is_none_or(|b| b.trim().is_empty()) {
            rc.base_branch = Some(base);
        }
        true
    })?;
    Ok(())
}

/// The remote's default branch: origin/HEAD, else asked from the remote, else main / master /
/// develop if one exists, else the branch checked out, else "main".
pub fn detect_default_branch(checkout: &Path) -> String {
    let head = git::run(checkout, &["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"]);
    if head.ok() {
        if let Some(branch) = head.out().strip_prefix("origin/") {
            return branch.to_string();
        }
    }
    if git::remotes(checkout).iter().any(|r| r == "origin") {
        let ls = git::run_timeout(checkout, Duration::from_secs(20), &["ls-remote", "--symref", "origin", "HEAD"]);
        if ls.ok() {
            for line in ls.out().lines() {
                // "ref: refs/heads/main<TAB>HEAD"
                if let Some(rest) = line.strip_prefix("ref: refs/heads/") {
                    if let Some(branch) = rest.split_whitespace().next() {
                        return branch.to_string();
                    }
                }
            }
        }
    }
    for candidate in ["main", "master", "develop"] {
        if git::ref_exists(checkout, &format!("refs/remotes/origin/{candidate}"))
            || git::ref_exists(checkout, &format!("refs/heads/{candidate}"))
        {
            return candidate.to_string();
        }
    }
    let current = git::run(checkout, &["branch", "--show-current"]);
    if current.ok() && !current.out().is_empty() {
        return current.out();
    }
    "main".to_string()
}

/// `<path>.moving`, or `.moving-2`, ... when that is taken.
fn aside_path(path: &Path) -> PathBuf {
    let name = file_name(path);
    let mut aside = path.with_file_name(format!("{name}.moving"));
    let mut i = 2;
    while exists_no_follow(&aside) {
        aside = path.with_file_name(format!("{name}.moving-{i}"));
        i += 1;
    }
    aside
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn rel(root: &Path, path: &Path) -> String {
    path.strip_prefix(root).unwrap_or(path).display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::CollectLog;
    use serde_json::Value;

    fn git(dir: &Path, args: &[&str]) -> String {
        let r = git::run(dir, args);
        assert!(r.ok(), "git {args:?} in {}: {}", dir.display(), r.message());
        r.out()
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// A local bare repo with one commit on `branch`: the "origin".
    fn bare_repo(base: &Path, name: &str, branch: &str) -> PathBuf {
        let seed = base.join(format!("{name}-seed"));
        fs::create_dir_all(&seed).unwrap();
        git(&seed, &["init", "-q", "-b", branch]);
        write(&seed.join("README.md"), &format!("# {name}\n"));
        git(&seed, &["add", "-A"]);
        git(&seed, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "init"]);
        let bare = base.join(format!("{name}.git"));
        git(base, &["clone", "-q", "--bare", &seed.to_string_lossy(), &bare.to_string_lossy()]);
        bare
    }

    fn clone_to(remote: &Path, target: &Path) {
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        git(target.parent().unwrap(), &["clone", "-q", &remote.to_string_lossy(), &target.to_string_lossy()]);
    }

    /// `<tmp>/remotes/{backend (develop), frontend (main)}.git` and an empty projects folder `<tmp>/p`.
    struct Fx {
        _tmp: tempfile::TempDir,
        base: PathBuf,
        projects: PathBuf,
        backend: PathBuf,
        frontend: PathBuf,
    }

    fn fixture() -> Fx {
        let tmp = tempfile::tempdir().unwrap();
        // canonical, so paths compare equal on macOS (/var is a link to /private/var)
        let base = fs::canonicalize(tmp.path()).unwrap();
        let remotes = base.join("remotes");
        fs::create_dir_all(&remotes).unwrap();
        let backend = bare_repo(&remotes, "backend", "develop");
        let frontend = bare_repo(&remotes, "frontend", "main");
        let projects = base.join("p");
        fs::create_dir_all(&projects).unwrap();
        Fx { _tmp: tmp, base, projects, backend, frontend }
    }

    fn url(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    fn config(root: &Path) -> Value {
        serde_json::from_str(&fs::read_to_string(root.join(FILE_NAME)).unwrap()).unwrap()
    }

    fn listing(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    fn link_target(link: &Path) -> PathBuf {
        links::resolve(link).unwrap()
    }

    fn clone_repo(name: &str, url: &Path) -> NewRepo {
        NewRepo::Clone { name: name.into(), url: url.to_string_lossy().into_owned() }
    }

    fn adopt(name: &str, path: &Path) -> NewRepo {
        NewRepo::Adopt { name: name.into(), path: path.to_path_buf() }
    }

    #[test]
    fn create_with_two_clones() {
        let fx = fixture();
        let mut log = CollectLog::default();
        let repos = [clone_repo("backend", &fx.backend), clone_repo("frontend", &fx.frontend)];
        let root = create_workspace_logged(&fx.projects, "acme", &repos, &mut log).unwrap();
        assert_eq!(root, fx.projects.join("acme"));
        assert!(log.warnings.is_empty(), "{:?}", log.warnings);
        assert_eq!(log.steps.len(), 2);
        assert!(log.steps[0].starts_with("Cloning "));
        assert_eq!(git(&root.join("main/backend"), &["branch", "--show-current"]), "develop");
        assert_eq!(git(&root.join("main/frontend"), &["branch", "--show-current"]), "main");

        let cfg = config(&root);
        assert_eq!(cfg["name"], "acme");
        assert_eq!(cfg["branchPattern"], DEFAULT_BRANCH_PATTERN);
        assert_eq!(cfg["repos"]["backend"]["url"], url(&fx.backend));
        assert_eq!(cfg["repos"]["backend"]["baseBranch"], "develop");
        assert_eq!(cfg["repos"]["frontend"]["baseBranch"], "main");
        assert_eq!(cfg["repos"]["frontend"]["copy"][0], ".env");
        assert!(cfg["repos"]["backend"].get("adoptedFrom").is_none());
        let keys: Vec<&String> = cfg["repos"].as_object().unwrap().keys().collect();
        assert_eq!(keys, ["backend", "frontend"]);

        assert_eq!(link_target(&fx.projects.join("acme-backend")), root.join("main/backend"));
        assert_eq!(link_target(&fx.projects.join("acme-frontend")), root.join("main/frontend"));

        let ws = crate::model::load_workspace(&root).unwrap();
        assert!(!ws.single_repo);
        let kinds: Vec<_> = ws.tickets[0].repos.iter().map(|r| (r.name.as_str(), r.kind)).collect();
        assert_eq!(kinds, [("backend", crate::api::RepoKind::Clone), ("frontend", crate::api::RepoKind::Clone)]);
    }

    #[test]
    fn one_repo_goes_in_main_itself() {
        let fx = fixture();
        let root = create_workspace_logged(&fx.projects, "solo", &[clone_repo("site", &fx.frontend)], &mut CollectLog::default()).unwrap();
        assert!(root.join("main/.git").is_dir());
        assert!(root.join("main/README.md").is_file());
        assert_eq!(config(&root)["repos"]["site"]["baseBranch"], "main");
        assert_eq!(link_target(&fx.projects.join("solo-main")), root.join("main"));
        let ws = crate::model::load_workspace(&root).unwrap();
        assert!(ws.single_repo);
        assert_eq!(ws.tickets[0].repos[0].name, "site");
    }

    #[test]
    fn an_empty_workspace_and_an_existing_empty_folder() {
        let fx = fixture();
        fs::create_dir(fx.projects.join("empty")).unwrap();
        let root = create_workspace_logged(&fx.projects, "empty", &[], &mut CollectLog::default()).unwrap();
        assert!(is_empty_dir(&root.join("main")));
        assert_eq!(config(&root)["name"], "empty");
    }

    #[test]
    fn adopt_moves_the_clone_and_keeps_its_worktrees() {
        let fx = fixture();
        let old = fx.projects.join("shop-backend");
        clone_to(&fx.backend, &old);
        let wt = fx.base.join("elsewhere/shop-wt");
        fs::create_dir_all(wt.parent().unwrap()).unwrap();
        git(&old, &["worktree", "add", "-q", "-b", "feature/x", &wt.to_string_lossy()]);
        write(&old.join("local.txt"), "keep me\n");

        let mut log = CollectLog::default();
        let repos = [adopt("backend", &old), clone_repo("frontend", &fx.frontend)];
        let root = create_workspace_logged(&fx.projects, "shop", &repos, &mut log).unwrap();
        assert!(log.warnings.is_empty(), "{:?}", log.warnings);
        let moved = root.join("main/backend");
        assert_eq!(fs::read_to_string(moved.join("local.txt")).unwrap(), "keep me\n");
        // the worktree still works and knows where its clone went
        assert_eq!(git(&wt, &["branch", "--show-current"]), "feature/x");
        let common = git(&wt, &["rev-parse", "--path-format=absolute", "--git-common-dir"]);
        assert_eq!(PathBuf::from(common), moved.join(".git"));

        let cfg = config(&root);
        assert_eq!(cfg["repos"]["backend"]["adoptedFrom"], old.display().to_string());
        assert_eq!(cfg["repos"]["backend"]["url"], url(&fx.backend));
        assert_eq!(cfg["repos"]["backend"]["baseBranch"], "develop");
        // the link lands on the old path, so tools that knew it keep working
        assert!(is_symlink(&old));
        assert_eq!(link_target(&old), moved);
    }

    #[test]
    fn a_clone_with_the_workspace_name_is_moved_aside_first() {
        let fx = fixture();
        let old = fx.projects.join("example");
        clone_to(&fx.frontend, &old);
        let root = create_workspace_logged(&fx.projects, "example", &[adopt("example", &old)], &mut CollectLog::default()).unwrap();
        assert!(root.join("main/.git").is_dir());
        assert_eq!(config(&root)["repos"]["example"]["adoptedFrom"], old.display().to_string());
        assert_eq!(listing(&fx.projects), ["example", "example-main"]);
    }

    #[test]
    fn refusals_change_nothing() {
        let fx = fixture();
        let p = &fx.projects;
        // an existing workspace, a folder with things in it
        write(&p.join("taken/.workspace.json"), r#"{"name":"taken"}"#);
        clone_to(&fx.backend, &p.join("taken/main/api"));
        write(&p.join("full/notes.txt"), "x");
        // things that may not be adopted
        let plain = fx.base.join("plain");
        fs::create_dir_all(&plain).unwrap();
        let clone = fx.base.join("clone");
        clone_to(&fx.backend, &clone);
        let wt = fx.base.join("wt");
        git(&clone, &["worktree", "add", "-q", "-b", "w", &wt.to_string_lossy()]);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&clone, fx.base.join("link")).unwrap();
        let before_p = listing(p);
        let before_base = listing(&fx.base);

        let ok = clone_repo("api", &fx.backend);
        let cases: Vec<(&str, Vec<NewRepo>, &str)> = vec![
            ("", vec![ok.clone()], "no name"),
            ("../evil", vec![ok.clone()], "Invalid workspace name"),
            ("a b", vec![ok.clone()], "Invalid workspace name"),
            ("taken", vec![ok.clone()], "already is a workspace"),
            ("full", vec![ok.clone()], "not empty"),
            ("new", vec![clone_repo("bad name", &fx.backend)], "Invalid repo name"),
            ("new", vec![ok.clone(), clone_repo("API", &fx.frontend)], "two repos"),
            ("new", vec![NewRepo::Clone { name: "x".into(), url: " ".into() }], "no URL"),
            ("new", vec![NewRepo::Clone { name: "x".into(), url: "--upload-pack=evil".into() }], "invalid URL"),
            ("new", vec![adopt("x", &plain)], "not a git checkout"),
            ("new", vec![adopt("x", &wt)], "itself a worktree"),
            ("new", vec![adopt("x", &p.join("taken/main/api"))], "belongs to workspace taken"),
            ("new", vec![adopt("x", &fx.base.join("missing"))], "not a folder"),
            ("new", vec![adopt("a", &clone), adopt("b", &clone)], "chosen twice"),
        ];
        for (name, repos, expected) in cases {
            let err = create_workspace_logged(p, name, &repos, &mut CollectLog::default()).unwrap_err();
            assert!(err.contains(expected), "{name}: {err}");
        }
        #[cfg(unix)]
        {
            let err = create_workspace_logged(p, "new", &[adopt("x", &fx.base.join("link"))], &mut CollectLog::default()).unwrap_err();
            assert!(err.contains("is a link"), "{err}");
        }
        // the projects folder itself (and so anything above the workspace) is never moved into it
        git(p, &["init", "-q"]);
        let err = create_workspace_logged(p, "new", &[adopt("x", p)], &mut CollectLog::default()).unwrap_err();
        assert!(err.contains("into a folder inside it"), "{err}");
        fs::remove_dir_all(p.join(".git")).unwrap();

        assert_eq!(listing(p), before_p);
        assert_eq!(listing(&fx.base), before_base);
        assert!(clone.join(".git").is_dir());
        let err = create_workspace_logged(&fx.base.join("nope"), "new", &[], &mut CollectLog::default()).unwrap_err();
        assert!(err.contains("does not exist"), "{err}");
    }

    #[test]
    fn a_failed_clone_undoes_everything() {
        let fx = fixture();
        let old = fx.projects.join("shop-backend");
        clone_to(&fx.backend, &old);
        write(&old.join("local.txt"), "keep me\n");
        let before = listing(&fx.projects);

        let repos = [
            adopt("backend", &old),
            clone_repo("frontend", &fx.frontend),
            clone_repo("broken", &fx.base.join("remotes/missing.git")),
        ];
        let err = create_workspace_logged(&fx.projects, "shop", &repos, &mut CollectLog::default()).unwrap_err();
        assert!(err.contains("broken: git clone failed"), "{err}");
        assert!(err.contains("Nothing was changed"), "{err}");
        assert_eq!(listing(&fx.projects), before, "workspace folder and links gone, clone back");
        assert!(old.join(".git").is_dir());
        assert_eq!(fs::read_to_string(old.join("local.txt")).unwrap(), "keep me\n");

        // a folder that was there (empty) before stays, empty
        fs::create_dir(fx.projects.join("shop")).unwrap();
        create_workspace_logged(&fx.projects, "shop", &repos, &mut CollectLog::default()).unwrap_err();
        assert!(is_empty_dir(&fx.projects.join("shop")));
        assert!(old.join(".git").is_dir());

        // the moved-aside clone goes back to its own name
        let same = fx.projects.join("example");
        clone_to(&fx.frontend, &same);
        let repos = [adopt("site", &same), clone_repo("broken", &fx.base.join("remotes/missing.git"))];
        create_workspace_logged(&fx.projects, "example", &repos, &mut CollectLog::default()).unwrap_err();
        assert!(same.join(".git").is_dir() && !same.join(FILE_NAME).exists());
        assert!(!fx.projects.join("example.moving").exists());
    }

    #[test]
    fn add_repos_to_an_existing_workspace() {
        let fx = fixture();
        let root = create_workspace_logged(&fx.projects, "acme", &[clone_repo("backend", &fx.backend), clone_repo("frontend", &fx.frontend)], &mut CollectLog::default()).unwrap();
        // fields of a newer version stay
        config::update(&root.join(FILE_NAME), |c| {
            c.extra.insert("keepMe".into(), Value::Bool(true));
            true
        })
        .unwrap();
        let old = fx.base.join("docs");
        clone_to(&fx.frontend, &old);
        add_repos_logged(&root, &[adopt("docs", &old)], &mut CollectLog::default()).unwrap();
        let cfg = config(&root);
        assert_eq!(cfg["keepMe"], true);
        assert_eq!(cfg["repos"]["docs"]["adoptedFrom"], old.display().to_string());
        assert!(root.join("main/docs/.git").is_dir());
        assert_eq!(link_target(&fx.projects.join("acme-docs")), root.join("main/docs"));

        // a name that is taken, a failed clone: nothing changes
        let err = add_repos_logged(&root, &[clone_repo("Backend", &fx.backend)], &mut CollectLog::default()).unwrap_err();
        assert!(err.contains("already has a repo called Backend"), "{err}");
        let before = fs::read_to_string(root.join(FILE_NAME)).unwrap();
        let repos = [clone_repo("api", &fx.backend), clone_repo("broken", &fx.base.join("remotes/missing.git"))];
        add_repos_logged(&root, &repos, &mut CollectLog::default()).unwrap_err();
        assert_eq!(fs::read_to_string(root.join(FILE_NAME)).unwrap(), before);
        assert_eq!(listing(&root.join("main")), ["backend", "docs", "frontend"]);
        assert!(!fx.projects.join("acme-api").exists());

        // a single-repo workspace takes no second repo
        let solo = create_workspace_logged(&fx.projects, "solo", &[clone_repo("site", &fx.frontend)], &mut CollectLog::default()).unwrap();
        let err = add_repos_logged(&solo, &[clone_repo("api", &fx.backend)], &mut CollectLog::default()).unwrap_err();
        assert!(err.contains("main/ itself"), "{err}");
    }

    #[test]
    fn default_branch_falls_back_to_the_remote_and_known_names() {
        let fx = fixture();
        // a clone without origin/HEAD: asked from the remote
        let c = fx.base.join("c");
        clone_to(&fx.backend, &c);
        git(&c, &["remote", "set-head", "origin", "-d"]);
        assert_eq!(detect_default_branch(&c), "develop");
        // no remote at all: a known name, else the current branch
        let local = fx.base.join("local");
        fs::create_dir_all(&local).unwrap();
        git(&local, &["init", "-q", "-b", "trunk"]);
        git(&local, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "x"]);
        assert_eq!(detect_default_branch(&local), "trunk");
        git(&local, &["branch", "master"]);
        assert_eq!(detect_default_branch(&local), "master");
    }

    #[test]
    fn sources_and_names() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = fs::canonicalize(tmp.path()).unwrap();
        assert_eq!(parse_source(""), None);
        assert_eq!(parse_source("  "), None);
        for u in ["git@github.com:org/repo.git", "https://github.com/org/repo", "ssh://git@x/y.git", "me@host:path/repo"] {
            assert_eq!(parse_source(u), Some(RepoSource::Url(u.into())), "{u}");
        }
        assert_eq!(parse_source(&format!(" {} ", dir.display())), Some(RepoSource::Folder(dir.clone())));
        assert_eq!(parse_source(&format!("{}/x/..", dir.display())), Some(RepoSource::Folder(dir.clone())));
        assert_eq!(parse_source(&format!("{}/missing", dir.display())), None);
        assert_eq!(parse_source("/srv/git/missing.git"), Some(RepoSource::Url("/srv/git/missing.git".into())));
        // a bare repository on disk is cloned, a checkout is moved
        let bare = dir.join("remote.git");
        git(&dir, &["init", "-q", "--bare", &bare.to_string_lossy()]);
        assert_eq!(parse_source(&bare.to_string_lossy()), Some(RepoSource::Url(bare.to_string_lossy().into_owned())));
        let checkout = dir.join("checkout");
        fs::create_dir(&checkout).unwrap();
        git(&checkout, &["init", "-q"]);
        assert_eq!(parse_source(&checkout.to_string_lossy()), Some(RepoSource::Folder(checkout.clone())));
        assert!(check_adoptable(&checkout).is_ok());
        assert!(check_adoptable(&dir).unwrap_err().contains("not a git checkout"));
        if let Some(home) = dirs::home_dir() {
            assert_eq!(parse_source("~"), Some(RepoSource::Folder(normalize(&home))));
        }

        let s = |text: &str| suggest_names(text);
        assert_eq!(s("git@github.com:netonic/billebly-api.git"), SuggestedNames { workspace: "billebly".into(), repo: "api".into() });
        assert_eq!(s("https://github.com/org/tandom/"), SuggestedNames { workspace: "tandom".into(), repo: "tandom".into() });
        assert_eq!(s("/Users/me/PhpstormProjects/klant_x_backend"), SuggestedNames { workspace: "klant_x".into(), repo: "backend".into() });
        assert_eq!(s("git@x:my repo.git"), SuggestedNames { workspace: "my".into(), repo: "repo".into() });
        assert_eq!(parse_source("relative/folder"), None);
        assert_eq!(s("-dash-"), SuggestedNames { workspace: "dash".into(), repo: "dash".into() });
        assert_eq!(s("x:"), SuggestedNames { workspace: String::new(), repo: String::new() });
    }
}
