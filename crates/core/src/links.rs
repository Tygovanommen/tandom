//! Symlinks next to the workspace, so tools that only look one folder deep (Herd, Valet, ...) find
//! every repo. Ported from the plugin's Links.
//!
//! ```text
//!   ~/PhpstormProjects/klant-x-backend           -> klant-x/main/backend
//!   ~/PhpstormProjects/klant-x-login-42-backend  -> klant-x/LOGIN-42/backend
//!   ~/PhpstormProjects/klant-x-login-42          -> klant-x/LOGIN-42          (single-repo workspace)
//! ```
//! Never replaces anything that is already there; only removes links into a finished ticket, or
//! links of this workspace whose target is gone. When creating a link fails the caller gets a
//! warning, never an error. Switched off in Settings ([`set_enabled`]) none are made.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::copy::{exists_no_follow, remove_link};

/// The switch in Settings ([`crate::state::UiSettings::site_links`]).
static ENABLED: AtomicBool = AtomicBool::new(true);

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Whether Herd or Valet is set up for the user with this home folder: what the links are for.
pub fn has_site_server(home: &Path) -> bool {
    ["Library/Application Support/Herd", ".config/valet", ".valet"].iter().any(|dir| home.join(dir).is_dir())
}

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
/// not be made; `warn` is told why when that needs attention. Never replaces anything. Does
/// nothing while the links are off.
pub fn create(scope: &LinkScope, ticket: &str, repo: &str, warn: &mut dyn FnMut(String)) -> Option<String> {
    if !enabled() {
        return None;
    }
    let parent = links_dir(scope)?;
    let target = checkout_dir(scope, ticket, repo);
    if !crate::fsutil::is_real_dir(&target) {
        return None;
    }
    let name = link_name(scope, ticket, repo);
    if name.is_empty() {
        return None;
    }
    let link = parent.join(&name);
    if link.is_symlink() {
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
            warn(format!("Could not create link {}: {e}", link.display()));
            None
        }
    }
}

fn symlink_dir(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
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
    if !link.is_symlink() {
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
    fn finds_herd_and_valet() {
        let home = tempfile::tempdir().unwrap();
        assert!(!has_site_server(home.path()));
        fs::create_dir_all(home.path().join(".config/valet")).unwrap();
        assert!(has_site_server(home.path()));
    }

    #[test]
    fn normalize_is_lexical() {
        assert_eq!(normalize(Path::new("/a/b/../c/./d")), PathBuf::from("/a/c/d"));
        assert_eq!(normalize(Path::new("/../a")), PathBuf::from("/a"));
        assert!(normalize(Path::new("x/y")).is_absolute());
    }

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

            assert!(!taken.is_symlink() && taken.join("mine.txt").is_file(), "existing folder untouched");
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
            assert!(f.parent.join("klant-x-t-1-web").is_symlink(), "foreign link kept");

            // a real folder with the link's name is not removed
            fs::create_dir_all(f.root.join("T-2/api")).unwrap();
            fs::create_dir(f.parent.join("klant-x-t-2-api")).unwrap();
            assert_eq!(remove(&f.scope(), "T-2", "api").unwrap(), None);
            assert!(f.parent.join("klant-x-t-2-api").is_dir());

            assert_eq!(remove(&f.scope(), "T-1", "api").unwrap().as_deref(), Some("klant-x-t-1-api"));
            assert!(!exists_no_follow(&f.parent.join("klant-x-t-1-api")), "link removed");
            assert!(f.root.join("T-1/api/README.md").is_file(), "its target is kept");
            assert!(f.parent.join("klant-x-api").is_symlink(), "main's link kept");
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
            assert!(f.parent.join("klant-x-t-1-api").is_symlink());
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
