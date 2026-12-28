//! Undoing what an agent did in one turn, in every repo it worked in.
//!
//! A [`Snapshot`] is the state of the files of some checkouts at one moment, new files included;
//! one is taken before a turn and one after it. [`changes`] says which files differ between two,
//! and [`restore`] puts files back.
//!
//! A snapshot is a git tree, written through a copy of the index: the user's own index, branch
//! and stash are not touched, and no ref or commit is made. Git drops such loose objects by itself
//! after some weeks; until then [`crate::turns`] can keep what a turn changed. What git ignores
//! (`.env`, `vendor/`) is not in it, and so is not put back; neither is what happened outside the
//! files, such as commits or a database.
//!
//! [`restore`] only touches a file that still is as the turn left it. One that was changed since,
//! by the user or a later turn, is left alone and reported.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::git::{self, GitResult};

/// A repo that needs longer than this gets no snapshots: the prompt waits for them.
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(10);

/// A repo that needed longer is tried again after this: it may have been the first look at it, or
/// a computer that was busy.
const TRY_SLOW_AGAIN: Duration = Duration::from_secs(10 * 60);

/// What a path holds: git's mode (a file, an executable, a link) and the id of its content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    mode: String,
    oid: String,
}

/// The files of some checkouts at one moment.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// The root of each checkout and its tree. A repo that could not be read is left out.
    trees: Vec<(PathBuf, String)>,
    /// Those that were left out, and whether that is because git was too slow there.
    failed: Vec<(PathBuf, bool)>,
}

impl Snapshot {
    pub fn is_empty(&self) -> bool {
        self.trees.is_empty()
    }

    /// The checkouts that could not be read, and whether git was too slow there: a change in them
    /// is not seen and can not be undone.
    pub fn failed(&self) -> &[(PathBuf, bool)] {
        &self.failed
    }
}

/// One file that differs between two snapshots; `None` is a file that is not there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStep {
    /// The root of its checkout.
    pub repo: PathBuf,
    /// Its path in there, with `/`.
    pub path: String,
    pub before: Option<Entry>,
    pub after: Option<Entry>,
    /// Lines, both 0 for a file that is no text.
    pub added: u32,
    pub removed: u32,
}

impl FileStep {
    pub fn full_path(&self) -> PathBuf {
        self.repo.join(&self.path)
    }

    /// The ids of the contents it needs, to be undone and done again.
    pub(crate) fn contents(&self) -> impl Iterator<Item = &str> {
        [&self.before, &self.after].into_iter().flatten().map(|entry| entry.oid.as_str())
    }

    /// The same change the other way round: restoring that does it again.
    pub fn flipped(&self) -> FileStep {
        FileStep { before: self.after.clone(), after: self.before.clone(), added: self.removed, removed: self.added, ..self.clone() }
    }
}

/// What [`restore`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Restored {
    pub done: Vec<FileStep>,
    /// The files left alone, each with why, in words.
    pub skipped: Vec<(FileStep, String)>,
}

/// An index of our own for one git command after another; gone when dropped.
struct TempIndex(PathBuf);

impl TempIndex {
    fn new() -> TempIndex {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let name = format!("tandom-index-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        TempIndex(std::env::temp_dir().join(name))
    }

    fn git(&self, root: &Path, timeout: Duration, args: &[&str], input: Option<Vec<u8>>) -> GitResult {
        let index = self.0.to_string_lossy();
        // no hook of the user's: `post-index-change` would run for an index that is not theirs
        let mut all = vec!["-c", "core.hooksPath=/dev/null", "-c", "advice.addEmbeddedRepo=false"];
        all.extend(args);
        git::run_input(root, timeout, &all, &[("GIT_INDEX_FILE", &index)], input)
    }
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(self.0.with_extension("lock"));
    }
}

/// *blocking*. The files of the checkouts in `dirs` as they are now. A folder that is no git
/// checkout is left out. A repo that failed, or was too slow shortly before, is in [`Snapshot::failed`].
pub fn snapshot(dirs: &[PathBuf]) -> Snapshot {
    static SLOW: Mutex<Option<HashMap<PathBuf, Instant>>> = Mutex::new(None);
    let was_slow = |dir: &PathBuf| {
        SLOW.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|slow| slow.get(dir)).is_some_and(|at| at.elapsed() < TRY_SLOW_AGAIN)
    };
    // the tree, or whether git was too slow
    let one = |dir: &PathBuf| -> Option<Result<String, bool>> {
        if !git::is_git_dir(dir) {
            return None;
        }
        if was_slow(dir) {
            return Some(Err(true));
        }
        Some(tree_of(dir).map_err(|failed| {
            crate::log::warn(&format!("no snapshot of {}: {}", dir.display(), failed.message()));
            let slow = failed.code.is_none();
            if slow {
                SLOW.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(dir.clone(), Instant::now());
            }
            slow
        }))
    };
    let read: Vec<_> = std::thread::scope(|scope| {
        let running: Vec<_> = dirs.iter().map(|dir| (dir, scope.spawn(move || one(dir)))).collect();
        running.into_iter().map(|(dir, thread)| (dir, thread.join().unwrap_or(Some(Err(false))))).collect()
    });
    let mut taken = Snapshot::default();
    for (dir, result) in read {
        match result {
            Some(Ok(tree)) => taken.trees.push((dir.clone(), tree)),
            Some(Err(slow)) => taken.failed.push((dir.clone(), slow)),
            None => {}
        }
    }
    taken
}

/// Writes the files of the checkout at `root` as a tree. Any failure is an error: a tree without
/// some files would later look like the agent made them.
fn tree_of(root: &Path) -> Result<String, GitResult> {
    let index = TempIndex::new();
    // From the user's index, so git only reads the files that changed since.
    if let Some((own, _)) = git::git_dirs(root) {
        let from = own.join("index");
        let copied = std::fs::metadata(&from).and_then(|meta| {
            std::fs::copy(&from, &index.0)?;
            // Git takes a file as changed when it is not older than the index: a copy that
            // looks newer would hide a change made in the same second.
            std::fs::File::options().write(true).open(&index.0)?.set_modified(meta.modified()?)
        });
        if copied.is_err() {
            let _ = std::fs::remove_file(&index.0);
        }
    }
    let ok = |result: GitResult| if result.ok() { Ok(result) } else { Err(result) };
    ok(index.git(root, SNAPSHOT_TIMEOUT, &["add", "-A", "--", "."], None))?;
    ok(index.git(root, SNAPSHOT_TIMEOUT, &["write-tree"], None)).map(|tree| tree.out())
}

/// *blocking*. The files that differ between two snapshots, in the order of the repos. A repo
/// that is not in both is left out.
pub fn changes(before: &Snapshot, after: &Snapshot) -> Vec<FileStep> {
    let mut steps = Vec::new();
    for (repo, old) in &before.trees {
        let Some((_, new)) = after.trees.iter().find(|(root, _)| root == repo) else {
            continue;
        };
        if old == new {
            continue;
        }
        let diff = |form: &str| git::run(repo, &["diff-tree", "-r", "-z", "--no-renames", form, old, new]);
        let (raw, counts) = (diff("--raw"), diff("--numstat"));
        if !raw.ok() {
            continue;
        }
        let counts: HashMap<&str, (u32, u32)> = counts
            .stdout
            .split('\0')
            .filter_map(|line| {
                let mut parts = line.splitn(3, '\t');
                let (added, removed, path) = (parts.next()?, parts.next()?, parts.next()?);
                Some((path, (added.parse().unwrap_or(0), removed.parse().unwrap_or(0))))
            })
            .collect();
        let mut fields = raw.stdout.split('\0');
        while let (Some(what), Some(path)) = (fields.next(), fields.next()) {
            let what: Vec<&str> = what.trim_start_matches(':').split(' ').collect();
            let [old_mode, new_mode, old_oid, new_oid, ..] = what[..] else {
                break;
            };
            let (before, after) = (entry(old_mode, old_oid), entry(new_mode, new_oid));
            // a submodule or a repo inside the repo is not ours to put back, nor a path that did
            // not survive as text
            if [&before, &after].iter().any(|e| e.as_ref().is_some_and(|e| e.mode == "160000")) || path.contains('\u{fffd}') {
                continue;
            }
            let (added, removed) = counts.get(path).copied().unwrap_or_default();
            steps.push(FileStep { repo: repo.clone(), path: path.to_string(), before, after, added, removed });
        }
    }
    steps
}

fn entry(mode: &str, oid: &str) -> Option<Entry> {
    (mode != "000000").then(|| Entry { mode: mode.to_string(), oid: oid.to_string() })
}

const CHANGED_SINCE: &str = "changed since";

/// Several turns as one, oldest first: each file from before the first of them to after the last.
/// The second list has the files something else changed in between, which can not be undone as one.
pub fn combine(turns: &[Vec<FileStep>]) -> (Vec<FileStep>, Vec<FileStep>) {
    let mut files: Vec<(FileStep, bool)> = Vec::new();
    for step in turns.iter().flatten() {
        match files.iter_mut().find(|(file, _)| file.repo == step.repo && file.path == step.path) {
            Some((file, whole)) => {
                *whole &= file.after == step.before;
                file.after = step.after.clone();
                file.added += step.added;
                file.removed += step.removed;
            }
            None => files.push((step.clone(), true)),
        }
    }
    // made and deleted again: nothing to undo
    files.retain(|(file, whole)| !whole || file.before != file.after);
    let (whole, broken): (Vec<_>, Vec<_>) = files.into_iter().partition(|(_, whole)| *whole);
    let steps = |list: Vec<(FileStep, bool)>| list.into_iter().map(|(file, _)| file).collect();
    (steps(whole), steps(broken))
}

/// *blocking*. Puts each file back to its `before`, when it still is its `after`. The error is
/// for when git could not do it at all.
pub fn restore(steps: &[FileStep]) -> Result<Restored, String> {
    let mut restored = Restored::default();
    let mut repos: Vec<&PathBuf> = Vec::new();
    for step in steps {
        if !repos.contains(&&step.repo) {
            repos.push(&step.repo);
        }
    }
    // read all of them first: a repo that can not be read stops this before anything changed
    let mut now = Vec::new();
    for repo in repos {
        let failed = |result: GitResult| format!("{}: {}", repo.display(), result.message());
        let tree = tree_of(repo).map_err(failed)?;
        let list = git::run(repo, &["ls-tree", "-r", "-z", &tree]);
        if !list.ok() {
            return Err(failed(list));
        }
        let files: HashMap<String, Entry> = list
            .stdout
            .split('\0')
            .filter_map(|line| {
                let (what, path) = line.split_once('\t')?;
                let mut parts = what.split(' ');
                let (mode, oid) = (parts.next()?, parts.nth(1)?);
                Some((path.to_string(), entry(mode, oid)?))
            })
            .collect();
        now.push((repo, files));
    }
    for (repo, files) in now {
        let (mut remove, mut write) = (Vec::new(), Vec::new());
        for step in steps.iter().filter(|step| &step.repo == repo) {
            if files.get(&step.path) != step.after.as_ref() {
                restored.skipped.push((step.clone(), CHANGED_SINCE.into()));
            } else if step.before.is_none() {
                remove.push(step);
            } else {
                write.push(step);
            }
        }
        for step in remove {
            let path = step.full_path();
            match std::fs::remove_file(&path) {
                Ok(()) => {
                    // the folders it was made in, as far as they are empty now
                    let mut folder = path.parent();
                    while let Some(dir) = folder.filter(|dir| *dir != repo.as_path() && std::fs::remove_dir(dir).is_ok()) {
                        folder = dir.parent();
                    }
                    restored.done.push(step.clone());
                }
                Err(e) => restored.skipped.push((step.clone(), e.to_string())),
            }
        }
        write.retain(|step| match in_the_way(repo, step) {
            Some(why) => {
                restored.skipped.push(((*step).clone(), why.into()));
                false
            }
            None => true,
        });
        if write.is_empty() {
            continue;
        }
        // Git writes the files, so line endings, LFS, links and the executable bit are right.
        let index = TempIndex::new();
        let list: String =
            write.iter().filter_map(|step| step.before.as_ref().map(|e| format!("{} {}\t{}\0", e.mode, e.oid, step.path))).collect();
        let mut result = index.git(repo, git::CHANGE_TIMEOUT, &["update-index", "-z", "--index-info"], Some(list.into_bytes()));
        if result.ok() {
            result = index.git(repo, git::CHANGE_TIMEOUT, &["checkout-index", "-a", "-f"], None);
        }
        for step in write {
            if result.ok() {
                restored.done.push(step.clone());
            } else {
                restored.skipped.push((step.clone(), result.message()));
            }
        }
    }
    Ok(restored)
}

/// Why git must not write the file of `step`: it would replace something no snapshot has.
fn in_the_way(repo: &Path, step: &FileStep) -> Option<&'static str> {
    let path = step.full_path();
    let there = path.symlink_metadata().ok();
    if there.as_ref().is_some_and(|meta| meta.is_dir()) {
        return Some("a folder has its name now");
    }
    if step.after.is_none() && there.is_some() {
        return Some("a file git ignores has its name now");
    }
    let mut folders = path.ancestors().skip(1).take_while(|dir| *dir != repo);
    folders.any(|dir| dir.symlink_metadata().is_ok_and(|meta| !meta.is_dir())).then_some("its folder is a file or a link now")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("backend");
        fs::create_dir(&root).unwrap();
        for args in [&["init", "-q"][..], &["config", "user.email", "t@example.com"], &["config", "user.name", "T"]] {
            assert!(git::run(&root, args).ok());
        }
        fs::write(root.join(".gitignore"), ".env\n").unwrap();
        fs::write(root.join("a.txt"), "one\n").unwrap();
        fs::write(root.join("b.txt"), "two\n").unwrap();
        assert!(git::run(&root, &["add", "-A"]).ok());
        assert!(git::run(&root, &["commit", "-qm", "first"]).ok());
        (dir, root)
    }

    fn read(root: &Path, name: &str) -> Option<String> {
        fs::read_to_string(root.join(name)).ok()
    }

    fn snap(root: &Path) -> Snapshot {
        let taken = snapshot(&[root.to_path_buf()]);
        assert!(!taken.is_empty());
        taken
    }

    #[test]
    fn a_turn_is_undone_and_done_again_without_touching_earlier_work() {
        let (_dir, root) = repo();
        // the user's own uncommitted work: edited, new and staged
        fs::write(root.join("a.txt"), "one\nmine\n").unwrap();
        fs::write(root.join("mine.txt"), "mine\n").unwrap();
        assert!(git::run(&root, &["add", "mine.txt"]).ok());
        let status = git::run(&root, &["status", "--porcelain"]).stdout;
        let before = snap(&root);
        assert_eq!(git::run(&root, &["status", "--porcelain"]).stdout, status, "the user's index is as it was");

        fs::write(root.join("a.txt"), "one\nmine\nclaude\n").unwrap();
        fs::remove_file(root.join("b.txt")).unwrap();
        fs::create_dir_all(root.join("new/deep")).unwrap();
        fs::write(root.join("new/deep/ünï code.txt"), "x\n").unwrap();
        let steps = changes(&before, &snap(&root));
        let what: Vec<_> = steps.iter().map(|s| (s.path.as_str(), s.added, s.removed)).collect();
        assert_eq!(what, [("a.txt", 1, 0), ("b.txt", 0, 1), ("new/deep/ünï code.txt", 1, 0)]);

        let undone = restore(&steps).unwrap();
        assert_eq!((undone.done.len(), undone.skipped.len()), (3, 0));
        assert_eq!(read(&root, "a.txt").as_deref(), Some("one\nmine\n"));
        assert_eq!(read(&root, "b.txt").as_deref(), Some("two\n"));
        assert!(!root.join("new").exists(), "the folders it made go too");
        assert_eq!(snap(&root), before);

        let again: Vec<_> = undone.done.iter().map(FileStep::flipped).collect();
        assert_eq!(restore(&again).unwrap().done.len(), 3);
        assert_eq!(read(&root, "a.txt").as_deref(), Some("one\nmine\nclaude\n"));
        assert!(!root.join("b.txt").exists() && root.join("new/deep/ünï code.txt").exists());
    }

    #[test]
    fn a_file_changed_since_is_left_alone() {
        let (_dir, root) = repo();
        let before = snap(&root);
        fs::write(root.join("a.txt"), "claude\n").unwrap();
        fs::write(root.join("b.txt"), "claude\n").unwrap();
        fs::write(root.join("c.txt"), "claude\n").unwrap();
        let steps = changes(&before, &snap(&root));
        fs::write(root.join("a.txt"), "claude\nme\n").unwrap();
        fs::write(root.join("c.txt"), "me\n").unwrap();
        let undone = restore(&steps).unwrap();
        assert_eq!(undone.skipped.iter().map(|(s, _)| s.path.as_str()).collect::<Vec<_>>(), ["a.txt", "c.txt"]);
        assert_eq!(read(&root, "a.txt").as_deref(), Some("claude\nme\n"));
        assert_eq!(read(&root, "b.txt").as_deref(), Some("two\n"));
        assert_eq!(read(&root, "c.txt").as_deref(), Some("me\n"));
    }

    #[test]
    fn an_ignored_file_or_a_link_in_the_way_is_not_overwritten() {
        let (dir, root) = repo();
        fs::create_dir(root.join("sub")).unwrap();
        fs::write(root.join("sub/x.txt"), "x\n").unwrap();
        fs::write(root.join("y.log"), "y\n").unwrap();
        let before = snap(&root);
        fs::remove_dir_all(root.join("sub")).unwrap();
        fs::remove_file(root.join("y.log")).unwrap();
        let steps = changes(&before, &snap(&root));
        assert_eq!(steps.len(), 2);
        // ignored now, so no snapshot has them
        fs::write(root.join(".git/info/exclude"), "sub\n*.log\n").unwrap();
        fs::write(root.join("y.log"), "secret\n").unwrap();
        let outside = dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("sub")).unwrap();
        let undone = restore(&steps).unwrap();
        assert_eq!((undone.done.len(), undone.skipped.len()), (0, 2));
        assert_eq!(read(&root, "y.log").as_deref(), Some("secret\n"));
        assert!(!outside.join("x.txt").exists());
    }

    #[test]
    fn a_change_of_the_same_size_in_the_same_second_is_seen() {
        let (_dir, root) = repo();
        for round in 0..10 {
            fs::write(root.join("a.txt"), format!("{round}aa\n")).unwrap();
            assert!(git::run(&root, &["add", "a.txt"]).ok());
            let before = snap(&root);
            fs::write(root.join("a.txt"), format!("{round}bb\n")).unwrap();
            assert_eq!(changes(&before, &snap(&root)).len(), 1);
        }
    }

    #[test]
    fn a_repo_that_can_not_be_read_is_named() {
        let (dir, root) = repo();
        fs::write(root.join(".git/index"), "broken").unwrap();
        let plain = dir.path().join("plain");
        fs::create_dir(&plain).unwrap();
        let taken = snapshot(&[root.clone(), plain]);
        assert!(taken.is_empty());
        assert_eq!(taken.failed(), [(root, false)]);
    }

    #[test]
    fn a_commit_made_in_the_turn_stays() {
        let (_dir, root) = repo();
        let before = snap(&root);
        fs::write(root.join("a.txt"), "claude\n").unwrap();
        assert!(git::run(&root, &["commit", "-qam", "by claude"]).ok());
        let head = git::head(&root);
        let steps = changes(&before, &snap(&root));
        assert_eq!(restore(&steps).unwrap().done.len(), 1);
        assert_eq!(read(&root, "a.txt").as_deref(), Some("one\n"));
        assert_eq!(git::head(&root), head);
    }

    #[test]
    fn turns_undo_as_one_unless_something_came_between() {
        let (_dir, root) = repo();
        let first = snap(&root);
        fs::write(root.join("a.txt"), "1\n").unwrap();
        fs::write(root.join("b.txt"), "1\n").unwrap();
        fs::write(root.join("tmp.txt"), "1\n").unwrap();
        let one = changes(&first, &snap(&root));
        fs::write(root.join("b.txt"), "me\n").unwrap();
        let second = snap(&root);
        fs::write(root.join("a.txt"), "2\n").unwrap();
        fs::write(root.join("b.txt"), "2\n").unwrap();
        fs::remove_file(root.join("tmp.txt")).unwrap();
        let two = changes(&second, &snap(&root));
        let (whole, broken) = combine(&[one, two]);
        assert_eq!(whole.iter().map(|s| s.path.as_str()).collect::<Vec<_>>(), ["a.txt"]);
        assert_eq!(broken.iter().map(|s| s.path.as_str()).collect::<Vec<_>>(), ["b.txt"]);
        restore(&whole).unwrap();
        assert_eq!(read(&root, "a.txt").as_deref(), Some("one\n"));
    }

    #[test]
    fn works_in_a_worktree_and_a_repo_without_commits_and_skips_plain_folders() {
        let (dir, root) = repo();
        let tree = dir.path().join("ticket");
        assert!(git::run(&root, &["worktree", "add", "-q", tree.to_str().unwrap()]).ok());
        let empty = dir.path().join("empty");
        fs::create_dir(&empty).unwrap();
        assert!(git::run(&empty, &["init", "-q"]).ok());
        let plain = dir.path().join("plain");
        fs::create_dir(&plain).unwrap();
        let dirs = [tree.clone(), empty.clone(), plain];
        let before = snapshot(&dirs);
        assert_eq!(before.trees.len(), 2);
        fs::write(tree.join("a.txt"), "claude\n").unwrap();
        fs::write(empty.join("n.txt"), "claude\n").unwrap();
        let steps = changes(&before, &snapshot(&dirs));
        assert_eq!(restore(&steps).unwrap().done.len(), 2);
        assert_eq!(read(&tree, "a.txt").as_deref(), Some("one\n"));
        assert!(!empty.join("n.txt").exists());
    }
}
