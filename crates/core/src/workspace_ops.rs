//! Creating a workspace, and adding repos to one: clone a URL, or adopt a clone that is already
//! on disk by moving it into `main/`. Editing one: [`edit_workspace_logged`] also removes repos
//! (their clone is moved out of the workspace, never deleted). Ported from the plugin's WorkspaceOps (`createWorkspace`,
//! `moveAsideForWorkspace`, `addRepoByClone`, `adoptRepo`, `newRepoTarget`, `registerRepo`,
//! `detectDefaultBranch`). Undo Workspace is not ported, but `adoptedFrom` is written the same
//! way, so the plugin's Undo Workspace can still move an adopted clone back.
//!
//! Layout: one repo goes in `main/` itself (a single-repo workspace); with more, each gets
//! `main/<name>`. [`add_repos_logged`] gives a single-repo workspace no second repo;
//! [`edit_workspace_logged`] first moves `main/` to `main/<repo>` when it has no tickets.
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
use crate::fsutil::{exists_other_case, is_empty_dir, is_real_dir};
use crate::links::{self, normalize, LinkScope};
use crate::model::{is_valid_name, MAIN};
use crate::model::RepoKind;
use crate::ops::{Log, ProblemKind};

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
    let expanded = expand_tilde(text);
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

/// `~` and `~/x` (or `~\x`) mean the home folder, as in a terminal; other text is a path as it
/// is (`~other/x` too). `None` only for a `~` path while the home folder is unknown.
pub fn expand_tilde(text: &str) -> Option<PathBuf> {
    expand_tilde_in(text, dirs::home_dir())
}

fn expand_tilde_in(text: &str, home: Option<PathBuf>) -> Option<PathBuf> {
    match text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\")) {
        Some(rest) => home.map(|home| home.join(rest)),
        None if text == "~" => home,
        None => Some(PathBuf::from(text)),
    }
}

#[cfg(test)]
mod tilde_tests {
    use super::expand_tilde_in;
    use std::path::PathBuf;

    #[test]
    fn tilde_means_the_home_folder() {
        let home = || Some(PathBuf::from("/home/u"));
        assert_eq!(expand_tilde_in("~", home()), Some(PathBuf::from("/home/u")));
        assert_eq!(expand_tilde_in("~/Projects", home()), Some(PathBuf::from("/home/u/Projects")));
        assert_eq!(expand_tilde_in("/abs/path", home()), Some(PathBuf::from("/abs/path")));
        assert_eq!(expand_tilde_in("~other/x", home()), Some(PathBuf::from("~other/x")));
        assert_eq!(expand_tilde_in("~/x", None), None);
    }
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

/// Names for a URL or folder, as the plugin suggests them: `…/shop-api.git` gives workspace
/// `shop` and repo `api` (split at the last '-' or '_'); without one both are the whole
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

fn is_workspace_root(dir: &Path) -> bool {
    dir.join(FILE_NAME).is_file()
}

/// Both are the same real folder (also when only the letter case differs on macOS), neither a link.
pub fn is_same_folder(a: &Path, b: &Path) -> bool {
    if a.is_symlink() || b.is_symlink() || !a.is_dir() || !b.is_dir() {
        return false;
    }
    use std::os::unix::fs::MetadataExt;
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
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
    if source.is_symlink() {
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
            if link.is_symlink() {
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
            issue_url: None,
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

// ---------------------------------------------------------------------------------------------
// Edit
// ---------------------------------------------------------------------------------------------

/// Removes the repos named in `remove` from the workspace in `root` and adds `add` (like
/// [`add_repos_logged`]). Returns what the user should know afterwards, one sentence each: where
/// each removed clone went.
///
/// Removing a repo removes its worktrees in the tickets (`git worktree remove`) and moves its
/// clone **out** of the workspace, never deletes it. The clone goes back to where it was adopted
/// from when that path is free, else next to the workspace as `<repo>` (`<repo>-2`, ...). Its
/// branches, unpushed commits and ignored files (`.env`, `vendor`) go with it. Up front, nothing
/// is done when a worktree has uncommitted or shelved changes, or commits on no branch. In a
/// single-repo workspace the ticket folders *are* the worktrees, so removing its repo finishes
/// those tickets.
///
/// Adding to a single-repo workspace (keeping its repo) first moves `main/` to `main/<repo>`.
/// That is refused while a ticket has a checkout of it.
///
/// `Err`: refused, or failed before anything changed (nothing was changed). Once something has
/// changed, a later failure goes to `log.warn` and the steps after it are skipped.
pub fn edit_workspace_logged(root: &Path, remove: &[String], add: &[NewRepo], log: &mut dyn Log) -> Result<Vec<String>, String> {
    let root = normalize(root);
    let config_file = root.join(FILE_NAME);
    let cfg = WorkspaceConfig::load(&config_file)?;
    let ws = crate::model::load_workspace(&root).ok_or_else(|| format!("{} is not a workspace", root.display()))?;
    if remove.is_empty() && add.is_empty() {
        return Err("Nothing to change".to_string());
    }
    let main_repos: Vec<String> =
        ws.tickets.iter().find(|t| t.is_main).map(|t| t.repos.iter().map(|r| r.name.clone()).collect()).unwrap_or_default();
    let mut removing: Vec<&str> = Vec::new();
    for name in remove {
        if !main_repos.iter().any(|r| r == name) {
            return Err(format!("{} has no repo called {name}", cfg.name));
        }
        if !removing.contains(&name.as_str()) {
            removing.push(name);
        }
    }
    for repo in add {
        let name = repo.name().trim();
        if let Some(gone) = removing.iter().find(|r| r.eq_ignore_ascii_case(name)) {
            return Err(format!("{gone} is being removed; save that first, then add the new {name}"));
        }
    }

    let single = ws.single_repo;
    // A single-repo workspace has one repo: removing it empties main/, and the new ones fit.
    let convert = single && removing.is_empty() && !add.is_empty();
    let single_key = main_repos.first().cloned().unwrap_or_else(|| cfg.name.clone());
    if convert {
        let checked_out: Vec<&str> = ws
            .tickets
            .iter()
            .filter(|t| !t.is_main && t.repos.iter().any(|r| r.kind == RepoKind::Worktree))
            .map(|t| t.name.as_str())
            .collect();
        if !checked_out.is_empty() {
            return Err(format!(
                "{} has its one repo in main/ itself and worktrees of it ({}). Finish those before adding repos.",
                cfg.name,
                checked_out.join(", ")
            ));
        }
        if !is_valid_name(&single_key) {
            return Err(format!("main/ can't become main/{single_key}: that is not a valid folder name"));
        }
        if let Some(repo) = add.iter().find(|r| r.name().trim().eq_ignore_ascii_case(&single_key)) {
            return Err(format!("The workspace already has a repo called {}", repo.name().trim()));
        }
        if !git::is_git_dir(&root.join(MAIN)) || root.join(MAIN).is_symlink() {
            return Err(format!("{} is not a clone that can be moved", root.join(MAIN).display()));
        }
    }

    // Read-only checks first: nothing is removed when one worktree would lose work.
    let mut problems = Vec::new();
    for name in &removing {
        let clone = if single { root.join(MAIN) } else { root.join(MAIN).join(name) };
        if clone.is_symlink() {
            return Err(format!("{} is a link, not a clone; remove it by hand", rel(&root, &clone)));
        }
        for ticket in ws.tickets.iter().filter(|t| !t.is_main) {
            for repo in ticket.repos.iter().filter(|r| r.name == *name && r.kind == RepoKind::Worktree) {
                for problem in blocking_problems(name, &repo.dir, &clone) {
                    problems.push(format!("{name} in {}: {problem}", ticket.name));
                }
            }
        }
    }
    if !problems.is_empty() {
        return Err(format!("Nothing was changed. Commit or discard this work first:\n{}", problems.join("\n")));
    }

    let mut notes = Vec::new();
    let mut changed = false;
    if single && !removing.is_empty() {
        // main/ itself goes; the new repos then each get main/<name>
        if let Err(e) = remove_repos(&root, &cfg.name, true, &ws, &removing, &mut notes, &mut changed, log) {
            return if changed {
                log.warn(&e);
                Ok(notes)
            } else {
                Err(format!("{e}. Nothing was changed."))
            };
        }
        if !add.is_empty() {
            if let Err(e) = add_repos_logged(&root, add, log) {
                log.warn(&format!("The new repos were not added: {e}"));
            }
        }
        return Ok(notes);
    }

    let config_added = if convert { Some(convert_to_multi(&root, &cfg.name, &single_key, log)?) } else { None };
    if !add.is_empty() {
        if let Err(e) = add_repos_logged(&root, add, log) {
            let Some(config_added) = config_added else {
                return Err(e);
            };
            let left = convert_back(&root, &cfg.name, &single_key, config_added, log);
            if left.is_empty() {
                return Err(e);
            }
            log.warn(&format!("The new repos were not added: {e}"));
            log.warn(&format!("main/ stayed main/{single_key}: {}", left.join("; ")));
            return Ok(notes);
        }
        changed = true;
    }
    changed |= convert;
    if let Err(e) = remove_repos(&root, &cfg.name, false, &ws, &removing, &mut notes, &mut changed, log) {
        if !changed {
            return Err(format!("{e}. Nothing was changed."));
        }
        log.warn(&e);
    }
    Ok(notes)
}

/// What stops worktree `wt` of repo `name` from being removed; empty when nothing does. The commits
/// that are not pushed stay in the clone, and what git ignores the user was told about first
/// ([`removal_losses`]).
fn blocking_problems(name: &str, wt: &Path, clone: &Path) -> Vec<String> {
    crate::ops::worktree_problems(name, wt, clone, &|_| false)
        .into_iter()
        .filter(|problem| !matches!(problem.kind, ProblemKind::Unpushed | ProblemKind::Ignored))
        .map(|problem| problem.message)
        .collect()
}

/// *blocking*. What removing repo `name` from workspace `ws` deletes for good although git does not
/// call it work: files it ignores in the worktrees ("LOGIN-42: ignored by git, will be deleted:
/// .env"). To show before the user confirms.
pub fn removal_losses(ws: &crate::model::Workspace, name: &str) -> Vec<String> {
    let clone = if ws.single_repo { ws.root.join(MAIN) } else { ws.root.join(MAIN).join(name) };
    let ctx = crate::ops::load_ctx(&ws.tickets_root).ok();
    let mut out = Vec::new();
    for ticket in ws.tickets.iter().filter(|t| !t.is_main) {
        let repos: Vec<String> = ticket.repos.iter().filter(|r| r.kind == RepoKind::Worktree).map(|r| r.name.clone()).collect();
        let as_made = |file: &str| ctx.as_ref().is_some_and(|ctx| crate::isolate::is_unchanged(ctx, &ticket.name, &repos, name, file));
        for repo in ticket.repos.iter().filter(|r| r.name == name && r.kind == RepoKind::Worktree) {
            let problems = crate::ops::worktree_problems(name, &repo.dir, &clone, &as_made);
            out.extend(problems.into_iter().filter(|p| p.kind == ProblemKind::Ignored).map(|p| format!("{}: {}", ticket.name, p.message)));
        }
    }
    out
}

/// Removes `names` one by one; stops at the first that fails. `changed` turns true at the first
/// change on disk.
#[allow(clippy::too_many_arguments)]
fn remove_repos(
    root: &Path,
    ws_name: &str,
    single: bool,
    ws: &crate::model::Workspace,
    names: &[&str],
    notes: &mut Vec<String>,
    changed: &mut bool,
    log: &mut dyn Log,
) -> Result<(), String> {
    for (ix, name) in names.iter().enumerate() {
        match remove_one(root, ws_name, single, ws, name, changed, log) {
            Ok(note) => notes.push(note),
            Err(e) => {
                let rest = &names[ix + 1..];
                return Err(if rest.is_empty() { e } else { format!("{e}. Not removed either: {}", rest.join(", ")) });
            }
        }
    }
    Ok(())
}

/// Removes repo `name`: its worktrees in the tickets, its links, its clone (moved out) and its
/// config entry. Returns where the clone went, for the user.
fn remove_one(
    root: &Path,
    ws_name: &str,
    single: bool,
    ws: &crate::model::Workspace,
    name: &str,
    changed: &mut bool,
    log: &mut dyn Log,
) -> Result<String, String> {
    let config_file = root.join(FILE_NAME);
    let scope = LinkScope { root, name: ws_name, single_repo: single };
    let main = root.join(MAIN);
    let clone = if single { main.clone() } else { main.join(name) };
    let clone_is_git = git::is_git_dir(&clone);

    for ticket in ws.tickets.iter().filter(|t| !t.is_main) {
        let Some(repo) = ticket.repos.iter().find(|r| r.name == name && r.kind == RepoKind::Worktree) else {
            continue;
        };
        if !crate::ops::is_worktree_dir(&repo.dir) {
            continue;
        }
        log.step(&format!("{name}: removing the worktree in {}", ticket.name));
        // untracked IDE metadata isn't work, but would make git refuse the removal
        git::run(&repo.dir, &["clean", "-f", "-d", "-q", "--", ".idea", ".DS_Store", "*/.DS_Store"]);
        let wt = repo.dir.to_string_lossy().into_owned();
        let rm = git::run_timeout(if clone_is_git { &clone } else { &repo.dir }, git::CLONE_TIMEOUT, &["worktree", "remove", &wt]);
        if !rm.ok() {
            return Err(format!("{name}: the worktree in {} could not be removed ({})", ticket.name, rm.message()));
        }
        *changed = true;
        if let Err(e) = links::remove(&scope, &ticket.name, name) {
            log.warn(&format!("{name}: {e}"));
        }
        // nobody was asked about these, and the login for them goes with the clone
        let made = WorkspaceConfig::load(&config_file).map(|cfg| crate::isolate::made(&cfg, &ticket.name)).unwrap_or_default();
        for made in made.iter().filter(|made| made.repo == name) {
            log.warn(&format!("{name}: the database {} of {} is still there; drop it by hand when you do not need it", made.name, ticket.name));
        }
        if single {
            // the ticket folder was the worktree: the ticket is gone with it
            if let Err(e) = config::update(&config_file, |c| c.remove_ticket(&ticket.name)) {
                log.warn(&format!("Could not remove worktree {} from {FILE_NAME}: {e}", ticket.name));
            }
        }
    }

    let note = if exists_no_follow(&clone) {
        if clone_is_git {
            git::run(&clone, &["worktree", "prune"]);
        }
        // the link first: an adopted clone's old path is usually that link
        let unlinked = matches!(links::remove(&scope, MAIN, name), Ok(Some(_)));
        let adopted_from = WorkspaceConfig::load(&config_file).ok().and_then(|c| c.repos.get(name).and_then(|rc| rc.adopted_from.clone()));
        match move_out(root, &clone, name, adopted_from.as_deref(), log) {
            Ok(dest) => {
                *changed = true;
                format!("{name} was moved out of the workspace to {}", dest.display())
            }
            Err(e) => {
                if unlinked {
                    links::create(&scope, MAIN, name, &mut |w| log.warn(&w));
                }
                return Err(e);
            }
        }
    } else {
        format!("{name} had no clone in main/; it was taken off the list")
    };
    match config::update(&config_file, |c| {
        let known = c.repos.get(name).is_some();
        c.repos.remove(name);
        known
    }) {
        Ok(_) => *changed = true,
        Err(e) => log.warn(&format!("Could not remove {name} from {FILE_NAME}: {e}")),
    }
    Ok(note)
}

/// Moves `clone` out of the workspace: to `adopted_from` when that is free, else next to the
/// workspace as `<name>`, `<name>-2`, ... Returns where it went.
fn move_out(root: &Path, clone: &Path, name: &str, adopted_from: Option<&str>, log: &mut dyn Log) -> Result<PathBuf, String> {
    let mut targets = Vec::new();
    if let Some(from) = adopted_from.map(|f| normalize(Path::new(f))) {
        let free = !exists_no_follow(&from) && from.parent().is_some_and(is_real_dir);
        if free && !from.starts_with(root) && !root.starts_with(&from) {
            targets.push(from);
        }
    }
    if let Some(parent) = root.parent() {
        let mut dest = parent.join(name);
        let mut i = 2;
        while exists_no_follow(&dest) || exists_other_case(parent, &file_name(&dest)) {
            dest = parent.join(format!("{name}-{i}"));
            i += 1;
        }
        targets.push(dest);
    }
    let mut failed = format!("{name}: there is no place to move it to");
    for dest in targets {
        log.step(&format!("Moving {name} to {}", dest.display()));
        match fs::rename(clone, &dest) {
            Ok(()) => {
                if git::is_git_dir(&dest) {
                    // worktrees outside the workspace keep working
                    let repair = git::run(&dest, &["worktree", "repair"]);
                    if !repair.ok() {
                        log.warn(&format!("{name}: git worktree repair: {}", repair.message()));
                    }
                }
                return Ok(dest);
            }
            Err(e) => failed = format!("Could not move {} to {}: {e}", clone.display(), dest.display()),
        }
    }
    Err(failed)
}

/// Turns a single-repo workspace into one with `main/<key>`, with its link and config entry.
/// Returns whether the config entry was added (it was missing). Nothing changed on `Err`.
fn convert_to_multi(root: &Path, ws_name: &str, key: &str, log: &mut dyn Log) -> Result<bool, String> {
    let main = root.join(MAIN);
    let target = main.join(key);
    log.step(&format!("Moving main/ to main/{key}"));
    let aside = aside_path(&main);
    fs::rename(&main, &aside).map_err(|e| format!("Could not move {} aside: {e}", main.display()))?;
    if let Err(e) = fs::create_dir(&main) {
        let _ = fs::rename(&aside, &main);
        return Err(format!("Could not create {}: {e}", main.display()));
    }
    if let Err(e) = fs::rename(&aside, &target) {
        let _ = fs::remove_dir(&main);
        let _ = fs::rename(&aside, &main);
        return Err(format!("Could not move main/ to main/{key}: {e}"));
    }
    let repair = git::run(&target, &["worktree", "repair"]);
    if !repair.ok() {
        log.warn(&format!("{key}: git worktree repair: {}", repair.message()));
    }
    let mut added = false;
    let config_file = root.join(FILE_NAME);
    let registered = config::update(&config_file, |c| {
        if c.repos.get(key).is_some() {
            return false;
        }
        added = true;
        let origin = git::run(&target, &["remote", "get-url", "origin"]);
        let rc = c.repos.entry(key.to_string());
        rc.url = origin.ok().then(|| origin.out()).filter(|u| !u.is_empty());
        rc.base_branch = Some(detect_default_branch(&target));
        true
    });
    if let Err(e) = registered {
        log.warn(&format!("Could not add {key} to {FILE_NAME}: {e}"));
        added = false;
    }
    let single_scope = LinkScope { root, name: ws_name, single_repo: true };
    if let Err(e) = links::remove(&single_scope, MAIN, key) {
        log.warn(&e);
    }
    let multi_scope = LinkScope { root, name: ws_name, single_repo: false };
    links::create(&multi_scope, MAIN, key, &mut |w| log.warn(&w));
    Ok(added)
}

/// Undoes [`convert_to_multi`]; returns what could not be undone.
fn convert_back(root: &Path, ws_name: &str, key: &str, config_added: bool, log: &mut dyn Log) -> Vec<String> {
    let mut problems = Vec::new();
    let main = root.join(MAIN);
    let target = main.join(key);
    let multi_scope = LinkScope { root, name: ws_name, single_repo: false };
    let _ = links::remove(&multi_scope, MAIN, key);
    let aside = aside_path(&main);
    if let Err(e) = fs::rename(&target, &aside) {
        problems.push(format!("could not move it back: {e}"));
        links::create(&multi_scope, MAIN, key, &mut |w| log.warn(&w));
        return problems;
    }
    if let Err(e) = fs::remove_dir(&main) {
        let _ = fs::rename(&aside, &target);
        problems.push(format!("main/ is not empty: {e}"));
        links::create(&multi_scope, MAIN, key, &mut |w| log.warn(&w));
        return problems;
    }
    if let Err(e) = fs::rename(&aside, &main) {
        problems.push(format!("{} could not be moved back to main/: {e}", aside.display()));
        return problems;
    }
    let _ = git::run(&main, &["worktree", "repair"]);
    if config_added {
        let removed = config::update(&root.join(FILE_NAME), |c| {
            c.repos.remove(key);
            true
        });
        if let Err(e) = removed {
            problems.push(format!("could not remove {key} from {FILE_NAME}: {e}"));
        }
    }
    let single_scope = LinkScope { root, name: ws_name, single_repo: true };
    links::create(&single_scope, MAIN, key, &mut |w| log.warn(&w));
    problems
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
            let cloned = git::run_remote(parent, git::CLONE_TIMEOUT, &["clone", "--", url, &leaf]);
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
    if let Some(branch) = git::origin_head(checkout) {
        return branch;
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
    git::current_branch(checkout).unwrap_or_else(|| "main".to_string())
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

    use crate::test_support::{commit_all, git, init_repo, write};

    /// A local bare repo with one commit on `branch`: the "origin".
    fn bare_repo(base: &Path, name: &str, branch: &str) -> PathBuf {
        let seed = base.join(format!("{name}-seed"));
        init_repo(&seed, branch);
        write(&seed.join("README.md"), &format!("# {name}\n"));
        commit_all(&seed, "init");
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
        assert!(old.is_symlink());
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
        let err = create_workspace_logged(p, "new", &[adopt("x", &fx.base.join("link"))], &mut CollectLog::default()).unwrap_err();
        assert!(err.contains("is a link"), "{err}");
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

    fn ticket(root: &Path, key: &str, repos: &[&str]) -> PathBuf {
        let ws = crate::model::load_workspace(root).unwrap();
        let choices: Vec<crate::api::RepoChoice> =
            repos.iter().map(|r| crate::api::RepoChoice { repo: r.to_string(), worktree: true, base_branch: None }).collect();
        crate::ops::create_ticket_logged(&ws, key, &format!("feature/{key}"), &choices, &mut crate::ops::NoLog).unwrap().dir
    }

    fn edit(root: &Path, remove: &[&str], add: &[NewRepo]) -> Result<(Vec<String>, CollectLog), String> {
        let remove: Vec<String> = remove.iter().map(|r| r.to_string()).collect();
        let mut log = CollectLog::default();
        edit_workspace_logged(root, &remove, add, &mut log).map(|notes| (notes, log))
    }

    #[test]
    fn edit_removes_a_repo_and_its_worktrees_and_moves_the_clone_out() {
        let fx = fixture();
        let repos = [clone_repo("backend", &fx.backend), clone_repo("frontend", &fx.frontend)];
        let root = create_workspace_logged(&fx.projects, "acme", &repos, &mut CollectLog::default()).unwrap();
        let t = ticket(&root, "LOGIN-42", &["backend", "frontend"]);
        assert!(fx.projects.join("acme-login-42-frontend").exists());
        // work in the ticket blocks it, and nothing changes
        write(&t.join("frontend/new.txt"), "x");
        let err = edit(&root, &["frontend"], &[]).unwrap_err();
        assert!(err.contains("frontend in LOGIN-42: 1 file not committed"), "{err}");
        assert!(root.join("main/frontend/.git").is_dir() && t.join("frontend/new.txt").is_file());
        fs::remove_file(t.join("frontend/new.txt")).unwrap();
        // a commit only on the ticket branch goes with the clone
        write(&t.join("frontend/work.txt"), "x");
        git(&t.join("frontend"), &["add", "-A"]);
        git(&t.join("frontend"), &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "work"]);
        // what git ignores goes too: told beforehand
        write(&root.join("main/frontend/.git/info/exclude"), "*.sqlite\n");
        write(&t.join("frontend/db.sqlite"), "x");
        let ws = crate::model::load_workspace(&root).unwrap();
        assert_eq!(removal_losses(&ws, "frontend"), ["LOGIN-42: ignored by git, will be deleted: db.sqlite"]);
        assert!(removal_losses(&ws, "backend").is_empty());

        let (notes, log) = edit(&root, &["frontend"], &[]).unwrap();
        assert!(log.warnings.is_empty(), "{:?}", log.warnings);
        let moved = fx.projects.join("frontend");
        assert_eq!(notes, [format!("frontend was moved out of the workspace to {}", moved.display())]);
        assert_eq!(listing(&root.join("main")), ["backend"]);
        assert_eq!(listing(&t), ["backend"]);
        assert!(config(&root)["repos"].get("frontend").is_none());
        assert!(!fx.projects.join("acme-frontend").exists() && !fx.projects.join("acme-login-42-frontend").exists());
        assert!(fx.projects.join("acme-backend").exists() && fx.projects.join("acme-login-42-backend").exists());
        assert!(git(&moved, &["log", "--oneline", "feature/LOGIN-42"]).contains("work"));
        assert_eq!(git(&moved, &["worktree", "list", "--porcelain"]).matches("worktree ").count(), 1);
        let ws = crate::model::load_workspace(&root).unwrap();
        let names: Vec<&str> = ws.tickets[1].repos.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["backend"]);

        // the next one with the same name gets -2; an adopted clone goes back where it came from
        let other = create_workspace_logged(&fx.projects, "shop", &[clone_repo("frontend", &fx.frontend), clone_repo("api", &fx.backend)], &mut CollectLog::default()).unwrap();
        let (notes, _) = edit(&other, &["frontend"], &[]).unwrap();
        assert!(notes[0].ends_with("/p/frontend-2"), "{notes:?}");
        let old = fx.base.join("elsewhere/docs");
        clone_to(&fx.frontend, &old);
        add_repos_logged(&other, &[adopt("docs", &old)], &mut CollectLog::default()).unwrap();
        assert!(!old.exists());
        let (notes, _) = edit(&other, &["docs"], &[]).unwrap();
        assert!(notes[0].ends_with("/elsewhere/docs"), "{notes:?}");
        assert!(old.join(".git").is_dir());

        // an unknown repo, nothing to do, re-adding a name that is being removed
        assert!(edit(&root, &["nope"], &[]).unwrap_err().contains("no repo called nope"));
        assert!(edit(&root, &[], &[]).is_err());
        let err = edit(&root, &["backend"], &[clone_repo("Backend", &fx.backend)]).unwrap_err();
        assert!(err.contains("being removed"), "{err}");
    }

    #[test]
    fn edit_adds_to_a_single_repo_workspace_by_moving_main() {
        let fx = fixture();
        let solo = create_workspace_logged(&fx.projects, "solo", &[clone_repo("site", &fx.frontend)], &mut CollectLog::default()).unwrap();
        // a failed clone puts main/ back as it was
        let err = edit(&solo, &[], &[clone_repo("broken", &fx.base.join("remotes/missing.git"))]).unwrap_err();
        assert!(err.contains("Nothing was changed"), "{err}");
        assert!(solo.join("main/.git").is_dir());
        assert_eq!(link_target(&fx.projects.join("solo-main")), solo.join("main"));

        let (notes, log) = edit(&solo, &[], &[clone_repo("api", &fx.backend)]).unwrap();
        assert!(notes.is_empty() && log.warnings.is_empty(), "{notes:?} {:?}", log.warnings);
        assert_eq!(listing(&solo.join("main")), ["api", "site"]);
        assert!(solo.join("main/site/.git").is_dir());
        assert!(!fx.projects.join("solo-main").exists());
        assert_eq!(link_target(&fx.projects.join("solo-site")), solo.join("main/site"));
        assert_eq!(link_target(&fx.projects.join("solo-api")), solo.join("main/api"));
        let ws = crate::model::load_workspace(&solo).unwrap();
        assert!(!ws.single_repo);
        let names: Vec<&str> = ws.tickets[0].repos.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["site", "api"]);

        // not while a ticket has a checkout of it
        let busy = create_workspace_logged(&fx.projects, "busy", &[clone_repo("site", &fx.frontend)], &mut CollectLog::default()).unwrap();
        ticket(&busy, "T-1", &["site"]);
        let err = edit(&busy, &[], &[clone_repo("api", &fx.backend)]).unwrap_err();
        assert!(err.contains("(T-1)"), "{err}");
        assert!(busy.join("main/.git").is_dir());
    }

    #[test]
    fn edit_replaces_the_repo_of_a_single_repo_workspace() {
        let fx = fixture();
        let solo = create_workspace_logged(&fx.projects, "solo", &[clone_repo("site", &fx.frontend)], &mut CollectLog::default()).unwrap();
        let t = ticket(&solo, "T-1", &["site"]);
        assert!(t.join(".git").is_file());
        let (notes, log) = edit(&solo, &["site"], &[clone_repo("api", &fx.backend)]).unwrap();
        assert!(log.warnings.is_empty(), "{:?}", log.warnings);
        assert_eq!(notes, [format!("site was moved out of the workspace to {}", fx.projects.join("site").display())]);
        assert!(!t.exists(), "the ticket folder was the worktree");
        assert_eq!(listing(&solo.join("main")), ["api"]);
        assert!(fx.projects.join("site/.git").is_dir());
        assert!(!fx.projects.join("solo-main").exists() && !fx.projects.join("solo-t-1").exists());
        assert_eq!(link_target(&fx.projects.join("solo-api")), solo.join("main/api"));
        let cfg = config(&solo);
        assert!(cfg["repos"].get("site").is_none());
        assert!(cfg.get("tickets").is_none_or(|t| t.get("T-1").is_none()), "{cfg}");
        let ws = crate::model::load_workspace(&solo).unwrap();
        assert_eq!(ws.tickets.len(), 1);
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
        assert_eq!(s("git@github.com:example/shop-api.git"), SuggestedNames { workspace: "shop".into(), repo: "api".into() });
        assert_eq!(s("https://github.com/org/tandom/"), SuggestedNames { workspace: "tandom".into(), repo: "tandom".into() });
        assert_eq!(s("/Users/me/PhpstormProjects/klant_x_backend"), SuggestedNames { workspace: "klant_x".into(), repo: "backend".into() });
        assert_eq!(s("git@x:my repo.git"), SuggestedNames { workspace: "my".into(), repo: "repo".into() });
        assert_eq!(parse_source("relative/folder"), None);
        assert_eq!(s("-dash-"), SuggestedNames { workspace: "dash".into(), repo: "dash".into() });
        assert_eq!(s("x:"), SuggestedNames { workspace: String::new(), repo: String::new() });
    }
}
