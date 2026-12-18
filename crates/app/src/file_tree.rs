//! The data behind the file tree: which folders are open, what is in them, and the flat list of
//! rows that is drawn. No GPUI here, so it can be unit tested. Folder contents are loaded lazily
//! (`load_dir`, on a background thread) when a folder is first opened.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use tandom_core::api::{self, FileChange, RepoStatus};

/// How many single-folder levels are joined into one row ("app / Http / Controllers").
const MAX_CHAIN: usize = 8;

/// One entry of a folder as shown in the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    /// The file, or the deepest folder of a joined chain.
    pub path: PathBuf,
    /// "name", or "a / b / c" for a chain of folders that each hold only the next one.
    pub label: String,
    pub is_dir: bool,
    /// Ignored by git: shown dimmed, as it never goes into a commit.
    pub ignored: bool,
}

/// Reads one folder. Blocking: call it on the background executor. A folder whose only entry
/// is another folder is joined with it into one row, as IDEs do. Which entries git ignores is
/// asked with one git call per folder.
pub fn load_dir(dir: &Path) -> Vec<Node> {
    let mut nodes: Vec<Node> = api::list_dir(dir)
        .into_iter()
        .map(|entry| {
            let mut node = Node { path: entry.path, label: entry.name, is_dir: entry.is_dir, ignored: false };
            if node.is_dir {
                for _ in 0..MAX_CHAIN {
                    let mut inside = api::list_dir(&node.path);
                    if inside.len() != 1 || !inside[0].is_dir {
                        break;
                    }
                    let only = inside.remove(0);
                    node.label = format!("{} / {}", node.label, only.name);
                    node.path = only.path;
                }
            }
            node
        })
        .collect();
    // The deepest folder of a chain is asked, so "a / b" is dimmed when "b" is ignored.
    let relative: Vec<String> = nodes
        .iter()
        .filter_map(|node| node.path.strip_prefix(dir).ok().map(|p| p.to_string_lossy().into_owned()))
        .collect();
    if relative.len() == nodes.len() && !relative.is_empty() {
        let ignored = api::git_ignored(dir, &relative);
        for (node, path) in nodes.iter_mut().zip(&relative) {
            node.ignored = ignored.contains(path);
        }
    }
    nodes
}

/// A repo of the ticket: one root of the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoRoot {
    pub name: String,
    pub dir: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    /// A repo root; the index into the roots.
    Root(usize),
    Dir,
    File,
}

/// One drawn row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub path: PathBuf,
    pub label: String,
    pub depth: usize,
    pub kind: RowKind,
    pub expanded: bool,
    /// Ignored by git, itself or through a folder above it.
    pub ignored: bool,
}

#[derive(Debug, Default)]
pub struct TreeModel {
    roots: Vec<RepoRoot>,
    expanded: HashSet<PathBuf>,
    children: HashMap<PathBuf, Vec<Node>>,
}

impl TreeModel {
    /// A tree with every root open (nothing loaded yet) plus the given open folders.
    pub fn new(roots: Vec<RepoRoot>, expanded: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut open: HashSet<PathBuf> = expanded.into_iter().collect();
        open.extend(roots.iter().map(|r| r.dir.clone()));
        TreeModel { roots, expanded: open, children: HashMap::new() }
    }

    pub fn roots(&self) -> &[RepoRoot] {
        &self.roots
    }

    /// The rows to draw, top to bottom.
    pub fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for (ix, root) in self.roots.iter().enumerate() {
            let expanded = self.expanded.contains(&root.dir);
            rows.push(Row { path: root.dir.clone(), label: root.name.clone(), depth: 0, kind: RowKind::Root(ix), expanded, ignored: false });
            if expanded {
                self.push_children(&root.dir, 1, false, &mut rows);
            }
        }
        rows
    }

    fn push_children(&self, dir: &Path, depth: usize, ignored: bool, rows: &mut Vec<Row>) {
        let Some(nodes) = self.children.get(dir) else {
            return;
        };
        for node in nodes {
            let expanded = node.is_dir && self.expanded.contains(&node.path);
            let ignored = ignored || node.ignored;
            rows.push(Row {
                path: node.path.clone(),
                label: node.label.clone(),
                depth,
                kind: if node.is_dir { RowKind::Dir } else { RowKind::File },
                expanded,
                ignored,
            });
            if expanded {
                self.push_children(&node.path, depth + 1, ignored, rows);
            }
        }
    }

    /// Opens or closes a folder.
    pub fn toggle(&mut self, dir: &Path) {
        if !self.expanded.remove(dir) {
            self.expanded.insert(dir.to_path_buf());
        }
    }

    /// Opens every folder between a root and `file`, so the file's row exists once the folders
    /// are loaded.
    pub fn reveal(&mut self, file: &Path) {
        let Some(root) = self.roots.iter().find(|r| file.starts_with(&r.dir)) else {
            return;
        };
        let mut dir = file.parent();
        while let Some(d) = dir {
            if !d.starts_with(&root.dir) {
                break;
            }
            self.expanded.insert(d.to_path_buf());
            dir = d.parent();
        }
    }

    pub fn set_children(&mut self, dir: PathBuf, nodes: Vec<Node>) {
        self.children.insert(dir, nodes);
    }

    /// Open folders that are on screen but whose contents were not read yet.
    pub fn missing(&self) -> Vec<PathBuf> {
        self.visible_open_dirs().into_iter().filter(|d| !self.children.contains_key(d)).collect()
    }

    /// Open folders that are on screen and loaded: what a refresh has to read again.
    pub fn loaded(&self) -> Vec<PathBuf> {
        self.visible_open_dirs().into_iter().filter(|d| self.children.contains_key(d)).collect()
    }

    fn visible_open_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        let mut todo: Vec<&Path> = self.roots.iter().map(|r| r.dir.as_path()).filter(|d| self.expanded.contains(*d)).collect();
        while let Some(dir) = todo.pop() {
            dirs.push(dir.to_path_buf());
            if let Some(nodes) = self.children.get(dir) {
                todo.extend(nodes.iter().filter(|n| n.is_dir && self.expanded.contains(&n.path)).map(|n| n.path.as_path()));
            }
        }
        dirs
    }

    /// The open folders that are not roots, sorted, to remember between runs.
    pub fn expanded_dirs(&self) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> =
            self.expanded.iter().filter(|d| !self.roots.iter().any(|r| r.dir == **d)).cloned().collect();
        dirs.sort();
        dirs
    }
}

/// How a file's name is coloured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Modified,
    Added,
}

/// Changed files of all repos of a ticket, by absolute path.
#[derive(Debug, Default)]
pub struct Changes {
    files: HashMap<PathBuf, Change>,
    /// Untracked folders: git reports them as one entry, everything inside is new.
    added_dirs: Vec<PathBuf>,
}

impl Changes {
    pub fn from_statuses<'a>(repos: impl IntoIterator<Item = (&'a Path, &'a RepoStatus)>) -> Self {
        let mut changes = Changes::default();
        for (dir, status) in repos {
            for FileChange { path, kind, .. } in &status.files {
                let change = match kind.as_str() {
                    "?" | "A" => Change::Added,
                    "D" => continue,
                    _ => Change::Modified,
                };
                let full = dir.join(path.trim_end_matches('/'));
                if path.ends_with('/') {
                    changes.added_dirs.push(full);
                } else {
                    changes.files.insert(full, change);
                }
            }
        }
        changes
    }

    pub fn of(&self, file: &Path) -> Option<Change> {
        if let Some(change) = self.files.get(file) {
            return Some(*change);
        }
        self.added_dirs.iter().any(|dir| file.starts_with(dir)).then_some(Change::Added)
    }
}

#[cfg(test)]
mod tests {
    use super::{load_dir, Change, Changes, Node, RepoRoot, RowKind, TreeModel};
    use std::fs;
    use std::path::{Path, PathBuf};
    use tandom_core::api::{FileChange, RepoStatus};

    fn node(path: &str, label: &str, is_dir: bool) -> Node {
        Node { path: PathBuf::from(path), label: label.into(), is_dir, ignored: false }
    }

    fn model() -> TreeModel {
        let roots = vec![
            RepoRoot { name: "backend".into(), dir: "/t/backend".into() },
            RepoRoot { name: "frontend".into(), dir: "/t/frontend".into() },
        ];
        let mut tree = TreeModel::new(roots, []);
        tree.set_children("/t/backend".into(), vec![node("/t/backend/app", "app", true), node("/t/backend/a.php", "a.php", false)]);
        tree.set_children("/t/frontend".into(), vec![node("/t/frontend/nuxt.config.ts", "nuxt.config.ts", false)]);
        tree
    }

    #[test]
    fn rows_follow_roots_and_open_folders() {
        let mut tree = model();
        let labels = |tree: &TreeModel| tree.rows().iter().map(|r| format!("{}{}", "  ".repeat(r.depth), r.label)).collect::<Vec<_>>();
        assert_eq!(labels(&tree), ["backend", "  app", "  a.php", "frontend", "  nuxt.config.ts"]);
        assert_eq!(tree.rows()[0].kind, RowKind::Root(0));
        assert!(tree.missing().is_empty());

        tree.toggle(Path::new("/t/backend/app"));
        assert_eq!(tree.missing(), [PathBuf::from("/t/backend/app")]);
        tree.set_children("/t/backend/app".into(), vec![node("/t/backend/app/User.php", "User.php", false)]);
        assert_eq!(labels(&tree), ["backend", "  app", "    User.php", "  a.php", "frontend", "  nuxt.config.ts"]);
        assert!(tree.rows()[1].expanded);
        assert_eq!(tree.expanded_dirs(), [PathBuf::from("/t/backend/app")]);
        assert_eq!(tree.loaded().len(), 3);

        tree.toggle(Path::new("/t/backend"));
        assert_eq!(labels(&tree), ["backend", "frontend", "  nuxt.config.ts"]);
        // A closed root hides its open folders from refreshes.
        assert_eq!(tree.loaded(), [PathBuf::from("/t/frontend")]);
    }

    #[test]
    fn reveal_opens_the_folders_above_a_file() {
        let mut tree = model();
        tree.reveal(Path::new("/t/backend/app/Http/Kernel.php"));
        assert_eq!(tree.missing(), [PathBuf::from("/t/backend/app")]);
        assert!(tree.expanded_dirs().contains(&PathBuf::from("/t/backend/app/Http")));
        tree.reveal(Path::new("/elsewhere/x.php"));
        assert_eq!(tree.expanded_dirs().len(), 2);
    }

    #[test]
    fn load_dir_joins_single_folder_chains() {
        let tmp = tempfile_dir();
        fs::create_dir_all(tmp.join("app/Http/Controllers")).unwrap();
        fs::write(tmp.join("app/Http/Controllers/A.php"), "").unwrap();
        fs::write(tmp.join("app/Http/Controllers/B.php"), "").unwrap();
        fs::create_dir_all(tmp.join("routes")).unwrap();
        fs::write(tmp.join("routes/api.php"), "").unwrap();
        fs::create_dir_all(tmp.join("empty")).unwrap();
        fs::write(tmp.join("composer.json"), "{}").unwrap();
        let nodes = load_dir(&tmp);
        let labels: Vec<&str> = nodes.iter().map(|n| n.label.as_str()).collect();
        assert_eq!(labels, ["app / Http / Controllers", "empty", "routes", "composer.json"]);
        assert_eq!(nodes[0].path, tmp.join("app/Http/Controllers"));
        assert!(nodes[1].is_dir);
        let _ = fs::remove_dir_all(&tmp);
    }

    fn tempfile_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ws-tree-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn changes_colour_files_and_everything_in_untracked_folders() {
        let change = |path: &str, kind: &str| FileChange { path: path.into(), kind: kind.into(), staged: false };
        let status = RepoStatus {
            files: vec![change("routes/api.php", "M"), change("new.php", "?"), change("pages/", "?"), change("gone.php", "D")],
            ..RepoStatus::default()
        };
        let changes = Changes::from_statuses([(Path::new("/t/backend"), &status)]);
        assert_eq!(changes.of(Path::new("/t/backend/routes/api.php")), Some(Change::Modified));
        assert_eq!(changes.of(Path::new("/t/backend/new.php")), Some(Change::Added));
        assert_eq!(changes.of(Path::new("/t/backend/pages/login.vue")), Some(Change::Added));
        assert_eq!(changes.of(Path::new("/t/backend/gone.php")), None);
        assert_eq!(changes.of(Path::new("/t/backend/routes")), None);
    }
}
