//! Running git and reading a checkout's state (ported from the plugin's GitRunner and RepoStatus).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use serde::Serialize;

use crate::env;

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(120);
pub const CLONE_TIMEOUT: Duration = Duration::from_secs(600);
/// For a command that changes files or the index. Stopping one half-way does harm, and a big
/// checkout, a smudge filter (LFS) or a hook can take minutes.
pub const CHANGE_TIMEOUT: Duration = Duration::from_secs(600);

/// The git commands that get [`CHANGE_TIMEOUT`] from [`run`].
const CHANGING: &[&str] = &[
    "add", "am", "apply", "checkout", "cherry-pick", "clean", "commit", "merge", "rebase", "reset", "restore", "revert", "rm", "stash",
    "switch", "worktree",
];

#[derive(Debug, Clone)]
pub struct GitResult {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl GitResult {
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }
    pub fn out(&self) -> String {
        self.stdout.trim().to_string()
    }
    /// The most useful error text: stderr, else stdout, else the exit code.
    pub fn message(&self) -> String {
        let e = self.stderr.trim();
        if !e.is_empty() {
            return e.to_string();
        }
        let o = self.stdout.trim();
        if !o.is_empty() {
            return o.to_string();
        }
        match self.code {
            Some(c) => format!("git exited with {c}"),
            None => "git timed out".into(),
        }
    }
}

/// The git folders of the checkout at `repo` (its root): its own, which holds `HEAD`, the index
/// and `MERGE_HEAD` and the like, and the shared one with the refs. They are the same folder
/// except in a linked worktree (`.git/worktrees/<name>` and `.git`). Read from the `.git` entry
/// without starting git, as the status poll asks every few seconds; a repo laid out otherwise
/// (`GIT_DIR`, a folder inside the checkout) asks git.
pub fn git_dirs(repo: &Path) -> Option<(PathBuf, PathBuf)> {
    let dot = repo.join(".git");
    let own = if dot.is_dir() {
        Some(dot)
    } else {
        std::fs::read_to_string(&dot).ok().and_then(|text| text.trim().strip_prefix("gitdir:").map(|path| repo.join(path.trim())))
    };
    if let Some(own) = own.filter(|own| own.is_dir()) {
        let common = std::fs::read_to_string(own.join("commondir")).map(|path| own.join(path.trim())).unwrap_or_else(|_| own.clone());
        return Some((own, common));
    }
    let result = run(repo, &["rev-parse", "--absolute-git-dir", "--git-common-dir"]);
    let mut lines = result.stdout.lines().map(str::trim);
    match (result.ok(), lines.next(), lines.next()) {
        (true, Some(own), Some(common)) => Some((PathBuf::from(own), repo.join(common))),
        _ => None,
    }
}

/// What the commits on no remote depend on besides HEAD: when any remote branch (loose or
/// packed, or in a reftable) is added, moved or removed, this changes.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct RemoteRefs {
    entries: u64,
    newest: Option<SystemTime>,
    /// Every time added up, so a ref that was put back to an older time counts too.
    sum: u128,
}

impl RemoteRefs {
    fn of(common: &Path) -> Self {
        let mut stamp = RemoteRefs::default();
        stamp.add_tree(&common.join("refs/remotes"));
        stamp.add(&common.join("packed-refs"));
        stamp.add_tree(&common.join("reftable"));
        stamp
    }

    fn add(&mut self, path: &Path) -> Option<std::fs::Metadata> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        if let Ok(time) = meta.modified() {
            self.entries += 1;
            self.newest = self.newest.max(Some(time));
            self.sum = self.sum.wrapping_add(time.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
        }
        Some(meta)
    }

    fn add_tree(&mut self, dir: &Path) {
        if !self.add(dir).is_some_and(|meta| meta.is_dir()) {
            return;
        }
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            self.add_tree(&entry.path());
        }
    }
}

/// The last count of commits on no remote per repo, with what it was counted for (HEAD's
/// commit and the remote branches).
type UnpushedCounts = HashMap<PathBuf, (String, RemoteRefs, u32)>;
static UNPUSHED: Mutex<Option<UnpushedCounts>> = Mutex::new(None);

/// How many commits HEAD (at `oid`) has that are on no remote at all. Counting walks every such
/// commit (in a repo without a remote, the whole history), so the count is kept until HEAD or
/// a remote branch moves.
fn unpushed(dir: &Path, oid: Option<&str>) -> u32 {
    let key = oid.zip(git_dirs(dir)).map(|(oid, (_, common))| (oid.to_string(), RemoteRefs::of(&common)));
    if let Some((oid, refs)) = &key {
        let cache = UNPUSHED.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((known_oid, known_refs, count)) = cache.as_ref().and_then(|cache| cache.get(dir)) {
            if known_oid == oid && known_refs == refs {
                return *count;
            }
        }
    }
    let rl = run(dir, &["rev-list", "--count", "HEAD", "--not", "--remotes"]);
    if !rl.ok() {
        return 0;
    }
    let count = rl.out().parse().unwrap_or(0);
    if let Some((oid, refs)) = key {
        let mut cache = UNPUSHED.lock().unwrap_or_else(|e| e.into_inner());
        cache.get_or_insert_with(HashMap::new).insert(dir.to_path_buf(), (oid, refs, count));
    }
    count
}

pub fn git_program() -> std::path::PathBuf {
    env::find("git").unwrap_or_else(|| "git".into())
}

/// Runs git in `dir`. Never prompts for credentials (a prompt would hang forever without a terminal).
pub fn run_timeout(dir: &Path, timeout: Duration, args: &[&str]) -> GitResult {
    run_env(dir, timeout, args, &[])
}

/// [`run_timeout`] for commands that talk to a remote the user may never have connected to
/// (`clone`, `ls-remote`): ssh is told not to ask anything (there is no terminal to answer in)
/// and to trust the key of a host it has not seen before, as answering "yes" to ssh's first
/// question would. A host whose key *changed* is still refused. Left alone when the user set
/// their own ssh command (`GIT_SSH_COMMAND`, `GIT_SSH` or `core.sshCommand`).
pub fn run_remote(dir: &Path, timeout: Duration, args: &[&str]) -> GitResult {
    let own_ssh = std::env::var_os("GIT_SSH_COMMAND").is_some()
        || std::env::var_os("GIT_SSH").is_some()
        || run(dir, &["config", "--get", "core.sshCommand"]).ok();
    if own_ssh {
        run_env(dir, timeout, args, &[])
    } else {
        run_env(dir, timeout, args, &[("GIT_SSH_COMMAND", "ssh -o BatchMode=yes -o StrictHostKeyChecking=accept-new")])
    }
}

/// [`run_timeout`] with extra environment variables (`GIT_INDEX_FILE` for a commit made from
/// an index of its own).
pub fn run_with_env(dir: &Path, timeout: Duration, args: &[&str], envs: &[(&str, &str)]) -> GitResult {
    run_env(dir, timeout, args, envs)
}

fn run_env(dir: &Path, timeout: Duration, args: &[&str], envs: &[(&str, &str)]) -> GitResult {
    run_input(dir, timeout, args, envs, None)
}

/// [`run_with_env`] with `input` on git's stdin.
pub fn run_input(dir: &Path, timeout: Duration, args: &[&str], envs: &[(&str, &str)], input: Option<Vec<u8>>) -> GitResult {
    let mut cmd = env::command(git_program());
    cmd.current_dir(dir)
        // With `no` in the user's config, new files would not count as work: finishing a ticket
        // would call the worktree clean and delete them.
        .args(["-c", "status.showUntrackedFiles=normal"])
        .args(args)
        .envs(crate::forge::login::git_env(dir, args))
        .envs(envs.iter().copied())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C");
    let started = Instant::now();
    match crate::proc::run(cmd, input, timeout) {
        Ok(done) => {
            if done.status.is_some() {
                note_slow(dir, args, started.elapsed());
            } else {
                crate::log::warn(&format!("git {} timed out after {} s in {}", args.join(" "), timeout.as_secs(), dir.display()));
            }
            GitResult { code: done.status.map(|status| status.code().unwrap_or(-1)), stdout: done.out(), stderr: done.err() }
        }
        Err(e) => {
            crate::log::error(&format!("could not run git {}: {e}", args.join(" ")));
            GitResult { code: Some(-1), stdout: String::new(), stderr: format!("could not run git: {e}") }
        }
    }
}

/// A git command that takes this long is noted in the log, and one that talks to a remote (or runs
/// what the user has it run, such as the hooks of a commit) at [`SLOW_REMOTE`].
const SLOW: Duration = Duration::from_secs(2);
const SLOW_REMOTE: Duration = Duration::from_secs(20);
const REMOTE: &[&str] = &["fetch", "pull", "push", "clone", "ls-remote", "submodule", "commit"];
/// The same command in the same folder is noted again after this long: the status is read every few
/// seconds.
const SLOW_AGAIN: Duration = Duration::from_secs(10 * 60);

fn is_slow(command: &str, took: Duration) -> bool {
    took >= if REMOTE.contains(&command) { SLOW_REMOTE } else { SLOW }
}

/// Notes a slow command by its name only: the rest can be a commit message.
fn note_slow(dir: &Path, args: &[&str], took: Duration) {
    static NOTED: Mutex<Option<HashMap<(PathBuf, String), Instant>>> = Mutex::new(None);
    let command = command_of(args).unwrap_or("?");
    if !is_slow(command, took) {
        return;
    }
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = noted.get_or_insert_with(HashMap::new);
    let key = (dir.to_path_buf(), command.to_string());
    if noted.get(&key).is_some_and(|at| at.elapsed() < SLOW_AGAIN) {
        return;
    }
    noted.insert(key, Instant::now());
    crate::log::warn(&format!("slow: git {command} took {:.1} s in {}", took.as_secs_f32(), dir.display()));
}

/// The git command in `args`: `-c name=value` can come before it.
fn command_of<'a>(args: &[&'a str]) -> Option<&'a str> {
    args.iter().enumerate().find(|(ix, arg)| !arg.starts_with('-') && (*ix == 0 || args[ix - 1] != "-c")).map(|(_, arg)| *arg)
}

/// The contents of `object` (`<rev>:<path>`) as they are, for a file that need not be text.
pub fn blob(dir: &Path, object: &str) -> Result<Vec<u8>, String> {
    let mut cmd = env::command(git_program());
    cmd.current_dir(dir).args(["cat-file", "blob", object]).env("GIT_TERMINAL_PROMPT", "0").env("LC_ALL", "C");
    match crate::proc::run(cmd, None, DEFAULT_TIMEOUT) {
        Ok(done) if done.ok() => Ok(done.stdout),
        Ok(done) if done.status.is_none() => Err("git timed out".into()),
        Ok(done) => Err(done.err().trim().to_string()),
        Err(e) => Err(format!("could not run git: {e}")),
    }
}

pub fn run(dir: &Path, args: &[&str]) -> GitResult {
    let changes = command_of(args).is_some_and(|command| CHANGING.contains(&command));
    run_timeout(dir, if changes { CHANGE_TIMEOUT } else { DEFAULT_TIMEOUT }, args)
}

/// Which of `paths` (relative to `dir`, as given) git ignores; a path inside an ignored folder
/// counts too, a tracked file never does. Empty outside a checkout or when git fails.
pub fn ignored(dir: &Path, paths: &[String]) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    // In chunks, so a huge folder stays under the limit of a command line.
    for chunk in paths.chunks(500) {
        let mut args = vec!["-c", "core.quotePath=false", "check-ignore", "--"];
        args.extend(chunk.iter().map(String::as_str));
        // Exit code 1 means "none of them"; anything else without output is an error.
        let result = run(dir, &args);
        out.extend(result.stdout.lines().filter(|line| !line.is_empty()).map(str::to_string));
    }
    out
}

/// A folder that is a checkout: has a `.git` folder (clone) or `.git` file (worktree).
pub fn is_git_dir(dir: &Path) -> bool {
    dir.is_dir() && dir.join(".git").exists()
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RepoStatus {
    pub branch: Option<String>,
    /// The commit HEAD is at (`# branch.oid`): with the rest it tells when HEAD moved.
    pub oid: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    /// modified + staged + untracked, not counting untracked IDE metadata
    pub changed: u32,
    /// commits that exist on no remote at all
    pub unpushed: u32,
    pub files: Vec<FileChange>,
    /// A merge, rebase, cherry-pick or revert that stopped half-way (on conflicts).
    pub in_progress: Option<crate::conflicts::InProgress>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FileChange {
    pub path: String,
    /// "M" modified, "A" added, "D" deleted, "R" renamed, "?" untracked, "U" conflict
    pub kind: String,
    pub staged: bool,
}

/// See [`crate::api::changed_lines`].
pub fn changed_lines(dir: &Path, files: &[FileChange]) -> std::collections::HashMap<String, (u32, u32)> {
    /// A new file larger than this is not read to count its lines.
    const LARGEST: u64 = 2_000_000;
    let mut lines = std::collections::HashMap::new();
    if files.iter().any(|file| file.kind != "?") {
        let out = run(dir, &["diff", "--numstat", "--no-renames", "-z", "HEAD"]);
        for entry in out.stdout.split('\0') {
            let mut parts = entry.splitn(3, '\t');
            if let (Some(Ok(added)), Some(Ok(removed)), Some(path)) = (parts.next().map(str::parse), parts.next().map(str::parse), parts.next()) {
                lines.insert(path.to_string(), (added, removed));
            }
        }
    }
    for file in files.iter().filter(|file| file.kind == "?") {
        let path = dir.join(&file.path);
        if !std::fs::metadata(&path).is_ok_and(|meta| meta.is_file() && meta.len() <= LARGEST) {
            continue;
        }
        if let Ok(text) = std::fs::read_to_string(&path) {
            lines.insert(file.path.clone(), (text.lines().count() as u32, 0));
        }
    }
    lines
}

/// A new folder with more files than this is listed as one entry.
const MAX_LISTED: usize = 1000;

impl RepoStatus {
    pub fn error(msg: impl Into<String>) -> Self {
        RepoStatus { error: Some(msg.into()), ..Default::default() }
    }

    pub fn read(dir: &Path) -> Self {
        let st = run(dir, &["status", "--porcelain=v2", "--branch", "-z"]);
        if !st.ok() {
            return Self::error(st.message());
        }
        let mut parsed = Self::parse_z(&st.stdout);
        parsed.list_new_folders(dir, MAX_LISTED);
        parsed.in_progress = crate::conflicts::state(dir);
        parsed.unpushed = unpushed(dir, parsed.oid.as_deref());
        parsed
    }

    /// Git gives a new folder as one entry (`dir/`): puts the files in it in its place, so each
    /// can be seen, ticked and compared on its own. A folder with more than `limit` new files (a
    /// `node_modules` that is not ignored) stays one entry, and so does a clone inside the checkout.
    fn list_new_folders(&mut self, dir: &Path, limit: usize) {
        let is_folder = |file: &FileChange| file.kind == "?" && file.path.ends_with('/');
        let mut args = vec!["--literal-pathspecs", "ls-files", "--others", "--exclude-standard", "-z", "--"];
        let options = args.len();
        args.extend(self.files.iter().filter(|file| is_folder(file)).map(|file| file.path.as_str()));
        if args.len() == options {
            return;
        }
        let listed = run(dir, &args);
        if !listed.ok() {
            return;
        }
        let mut inside: std::collections::HashMap<&str, Vec<&str>> = args[options..].iter().map(|folder| (*folder, Vec::new())).collect();
        for path in listed.stdout.split('\0').filter(|path| !path.is_empty()) {
            // the new folder is one of the folders the path is in
            let folder = path.match_indices('/').map(|(at, _)| &path[..=at]).find(|folder| inside.contains_key(folder));
            if let Some(paths) = folder.and_then(|folder| inside.get_mut(folder)) {
                paths.push(path);
            }
        }
        let mut files = Vec::new();
        for file in &self.files {
            match inside.get(file.path.as_str()).filter(|paths| is_folder(file) && !paths.is_empty() && paths.len() <= limit) {
                Some(paths) => files.extend(
                    paths.iter().filter(|path| !is_metadata(path)).map(|path| FileChange { path: path.to_string(), ..file.clone() }),
                ),
                None => files.push(file.clone()),
            }
        }
        self.changed = files.len() as u32;
        self.files = files;
    }

    /// Parses `git status --porcelain=v2 --branch -z` output.
    pub fn parse_z(out: &str) -> Self {
        let mut s = RepoStatus::default();
        let mut entries = out.split('\0').peekable();
        while let Some(line) = entries.next() {
            if line.is_empty() {
                continue;
            }
            if let Some(b) = line.strip_prefix("# branch.head ") {
                s.branch = Some(b.trim().to_string());
            } else if let Some(oid) = line.strip_prefix("# branch.oid ") {
                s.oid = Some(oid.trim().to_string());
            } else if let Some(u) = line.strip_prefix("# branch.upstream ") {
                s.upstream = Some(u.trim().to_string());
            } else if let Some(ab) = line.strip_prefix("# branch.ab ") {
                for p in ab.split_whitespace() {
                    if let Some(n) = p.strip_prefix('+') {
                        s.ahead = n.parse().unwrap_or(0);
                    } else if let Some(n) = p.strip_prefix('-') {
                        s.behind = n.parse().unwrap_or(0);
                    }
                }
            } else if line.starts_with('#') || line.starts_with('!') {
                // other headers, ignored files
            } else if let Some(path) = line.strip_prefix("? ") {
                if !is_metadata(path) {
                    s.changed += 1;
                    s.files.push(FileChange { path: path.to_string(), kind: "?".into(), staged: false });
                }
            } else {
                // "1 XY ... path", "2 XY ... path\0origPath", "u XY ... path"
                let kind_char = line.chars().next().unwrap_or(' ');
                let fields: Vec<&str> = line.splitn(if kind_char == '2' { 10 } else if kind_char == 'u' { 11 } else { 9 }, ' ').collect();
                let xy = fields.get(1).copied().unwrap_or("..");
                let path = fields.last().copied().unwrap_or("").to_string();
                if kind_char == '2' {
                    entries.next(); // the original path of a rename
                }
                let x = xy.chars().next().unwrap_or('.');
                let y = xy.chars().nth(1).unwrap_or('.');
                let kind = if kind_char == 'u' {
                    "U"
                } else {
                    let c = if y != '.' { y } else { x };
                    match c {
                        'A' => "A",
                        'D' => "D",
                        'R' | 'C' => "R",
                        _ => "M",
                    }
                };
                s.changed += 1;
                s.files.push(FileChange { path, kind: kind.into(), staged: x != '.' && y == '.' });
            }
        }
        s
    }

    pub fn is_clean(&self) -> bool {
        self.error.is_none() && self.changed == 0 && self.unpushed == 0
    }
}

/// Untracked paths that are not work: the .idea folder and Finder's .DS_Store files.
pub fn is_metadata(path: &str) -> bool {
    path == ".idea/" || path.starts_with(".idea/") || path == ".DS_Store" || path.ends_with("/.DS_Store")
}

/// The hash HEAD points to; `None` without commits or outside a checkout.
pub fn head(repo: &Path) -> Option<String> {
    let result = run(repo, &["rev-parse", "HEAD"]);
    Some(result.out()).filter(|h| result.ok() && !h.is_empty())
}

/// The branch that is checked out; `None` on a detached HEAD or outside a checkout.
pub fn current_branch(repo: &Path) -> Option<String> {
    let result = run(repo, &["branch", "--show-current"]);
    Some(result.out()).filter(|name| result.ok() && !name.is_empty())
}

/// True when git resolves `name` (`rev-parse --verify --quiet`): a ref such as `MERGE_HEAD`,
/// `HEAD` once there is a commit, or `<rev>^{commit}`.
pub fn ref_ok(repo: &Path, name: &str) -> bool {
    run(repo, &["rev-parse", "--verify", "--quiet", name]).ok()
}

pub fn ref_exists(repo: &Path, r: &str) -> bool {
    run(repo, &["show-ref", "--verify", "--quiet", r]).ok()
}

pub fn remotes(repo: &Path) -> Vec<String> {
    let r = run(repo, &["remote"]);
    if r.ok() {
        r.out().lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()
    } else {
        vec![]
    }
}

/// origin's default branch (origin/HEAD), else the current branch, else "main".
pub fn default_branch(repo: &Path) -> String {
    origin_head(repo).or_else(|| current_branch(repo)).unwrap_or_else(|| "main".into())
}

/// The branch origin/HEAD points to, as last fetched (`main` for `origin/main`).
pub(crate) fn origin_head(repo: &Path) -> Option<String> {
    let head = run(repo, &["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"]);
    head.ok().then(|| head.out().strip_prefix("origin/").map(String::from)).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_commands() {
        let secs = Duration::from_secs;
        assert!(is_slow("status", secs(2)) && !is_slow("status", Duration::from_millis(1999)));
        assert!(!is_slow("fetch", secs(19)) && is_slow("fetch", secs(20)));
        assert_eq!(command_of(&["-c", "core.quotePath=false", "status", "-z"]), Some("status"));
        assert_eq!(command_of(&["commit", "-m", "a message"]), Some("commit"));
        assert_eq!(command_of(&["--version"]), None);
    }

    #[test]
    fn status_poll_reads_git_folders_and_keeps_unpushed_count_until_head_or_a_remote_moves() {
        use crate::test_support::{commit_all, git, init_repo, write};
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let origin = root.join("origin.git");
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-q", "--bare", "-b", "main"]);
        let work = root.join("work");
        init_repo(&work, "main");
        write(&work.join("a.txt"), "a\n");
        commit_all(&work, "one");
        // no remote yet: every commit counts
        assert_eq!(RepoStatus::read(&work).unpushed, 1);
        assert_eq!(git_dirs(&work), Some((work.join(".git"), work.join(".git"))));

        git(&work, &["remote", "add", "origin", origin.to_str().unwrap()]);
        git(&work, &["push", "-q", "-u", "origin", "main"]);
        // HEAD stayed, a remote branch came: counted again
        assert_eq!(RepoStatus::read(&work).unpushed, 0);
        write(&work.join("a.txt"), "b\n");
        commit_all(&work, "two");
        assert_eq!(RepoStatus::read(&work).unpushed, 1);
        assert_eq!(RepoStatus::read(&work).unpushed, 1);

        // a linked worktree: its own folder under .git/worktrees, the refs shared
        let linked = root.join("linked");
        git(&work, &["worktree", "add", "-q", "-b", "side", linked.to_str().unwrap(), "origin/main"]);
        let (own, common) = git_dirs(&linked).unwrap();
        assert_eq!(std::fs::canonicalize(own).unwrap(), std::fs::canonicalize(work.join(".git/worktrees/linked")).unwrap());
        assert_eq!(std::fs::canonicalize(common).unwrap(), std::fs::canonicalize(work.join(".git")).unwrap());
        assert_eq!(RepoStatus::read(&linked).unpushed, 0);
        // the main checkout pushes: the remote branch moves, HEAD does not
        git(&work, &["push", "-q"]);
        assert_eq!(RepoStatus::read(&work).unpushed, 0);
        // the remote branch goes (packed first, then deleted, as `fetch --prune` does): counted again
        git(&work, &["pack-refs", "--all"]);
        assert_eq!(RepoStatus::read(&work).unpushed, 0);
        git(&work, &["update-ref", "-d", "refs/remotes/origin/main"]);
        assert_eq!(RepoStatus::read(&work).unpushed, 2);

        // a merge that stopped on a conflict in the linked worktree shows there only
        write(&linked.join("a.txt"), "side\n");
        commit_all(&linked, "side");
        let merge = run(&linked, &["merge", "-q", "main"]);
        assert!(!merge.ok());
        assert_eq!(crate::conflicts::operation(&linked), Some(crate::conflicts::Operation::Merge));
        assert_eq!(crate::conflicts::operation(&work), None);
        assert!(RepoStatus::read(&linked).in_progress.is_some());
    }

    #[test]
    fn ignored_reports_ignored_paths_and_their_contents_but_not_tracked_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        assert!(run(dir, &["init", "-q"]).ok());
        std::fs::write(dir.join(".gitignore"), "build/\n*.log\n").unwrap();
        std::fs::create_dir_all(dir.join("build/out")).unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        for file in ["src/a.log", "src/b.rs", "kept.log"] {
            std::fs::write(dir.join(file), "").unwrap();
        }
        assert!(run(dir, &["add", "-f", "kept.log"]).ok());
        let paths: Vec<String> = ["build", "build/out", "src", "src/a.log", "src/b.rs", "kept.log"].map(String::from).into();
        let mut ignored: Vec<String> = ignored(dir, &paths).into_iter().collect();
        ignored.sort();
        assert_eq!(ignored, ["build", "build/out", "src/a.log"]);
        // Outside a checkout nothing is ignored.
        let plain = tempfile::tempdir().unwrap();
        assert!(super::ignored(plain.path(), &["x".to_string()]).is_empty());
    }

    #[test]
    fn parses_branch_headers_and_changes() {
        let out = "# branch.oid abc\0# branch.head feature/LOGIN-42\0# branch.upstream origin/feature/LOGIN-42\0# branch.ab +2 -1\0\
1 .M N... 100644 100644 100644 a b src/app.php\0\
1 A. N... 000000 100644 100644 a b new.php\0\
2 R. N... 100644 100644 100644 a b R100 renamed.php\0old.php\0\
? notes.txt\0? .idea/workspace.xml\0? .DS_Store\0";
        let s = RepoStatus::parse_z(out);
        assert_eq!(s.branch.as_deref(), Some("feature/LOGIN-42"));
        assert_eq!(s.oid.as_deref(), Some("abc"));
        assert_eq!(s.upstream.as_deref(), Some("origin/feature/LOGIN-42"));
        assert_eq!((s.ahead, s.behind), (2, 1));
        assert_eq!(s.changed, 4);
        let paths: Vec<_> = s.files.iter().map(|f| (f.path.as_str(), f.kind.as_str(), f.staged)).collect();
        assert_eq!(
            paths,
            vec![("src/app.php", "M", false), ("new.php", "A", true), ("renamed.php", "R", true), ("notes.txt", "?", false)]
        );
    }

    #[test]
    fn files_in_a_new_folder_are_listed_one_by_one() {
        use crate::test_support::{commit_all, init_repo, write};
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        init_repo(&work, "main");
        write(&work.join(".gitignore"), "*.log\n");
        commit_all(&work, "one");
        for file in ["new [dir]/a b.txt", "new [dir]/sub/é.txt", "new [dir]/x.log", "new [dir]/.DS_Store", "top.txt"] {
            write(&work.join(file), "x\n");
        }
        // a clone in the checkout is not looked into
        init_repo(&work.join("tools/clone"), "main");
        write(&work.join("tools/clone/c.txt"), "c\n");
        commit_all(&work.join("tools/clone"), "c");
        let paths = |status: &RepoStatus| status.files.iter().map(|f| f.path.clone()).collect::<Vec<_>>();

        let status = RepoStatus::read(&work);
        assert_eq!(paths(&status), ["new [dir]/a b.txt", "new [dir]/sub/é.txt", "tools/clone/", "top.txt"]);
        assert!(status.changed == 4 && status.files.iter().all(|f| f.kind == "?" && !f.staged));

        // too many files: the folder stays one entry
        let mut status = RepoStatus::parse_z("? new [dir]/\0? top.txt\0");
        status.list_new_folders(&work, 1);
        assert_eq!(paths(&status), ["new [dir]/", "top.txt"]);
    }

    #[test]
    fn paths_with_spaces_survive() {
        let s = RepoStatus::parse_z("1 .M N... 100644 100644 100644 a b my file.php\0");
        assert_eq!(s.files[0].path, "my file.php");
    }

    #[test]
    fn metadata_is_not_work() {
        assert!(is_metadata(".idea/"));
        assert!(is_metadata("sub/.DS_Store"));
        assert!(!is_metadata("src/idea.php"));
    }
}
