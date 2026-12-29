//! The data behind the file tree: which folders are open, what is in them, and the flat list of
//! rows that is drawn. No GPUI here, so it can be unit tested. Folder contents are loaded lazily
//! (`load_dir`, on a background thread) when a folder is first opened.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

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

/// What a folder's rows were read from, cheap to check again (no listing, no git): the times of
/// the folder, of the folders joined into its rows, and of the ignore files that apply. A
/// folder only gets or loses entries when its own time changes, so a refresh skips a folder
/// whose stamp is the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirStamp(Vec<Option<SystemTime>>);

impl DirStamp {
    /// The stamp of `dir` as read into `nodes`. Blocking: call it on the background executor.
    pub fn of(dir: &Path, nodes: &[Node]) -> Self {
        let time = |path: &Path| std::fs::metadata(path).and_then(|meta| meta.modified()).ok();
        let mut times = vec![time(dir)];
        // the folders of each row, "a" and "b" of "a / b": what they hold decides the chain,
        // their ignore files whether it is dimmed
        for node in nodes.iter().filter(|node| node.is_dir) {
            let mut at = node.path.as_path();
            while at != dir && at.starts_with(dir) {
                times.push(time(at));
                times.push(time(&at.join(".gitignore")));
                let Some(up) = at.parent() else { break };
                at = up;
            }
        }
        // the ignore files from here up to the repo's root
        let mut at = Some(dir);
        while let Some(folder) = at {
            times.push(time(&folder.join(".gitignore")));
            if folder.join(".git").exists() {
                times.push(time(&folder.join(".git/info/exclude")));
                break;
            }
            at = folder.parent();
        }
        DirStamp(times)
    }

    /// Something in it changed after `since` (less a margin for file systems that keep times
    /// coarsely): what was read with it may already be out of date.
    fn changed_after(&self, since: SystemTime) -> bool {
        let since = since.checked_sub(Duration::from_secs(2)).unwrap_or(since);
        self.0.iter().flatten().any(|time| *time >= since)
    }
}

/// What a folder was last read as: its stamp and its rows.
pub type Known = (DirStamp, Vec<Node>);

/// Reads `dir` again for a refresh, unless it is as `known` (its stamp and rows) says. `None`:
/// unchanged. The stamp is left out (so the next refresh reads again) when the folder changed
/// while it was read.
pub fn reload_dir(dir: &Path, known: Option<(&DirStamp, &[Node])>) -> Option<(Vec<Node>, Option<DirStamp>)> {
    if let Some((stamp, nodes)) = known {
        if DirStamp::of(dir, nodes) == *stamp {
            return None;
        }
    }
    let started = SystemTime::now();
    let nodes = load_dir(dir);
    let stamp = Some(DirStamp::of(dir, &nodes)).filter(|stamp| !stamp.changed_after(started));
    Some((nodes, stamp))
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
    /// What each loaded folder was read from; missing: read it again on the next refresh.
    stamps: HashMap<PathBuf, DirStamp>,
}

impl TreeModel {
    /// A tree with every root open (nothing loaded yet) plus the given open folders.
    pub fn new(roots: Vec<RepoRoot>, expanded: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut open: HashSet<PathBuf> = expanded.into_iter().collect();
        open.extend(roots.iter().map(|r| r.dir.clone()));
        TreeModel { roots, expanded: open, children: HashMap::new(), stamps: HashMap::new() }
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

    /// Opens the folder `dir` and those above it.
    pub fn reveal_dir(&mut self, dir: &Path) {
        if self.roots.iter().any(|root| dir.starts_with(&root.dir)) {
            self.expanded.insert(dir.to_path_buf());
            self.reveal(dir);
        }
    }

    /// Folders that were moved stay open where they are now.
    pub fn moved(&mut self, moves: &[(PathBuf, PathBuf)]) {
        self.expanded = self.expanded.drain().map(|dir| moved_path(&dir, moves).unwrap_or(dir)).collect();
        self.children.retain(|dir, _| moved_path(dir, moves).is_none());
        self.stamps.retain(|dir, _| moved_path(dir, moves).is_none());
    }

    /// Whether the folder's contents differ from what it had.
    pub fn set_children(&mut self, dir: PathBuf, nodes: Vec<Node>, stamp: Option<DirStamp>) -> bool {
        match stamp {
            Some(stamp) => self.stamps.insert(dir.clone(), stamp),
            None => self.stamps.remove(&dir),
        };
        if self.children.get(&dir) == Some(&nodes) {
            return false;
        }
        self.children.insert(dir, nodes);
        true
    }

    /// What `dir` was last read as, for [`reload_dir`].
    pub fn known(&self, dir: &Path) -> Option<Known> {
        Some((self.stamps.get(dir)?.clone(), self.children.get(dir)?.clone()))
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

/// The row that shows `path`: its own, or the one of the joined folders it is part of ("a" in
/// "a / b").
pub fn row_of(rows: &[Row], path: &Path) -> Option<usize> {
    rows.iter().position(|row| row.path == path).or_else(|| {
        rows.iter().enumerate().position(|(ix, row)| {
            // joined: nothing between the folder it is listed under and the row itself has a row
            let parent = rows[..ix].iter().rev().find(|above| above.depth < row.depth);
            row.kind == RowKind::Dir && row.path.starts_with(path) && parent.is_some_and(|parent| path.starts_with(&parent.path))
        })
    })
}

/// The rows as text for an agent (`files_list`), one path per line taken from `base`, at most
/// `max` of them.
pub fn describe_rows(rows: &[Row], base: &Path, changes: &Changes, selection: &Selection, active: Option<&Path>, max: usize) -> String {
    let mut lines: Vec<String> = rows
        .iter()
        .take(max)
        .map(|row| {
            let path = match row.path.strip_prefix(base) {
                Ok(rest) if rest.as_os_str().is_empty() => ".".to_string(),
                Ok(rest) => rest.display().to_string(),
                Err(_) => row.path.display().to_string(),
            };
            let mut notes = Vec::new();
            if row.kind != RowKind::File && !row.expanded {
                notes.push("closed");
            }
            match changes.of(&row.path) {
                Some(Change::Added) => notes.push("new"),
                Some(Change::Modified) => notes.push("modified"),
                None => {}
            }
            if row.ignored {
                notes.push("ignored by git");
            }
            if selection.contains(&row.path) {
                notes.push("selected");
            }
            if active == Some(row.path.as_path()) {
                notes.push("open in the editor");
            }
            let slash = if row.kind == RowKind::File { "" } else { "/" };
            let notes = if notes.is_empty() { String::new() } else { format!(" ({})", notes.join(", ")) };
            format!("{path}{slash}{notes}")
        })
        .collect();
    if rows.len() > max {
        lines.push(format!("… and {} more. Give path to list one folder.", rows.len() - max));
    }
    lines.join("\n")
}

/// The selected rows of the tree, by path, so a selection outlives a reload. As in PhpStorm: a
/// click selects one row, Cmd+click adds or removes one, Shift+click selects the rows between
/// the anchor (the last row clicked without Shift) and the clicked one.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Selection {
    paths: Vec<PathBuf>,
    /// Where a Shift range starts.
    anchor: Option<PathBuf>,
    /// The row the keyboard moves from: the last one clicked or moved to.
    lead: Option<PathBuf>,
}

impl Selection {
    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.paths.iter().any(|p| p == path)
    }

    pub fn lead(&self) -> Option<&Path> {
        self.lead.as_deref()
    }

    /// Only `path`.
    pub fn select(&mut self, path: &Path) {
        self.paths = vec![path.to_path_buf()];
        self.anchor = Some(path.to_path_buf());
        self.lead = Some(path.to_path_buf());
    }

    /// Cmd+click: adds `path`, or takes it out when it was in.
    pub fn toggle(&mut self, path: &Path) {
        if let Some(at) = self.paths.iter().position(|p| p == path) {
            self.paths.remove(at);
        } else {
            self.paths.push(path.to_path_buf());
        }
        self.anchor = Some(path.to_path_buf());
        self.lead = Some(path.to_path_buf());
    }

    /// Shift+click or Shift+arrow: the rows from the anchor to `path`, ends included.
    pub fn extend(&mut self, rows: &[Row], path: &Path) {
        let to = rows.iter().position(|r| r.path == path);
        let from = self.anchor.as_ref().and_then(|a| rows.iter().position(|r| r.path == *a));
        let (Some(from), Some(to)) = (from.or(to), to) else {
            return;
        };
        let (start, end) = (from.min(to), from.max(to));
        self.paths = rows[start..=end].iter().map(|r| r.path.clone()).collect();
        self.anchor = Some(rows[from].path.clone());
        self.lead = Some(path.to_path_buf());
    }

    /// Every row.
    pub fn select_all(&mut self, rows: &[Row]) {
        self.paths = rows.iter().map(|r| r.path.clone()).collect();
        if self.lead.is_none() {
            self.lead = rows.first().map(|r| r.path.clone());
        }
    }

    /// Forgets what is no longer a row (closed into a folder, deleted, renamed).
    pub fn retain_rows(&mut self, rows: &[Row]) {
        let shown = |p: &PathBuf| rows.iter().any(|r| r.path == *p);
        self.paths.retain(shown);
        if !self.anchor.as_ref().is_some_and(shown) {
            self.anchor = None;
        }
        if !self.lead.as_ref().is_some_and(shown) {
            self.lead = self.paths.last().cloned();
        }
    }

    /// The selected paths in the order of the rows, without those inside another selected
    /// folder (deleting the folder takes them along) and without repo roots: what Delete and
    /// the like act on. One pass, as the tree asks for it on every draw: the rows inside a
    /// folder come right after it.
    pub fn top_level(&self, rows: &[Row]) -> Vec<PathBuf> {
        let selected: HashSet<&Path> = self.paths.iter().map(PathBuf::as_path).collect();
        let mut top: Vec<PathBuf> = Vec::new();
        for row in rows {
            let inside = top.last().is_some_and(|folder| row.path.starts_with(folder));
            if !inside && !matches!(row.kind, RowKind::Root(_)) && selected.contains(row.path.as_path()) {
                top.push(row.path.clone());
            }
        }
        top
    }

    /// The row to select once the selected rows are deleted: the first one below them that is
    /// not inside them, else the nearest one above.
    pub fn after_delete(&self, rows: &[Row]) -> Option<PathBuf> {
        let gone = self.top_level(rows);
        let kept = |r: &&Row| !gone.iter().any(|g| r.path.starts_with(g));
        let last = rows.iter().rposition(|r| gone.contains(&r.path))?;
        let first = rows.iter().position(|r| gone.contains(&r.path))?;
        rows[last + 1..].iter().find(kept).or_else(|| rows[..first].iter().rev().find(kept)).map(|r| r.path.clone())
    }
}

/// Where `path` is after `moves` (from, to), when it or a folder above it was moved.
pub fn moved_path(path: &Path, moves: &[(PathBuf, PathBuf)]) -> Option<PathBuf> {
    moves.iter().find_map(|(from, to)| {
        let rest = path.strip_prefix(from).ok()?;
        // joining nothing would add a slash
        Some(if rest.as_os_str().is_empty() { to.clone() } else { to.join(rest) })
    })
}

/// What dropping files on a folder of the tree does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drop {
    /// They are in the tree already.
    Move,
    /// They come from elsewhere (Finder, another workspace).
    Copy,
}

/// What dropping `paths` on `dir` does; `None` when they can not go there: a folder into itself,
/// a repo root, or files that are all in `dir` already.
pub fn drop_on(roots: &[RepoRoot], dir: &Path, paths: &[PathBuf]) -> Option<Drop> {
    let holds_root = |path: &PathBuf| roots.iter().any(|root| root.dir.starts_with(path));
    if paths.iter().any(|path| dir.starts_with(path) || holds_root(path)) || paths.iter().all(|path| path.parent() == Some(dir)) {
        return None;
    }
    let inside = paths.iter().all(|path| roots.iter().any(|root| path.starts_with(&root.dir)));
    Some(if inside { Drop::Move } else { Drop::Copy })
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
    use super::{describe_rows, drop_on, load_dir, row_of, Row, moved_path, reload_dir, Drop, Change, Changes, DirStamp, Node, RepoRoot, RowKind, Selection, TreeModel};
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
        tree.set_children("/t/backend".into(), vec![node("/t/backend/app", "app", true), node("/t/backend/a.php", "a.php", false)], None);
        tree.set_children("/t/frontend".into(), vec![node("/t/frontend/nuxt.config.ts", "nuxt.config.ts", false)], None);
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
        tree.set_children("/t/backend/app".into(), vec![node("/t/backend/app/User.php", "User.php", false)], None);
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
    fn dropping_moves_inside_the_tree_and_copies_from_outside() {
        let tree = model();
        let on = |dir: &str, paths: &[&str]| drop_on(tree.roots(), Path::new(dir), &paths.iter().map(PathBuf::from).collect::<Vec<_>>());
        assert_eq!(on("/t/backend/app", &["/t/backend/a.php"]), Some(Drop::Move));
        assert_eq!(on("/t/frontend", &["/t/backend/a.php"]), Some(Drop::Move), "to another repo");
        assert_eq!(on("/t/backend/app", &["/Users/me/logo.png"]), Some(Drop::Copy));
        assert_eq!(on("/t/backend", &["/t/backend/a.php"]), None, "is there already");
        assert_eq!(on("/t/backend", &["/t/backend/a.php", "/t/backend/app/b.php"]), Some(Drop::Move));
        assert_eq!(on("/t/backend/app/Http", &["/t/backend/app"]), None, "into itself");
        assert_eq!(on("/t/backend/app", &["/t/backend/app"]), None);
        assert_eq!(on("/t/backend/app", &["/t/frontend"]), None, "a repo stays where it is");
        assert_eq!(on("/t/backend/app", &["/t"]), None);
    }

    #[test]
    fn a_moved_folder_stays_open() {
        let mut tree = model();
        tree.toggle(Path::new("/t/backend/app"));
        tree.set_children("/t/backend/app".into(), vec![], None);
        let moves = [(PathBuf::from("/t/backend/app"), PathBuf::from("/t/frontend/app"))];
        tree.moved(&moves);
        assert_eq!(tree.expanded_dirs(), [PathBuf::from("/t/frontend/app")]);
        tree.set_children("/t/frontend".into(), vec![node("/t/frontend/app", "app", true)], None);
        assert_eq!(tree.missing(), [PathBuf::from("/t/frontend/app")]);
        assert_eq!(moved_path(Path::new("/t/backend/app/a/b.php"), &moves), Some("/t/frontend/app/a/b.php".into()));
        assert_eq!(moved_path(Path::new("/t/backend/apple"), &moves), None);
    }

    #[test]
    fn selection_click_cmd_and_shift() {
        let mut tree = model();
        tree.toggle(Path::new("/t/backend/app"));
        tree.set_children("/t/backend/app".into(), vec![node("/t/backend/app/User.php", "User.php", false)], None);
        // backend, app, User.php, a.php, frontend, nuxt.config.ts
        let rows = tree.rows();
        let p = |s: &str| PathBuf::from(s);
        let mut sel = Selection::default();

        sel.select(Path::new("/t/backend/app/User.php"));
        sel.extend(&rows, Path::new("/t/frontend/nuxt.config.ts"));
        assert_eq!(sel.paths(), [p("/t/backend/app/User.php"), p("/t/backend/a.php"), p("/t/frontend"), p("/t/frontend/nuxt.config.ts")]);
        // Shift again starts from the same anchor.
        sel.extend(&rows, Path::new("/t/backend/app"));
        assert_eq!(sel.paths(), [p("/t/backend/app"), p("/t/backend/app/User.php")]);
        assert_eq!(sel.lead(), Some(Path::new("/t/backend/app")));

        sel.toggle(Path::new("/t/backend/a.php"));
        sel.toggle(Path::new("/t/backend/app/User.php"));
        assert_eq!(sel.paths(), [p("/t/backend/app"), p("/t/backend/a.php")]);

        // A file inside a selected folder goes with the folder; roots are never deleted.
        sel.select_all(&rows);
        assert_eq!(sel.top_level(&rows), [p("/t/backend/app"), p("/t/backend/a.php"), p("/t/frontend/nuxt.config.ts")]);
    }

    #[test]
    fn selection_after_delete_and_reload() {
        let rows = model().rows(); // backend, app, a.php, frontend, nuxt.config.ts
        let mut sel = Selection::default();
        sel.select(Path::new("/t/backend/a.php"));
        assert_eq!(sel.after_delete(&rows), Some(PathBuf::from("/t/frontend")));
        sel.select(Path::new("/t/frontend/nuxt.config.ts"));
        assert_eq!(sel.after_delete(&rows), Some(PathBuf::from("/t/frontend")));

        sel.toggle(Path::new("/t/backend/app"));
        sel.retain_rows(&rows[..3]);
        assert_eq!(sel.paths(), [PathBuf::from("/t/backend/app")]);
        assert_eq!(sel.lead(), Some(Path::new("/t/backend/app")));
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
    fn an_agent_reads_the_rows_and_finds_joined_folders() {
        let row = |path: &str, depth: usize, kind: RowKind, expanded: bool| Row {
            path: PathBuf::from(path),
            label: String::new(),
            depth,
            kind,
            expanded,
            ignored: path.ends_with("dist"),
        };
        let rows = [
            row("/w", 0, RowKind::Root(0), true),
            row("/w/a/b", 1, RowKind::Dir, true),
            row("/w/a/b/c", 2, RowKind::Dir, false),
            row("/w/dist", 1, RowKind::Dir, false),
            row("/w/x.mp4", 1, RowKind::File, false),
        ];
        assert_eq!(row_of(&rows, Path::new("/w/x.mp4")), Some(4));
        assert_eq!(row_of(&rows, Path::new("/w/a")), Some(1), "joined into a / b");
        assert_eq!(row_of(&rows, Path::new("/w/gone")), None);
        assert_eq!(row_of(&rows, Path::new("/")), None);

        let mut selection = Selection::default();
        selection.select(Path::new("/w/x.mp4"));
        let changes = Changes { added_dirs: vec!["/w/x.mp4".into()], ..Default::default() };
        let text = |max| describe_rows(&rows, Path::new("/w"), &changes, &selection, Some(Path::new("/w/x.mp4")), max);
        assert_eq!(
            text(9),
            "./\na/b/\na/b/c/ (closed)\ndist/ (closed, ignored by git)\nx.mp4 (new, selected, open in the editor)"
        );
        assert_eq!(text(1), "./\n… and 4 more. Give path to list one folder.");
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

    #[test]
    fn reload_skips_a_folder_until_it_or_a_joined_folder_or_an_ignore_file_changes() {
        let tmp = std::env::temp_dir().join(format!("ws-tree-reload-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("a/b")).unwrap();
        fs::write(tmp.join("a/b/x.txt"), "").unwrap();
        fs::write(tmp.join("f.txt"), "").unwrap();
        let (nodes, stamp) = reload_dir(&tmp, None).unwrap();
        let labels = |nodes: &[Node]| nodes.iter().map(|n| n.label.clone()).collect::<Vec<_>>();
        assert_eq!(labels(&nodes), ["a / b", "f.txt"]);
        // read just now: not trusted yet, so this reads again
        assert!(stamp.is_none());
        let stamp = DirStamp::of(&tmp, &nodes);
        assert!(reload_dir(&tmp, Some((&stamp, &nodes))).is_none());
        // a file's text changes nothing in the tree
        fs::write(tmp.join("f.txt"), "more").unwrap();
        assert!(reload_dir(&tmp, Some((&stamp, &nodes))).is_none());
        // a second entry in "a" breaks the chain: "a" changed, not the folder itself
        std::thread::sleep(std::time::Duration::from_millis(10));
        fs::write(tmp.join("a/y.txt"), "").unwrap();
        let (nodes2, _) = reload_dir(&tmp, Some((&stamp, &nodes))).unwrap();
        assert_eq!(labels(&nodes2), ["a", "f.txt"]);
        // an ignore file that comes or changes reads again
        let stamp2 = DirStamp::of(&tmp, &nodes2);
        assert!(reload_dir(&tmp, Some((&stamp2, &nodes2))).is_none());
        fs::write(tmp.join(".gitignore"), "f.txt\n").unwrap();
        assert!(reload_dir(&tmp, Some((&stamp2, &nodes2))).is_some());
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
