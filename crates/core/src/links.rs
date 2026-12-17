//! Symlinks next to the workspace, so tools that only look one folder deep (Herd, Valet, ...) find
//! every repo. Ported from the plugin's Links.
//!
//! ```text
//!   ~/PhpstormProjects/klant-x-backend           -> klant-x/main/backend
//!   ~/PhpstormProjects/klant-x-login-42-backend  -> klant-x/LOGIN-42/backend
//!   ~/PhpstormProjects/klant-x-login-42          -> klant-x/LOGIN-42          (single-repo workspace)
//! ```
//! Never replaces anything that is already there; only removes links into a finished ticket, or
//! links of this workspace whose target is gone.
//!
//! On Windows creating a symlink needs Developer Mode (or admin rights); when it fails the caller
//! gets a warning, never an error.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::copy::{exists_no_follow, remove_link};

/// The workspace the links belong to. Links live in `root`'s parent folder.
#[derive(Debug, Clone, Copy)]
pub struct LinkScope<'a> {
    /// The workspace folder.
    pub root: &'a Path,
    /// The workspace's name (from `.workspace.json`, else the folder name); the links' prefix.
    pub name: &'a str,
    /// True when `main/` is itself the clone; then there is one link per ticket, not per repo.
    pub single_repo: bool,
}

/// `path` as an absolute path without `.` and `..`, worked out from the text alone: symlinks are
/// not resolved and nothing needs to exist.
pub fn normalize(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
    };
    let mut out = PathBuf::new();
    for part in abs.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                // never above the root: "/.." is "/"
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).map(|m| m.file_type().is_symlink()).unwrap_or(false)
}

/// Lowercase letters, digits and '-' (a valid host name): every run of other characters becomes
/// one '-', and there is none at the start or end.
pub fn clean(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// `klant-x-backend` for main, `klant-x-login-42-backend` for a ticket. A single-repo workspace
/// has no repo folders: `klant-x-main`, `klant-x-login-42`.
pub fn link_name(scope: &LinkScope, ticket: &str, repo: &str) -> String {
    if scope.single_repo {
        clean(&format!("{}-{ticket}", scope.name))
    } else if ticket.eq_ignore_ascii_case("main") {
        clean(&format!("{}-{repo}", scope.name))
    } else {
        clean(&format!("{}-{ticket}-{repo}", scope.name))
    }
}

/// The folder the links go in: the workspace's parent.
pub fn links_dir(scope: &LinkScope) -> Option<PathBuf> {
    normalize(scope.root).parent().map(Path::to_path_buf)
}

/// The checkout a link stands for: `<root>/<ticket>/<repo>`, or `<root>/<ticket>` (single repo).
fn checkout_dir(scope: &LinkScope, ticket: &str, repo: &str) -> PathBuf {
    let dir = normalize(scope.root).join(ticket);
    if scope.single_repo {
        dir
    } else {
        dir.join(repo)
    }
}

/// Where a link points, as an absolute path; works for links whose target is gone.
pub fn resolve(link: &Path) -> io::Result<PathBuf> {
    let target = fs::read_link(link)?;
    let parent = link.parent().unwrap_or_else(|| Path::new("."));
    Ok(normalize(&parent.join(target)))
}

/// Links `<ticket>/<repo>`. Returns the link's name, or `None` when it was already there or could
/// not be made; `warn` is told why when that needs attention. Never replaces anything.
pub fn create(scope: &LinkScope, ticket: &str, repo: &str, warn: &mut dyn FnMut(String)) -> Option<String> {
    let parent = links_dir(scope)?;
    let target = checkout_dir(scope, ticket, repo);
    let is_real_dir = fs::symlink_metadata(&target).map(|m| m.file_type().is_dir()).unwrap_or(false);
    if !is_real_dir {
        return None;
    }
    let name = link_name(scope, ticket, repo);
    if name.is_empty() {
        return None;
    }
    let link = parent.join(&name);
    if is_symlink(&link) {
        match resolve(&link) {
            Ok(existing) if existing == target => {}
            Ok(existing) => {
                warn(format!("{} already links to {}; left as it is", link.display(), existing.display()))
            }
            Err(e) => warn(format!("{} is a link that can't be read ({e}); left as it is", link.display())),
        }
        return None;
    }
    // relative, so the links keep working when the whole projects folder moves
    let Ok(relative) = target.strip_prefix(&parent) else {
        return None;
    };
    if exists_no_follow(&link) {
        warn(format!("{} already exists; no link made for {}", link.display(), relative.display()));
        return None;
    }
    match symlink_dir(relative, &link) {
        Ok(()) => Some(name),
        Err(e) => {
            let hint = if cfg!(windows) { " (links need Developer Mode on Windows)" } else { "" };
            warn(format!("Could not create link {}: {e}{hint}", link.display()));
            None
        }
    }
}

#[cfg(unix)]
fn symlink_dir(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn symlink_dir(target: &Path, link: &Path) -> io::Result<()> {
    std::os::windows::fs::symlink_dir(target, link)
}

#[cfg(not(any(unix, windows)))]
fn symlink_dir(_target: &Path, _link: &Path) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "symlinks are not supported here"))
}

/// Removes the link of `<ticket>/<repo>` if it is a symlink that points into the ticket's folder.
/// Returns its name, or `None` when there was nothing of ours to remove. Deletes the link itself,
/// never what it points to.
pub fn remove(scope: &LinkScope, ticket: &str, repo: &str) -> Result<Option<String>, String> {
    let Some(parent) = links_dir(scope) else {
        return Ok(None);
    };
    let name = link_name(scope, ticket, repo);
    if name.is_empty() {
        return Ok(None);
    }
    let link = parent.join(&name);
    if !is_symlink(&link) {
        return Ok(None);
    }
    let target = resolve(&link).map_err(|e| format!("Could not read link {}: {e}", link.display()))?;
    let ticket_dir = normalize(scope.root).join(ticket);
    if !target.starts_with(&ticket_dir) {
        return Ok(None);
    }
    remove_link(&link).map_err(|e| format!("Could not remove link {}: {e}", link.display()))?;
    Ok(Some(name))
}

/// Removes this workspace's links whose target is gone (a ticket or repo deleted outside the app).
/// Only symlinks named like ours (`klant-x-...`) that point into the workspace; returns their names.
pub fn tidy(scope: &LinkScope, warn: &mut dyn FnMut(String)) -> Vec<String> {
    remove_ours(scope, true, warn)
}

/// Removes all of this workspace's links; same naming and target checks as [`tidy`].
pub fn remove_all(scope: &LinkScope, warn: &mut dyn FnMut(String)) -> Vec<String> {
    remove_ours(scope, false, warn)
}

fn remove_ours(scope: &LinkScope, only_dangling: bool, warn: &mut dyn FnMut(String)) -> Vec<String> {
    let mut removed = Vec::new();
    let root = normalize(scope.root);
    let Some(parent) = links_dir(scope) else {
        return removed;
    };
    let cleaned = clean(scope.name);
    if cleaned.is_empty() {
        return removed;
    }
    let prefix = format!("{cleaned}-");
    let entries = match fs::read_dir(&parent) {
        Ok(e) => e,
        Err(e) => {
            if parent.is_dir() {
                warn(format!("Could not list {}: {e}", parent.display()));
            }
            return removed;
        }
    };
    let mut links: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let path = e.path();
            (name.starts_with(&prefix) && is_symlink(&path)).then_some((name, path))
        })
        .collect();
    links.sort();
    for (name, link) in links {
        let target = match resolve(&link) {
            Ok(t) => t,
            Err(e) => {
                warn(format!("Could not read link {}: {e}", link.display()));
                continue;
            }
        };
        if !target.starts_with(&root) || target == root {
            continue;
        }
        // exists() follows links: false when the target is gone
        if only_dangling && target.exists() {
            continue;
        }
        match remove_link(&link) {
            Ok(()) => removed.push(name),
            Err(e) => warn(format!("Could not remove link {}: {e}", link.display())),
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_names() {
        assert_eq!(clean("Klant_X-api"), "klant-x-api");
        assert_eq!(clean("a__b..c--d"), "a-b-c-d");
        assert_eq!(clean("-_x_-"), "x");
        assert_eq!(clean("acme-LOGIN-42.form-backend"), "acme-login-42-form-backend");
        assert_eq!(clean("é"), "");
    }

    #[test]
    fn names_per_kind() {
        let multi = LinkScope { root: Path::new("/p/Klant_X"), name: "Klant_X", single_repo: false };
        assert_eq!(link_name(&multi, "main", "api"), "klant-x-api");
        assert_eq!(link_name(&multi, "LOGIN-42-form", "api"), "klant-x-login-42-form-api");
        let single = LinkScope { root: Path::new("/p/solo"), name: "solo", single_repo: true };
        assert_eq!(link_name(&single, "main", "solo"), "solo-main");
        assert_eq!(link_name(&single, "T-1", "solo"), "solo-t-1");
    }

    #[test]
    fn normalize_is_lexical() {
        assert_eq!(normalize(Path::new("/a/b/../c/./d")), PathBuf::from("/a/c/d"));
        assert_eq!(normalize(Path::new("/../a")), PathBuf::from("/a"));
        assert!(normalize(Path::new("x/y")).is_absolute());
    }

    #[cfg(unix)]
    mod on_disk {
        use super::super::*;
        use std::os::unix::fs::symlink;

        struct Fixture {
            _tmp: tempfile::TempDir,
            parent: PathBuf,
            root: PathBuf,
        }

        impl Fixture {
            fn new() -> Fixture {
                let tmp = tempfile::tempdir().unwrap();
                let parent = tmp.path().to_path_buf();
                let root = parent.join("Klant_X");
                for d in ["main/api", "main/web", "T-1/api", "T-1/web"] {
                    fs::create_dir_all(root.join(d)).unwrap();
                }
                fs::write(root.join("T-1/api/README.md"), "hi\n").unwrap();
                Fixture { _tmp: tmp, parent, root }
            }
            fn scope(&self) -> LinkScope<'_> {
                LinkScope { root: &self.root, name: "Klant_X", single_repo: false }
            }
        }

        #[test]
        fn creates_relative_links_and_is_idempotent() {
            let f = Fixture::new();
            let mut warnings = Vec::new();
            let mut warn = |w: String| warnings.push(w);
            assert_eq!(create(&f.scope(), "main", "api", &mut warn).as_deref(), Some("klant-x-api"));
            assert_eq!(create(&f.scope(), "T-1", "api", &mut warn).as_deref(), Some("klant-x-t-1-api"));
            let link = f.parent.join("klant-x-t-1-api");
            assert_eq!(fs::read_link(&link).unwrap(), Path::new("Klant_X/T-1/api"), "stored relative");
            assert_eq!(resolve(&link).unwrap(), f.root.join("T-1/api"));
            assert!(link.join("README.md").is_file(), "readable through the link");
            // again: nothing made, no warning
            assert_eq!(create(&f.scope(), "T-1", "api", &mut warn), None);
            // a repo that isn't there is not linked
            assert_eq!(create(&f.scope(), "T-1", "nope", &mut warn), None);
            assert!(!exists_no_follow(&f.parent.join("klant-x-t-1-nope")));
            assert!(warnings.is_empty(), "{warnings:?}");
        }

        #[test]
        fn never_replaces_what_exists() {
            let f = Fixture::new();
            // a folder of the user under the link's name
            let taken = f.parent.join("klant-x-web");
            fs::create_dir(&taken).unwrap();
            fs::write(taken.join("mine.txt"), "keep\n").unwrap();
            // a file, and a link pointing somewhere else
            fs::write(f.parent.join("klant-x-t-1-web"), "a file\n").unwrap();
            let elsewhere = f.parent.join("elsewhere");
            fs::create_dir(&elsewhere).unwrap();
            symlink(&elsewhere, f.parent.join("klant-x-t-1-api")).unwrap();

            let mut warnings = Vec::new();
            let mut warn = |w: String| warnings.push(w);
            assert_eq!(create(&f.scope(), "main", "web", &mut warn), None);
            assert_eq!(create(&f.scope(), "T-1", "web", &mut warn), None);
            assert_eq!(create(&f.scope(), "T-1", "api", &mut warn), None);

            assert!(!is_symlink(&taken) && taken.join("mine.txt").is_file(), "existing folder untouched");
            assert_eq!(fs::read_to_string(f.parent.join("klant-x-t-1-web")).unwrap(), "a file\n");
            assert_eq!(resolve(&f.parent.join("klant-x-t-1-api")).unwrap(), elsewhere, "foreign link untouched");
            assert_eq!(warnings.len(), 3, "{warnings:?}");
            assert!(warnings[0].contains("klant-x-web") && warnings[0].contains("already exists"));
            assert!(warnings[2].contains("already links to"));
        }

        #[test]
        fn remove_only_takes_links_into_the_ticket() {
            let f = Fixture::new();
            let mut warn = |_: String| {};
            create(&f.scope(), "main", "api", &mut warn).unwrap();
            create(&f.scope(), "T-1", "api", &mut warn).unwrap();

            // a link with the ticket's name that points elsewhere is not removed
            let outside = f.parent.join("outside");
            fs::create_dir(&outside).unwrap();
            fs::write(outside.join("precious.txt"), "keep\n").unwrap();
            symlink(&outside, f.parent.join("klant-x-t-1-web")).unwrap();
            assert_eq!(remove(&f.scope(), "T-1", "web").unwrap(), None);
            assert!(is_symlink(&f.parent.join("klant-x-t-1-web")), "foreign link kept");

            // a real folder with the link's name is not removed
            fs::create_dir_all(f.root.join("T-2/api")).unwrap();
            fs::create_dir(f.parent.join("klant-x-t-2-api")).unwrap();
            assert_eq!(remove(&f.scope(), "T-2", "api").unwrap(), None);
            assert!(f.parent.join("klant-x-t-2-api").is_dir());

            assert_eq!(remove(&f.scope(), "T-1", "api").unwrap().as_deref(), Some("klant-x-t-1-api"));
            assert!(!exists_no_follow(&f.parent.join("klant-x-t-1-api")), "link removed");
            assert!(f.root.join("T-1/api/README.md").is_file(), "its target is kept");
            assert!(is_symlink(&f.parent.join("klant-x-api")), "main's link kept");
            assert!(outside.join("precious.txt").is_file());
            assert_eq!(remove(&f.scope(), "T-1", "api").unwrap(), None, "second time: nothing to do");
        }

        #[test]
        fn a_ticket_named_like_a_prefix_of_another_keeps_the_others_link() {
            let f = Fixture::new();
            fs::create_dir_all(f.root.join("T-10/api")).unwrap();
            // "klant-x-t-1-api" made to point into T-10: not T-1's
            symlink("Klant_X/T-10/api", f.parent.join("klant-x-t-1-api")).unwrap();
            assert_eq!(remove(&f.scope(), "T-1", "api").unwrap(), None);
            assert!(is_symlink(&f.parent.join("klant-x-t-1-api")));
        }

        #[test]
        fn tidy_removes_only_our_dangling_links() {
            let f = Fixture::new();
            let mut warn = |_: String| {};
            create(&f.scope(), "main", "api", &mut warn).unwrap();
            create(&f.scope(), "T-1", "api", &mut warn).unwrap();
            create(&f.scope(), "T-1", "web", &mut warn).unwrap();

            let gone = f.parent.join("gone");
            // named like ours, but points outside the workspace (and dangles)
            symlink(&gone, f.parent.join("klant-x-notes")).unwrap();
            // points into the workspace and dangles, but is not named like ours
            symlink(f.root.join("T-9/api"), f.parent.join("mine-api")).unwrap();
            // named like ours, points at the workspace root itself
            symlink(&f.root, f.parent.join("klant-x-root")).unwrap();

            assert!(tidy(&f.scope(), &mut warn).is_empty(), "nothing dangles yet");
            fs::remove_dir_all(f.root.join("T-1")).unwrap();
            assert_eq!(tidy(&f.scope(), &mut warn), vec!["klant-x-t-1-api", "klant-x-t-1-web"]);
            assert!(is_symlink(&f.parent.join("klant-x-notes")) && is_symlink(&f.parent.join("mine-api")));
            assert!(is_symlink(&f.parent.join("klant-x-root")));
            assert!(is_symlink(&f.parent.join("klant-x-api")), "main link kept");
            assert!(f.root.join("main/api").is_dir(), "main checkout kept");

            assert_eq!(remove_all(&f.scope(), &mut warn), vec!["klant-x-api"]);
            assert!(f.root.join("main/api").is_dir(), "main checkout kept");
            assert!(is_symlink(&f.parent.join("klant-x-notes")) && is_symlink(&f.parent.join("klant-x-root")));
        }

        #[test]
        fn single_repo_links_the_ticket_folder() {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join("solo");
            fs::create_dir_all(root.join("main")).unwrap();
            fs::create_dir_all(root.join("T-1")).unwrap();
            let scope = LinkScope { root: &root, name: "solo", single_repo: true };
            let mut warn = |_: String| {};
            assert_eq!(create(&scope, "main", "solo", &mut warn).as_deref(), Some("solo-main"));
            assert_eq!(create(&scope, "T-1", "solo", &mut warn).as_deref(), Some("solo-t-1"));
            assert_eq!(resolve(&tmp.path().join("solo-t-1")).unwrap(), root.join("T-1"));
            assert_eq!(remove(&scope, "T-1", "solo").unwrap().as_deref(), Some("solo-t-1"));
            assert!(root.join("T-1").is_dir());
        }
    }
}
