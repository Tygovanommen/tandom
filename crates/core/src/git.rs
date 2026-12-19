//! Running git and reading a checkout's state (ported from the plugin's GitRunner and RepoStatus).

use std::io::Read;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde::Serialize;
use wait_timeout::ChildExt;

use crate::env;

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(120);
pub const CLONE_TIMEOUT: Duration = Duration::from_secs(600);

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
    let mut cmd = env::command(git_program());
    cmd.current_dir(dir)
        .args(args)
        .envs(envs.iter().copied())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            crate::log::error(&format!("could not run git {}: {e}", args.join(" ")));
            return GitResult { code: Some(-1), stdout: String::new(), stderr: format!("could not run git: {e}") }
        }
    };
    let mut so = child.stdout.take().unwrap();
    let mut se = child.stderr.take().unwrap();
    let t_out = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = so.read_to_end(&mut b);
        String::from_utf8_lossy(&b).into_owned()
    });
    let t_err = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.read_to_end(&mut b);
        String::from_utf8_lossy(&b).into_owned()
    });
    let code = match child.wait_timeout(timeout) {
        Ok(Some(status)) => status.code(),
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            crate::log::warn(&format!("git {} timed out after {} s in {}", args.join(" "), timeout.as_secs(), dir.display()));
            None
        }
    };
    GitResult { code, stdout: t_out.join().unwrap_or_default(), stderr: t_err.join().unwrap_or_default() }
}

pub fn run(dir: &Path, args: &[&str]) -> GitResult {
    run_timeout(dir, DEFAULT_TIMEOUT, args)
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
        parsed.in_progress = crate::conflicts::state(dir);
        let rl = run(dir, &["rev-list", "--count", "HEAD", "--not", "--remotes"]);
        if rl.ok() {
            parsed.unpushed = rl.out().parse().unwrap_or(0);
        }
        parsed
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
