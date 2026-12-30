//! Who changed each line of a file last, and in which commit (`git blame`), for the column beside
//! the editor. The text is the one in the editor, saved or not: lines that are not committed
//! belong to nobody. [`Blame::edited`] keeps the lines in place while the user types, until the
//! file is read again.
//!
//! [`read`] blocks: call it from a background thread.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use crate::{git, gitops};

/// A long history takes a while.
const TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BlameCommit {
    pub hash: String,
    pub author: String,
    /// Seconds since 1970.
    pub time: u64,
    /// The first line of the message.
    pub summary: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Blame {
    pub commits: Vec<BlameCommit>,
    /// Per line of the text the commit it is from, an index into `commits`; `None` when it is not
    /// committed.
    lines: Vec<Option<usize>>,
}

impl Blame {
    /// The commit the 0-based `line` is from.
    pub fn commit(&self, line: usize) -> Option<&BlameCommit> {
        self.commits.get((*self.lines.get(line)?)?)
    }

    /// The text went from `old` to `new`: the lines before and after the edit keep their commit,
    /// the ones in between are the user's.
    pub fn edited(&mut self, old: &str, new: &str) {
        let (old, new): (Vec<&str>, Vec<&str>) = (old.split('\n').collect(), new.split('\n').collect());
        self.lines.resize(old.len(), None);
        let most = old.len().min(new.len());
        let before = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
        let after = old.iter().rev().zip(new.iter().rev()).take(most - before).take_while(|(a, b)| a == b).count();
        self.lines.splice(before..old.len() - after, std::iter::repeat_n(None, new.len() - after - before));
    }
}

/// Blames `text`, what the file at `path` (inside `repo`, with `/`) holds in the editor.
pub fn read(repo: &Path, path: &str, text: &str) -> Result<Blame, String> {
    if !gitops::inside(path) {
        return Err(format!("{path} is not a path inside the repository."));
    }
    let args = ["blame", "--porcelain", "--contents", "-", "--", path];
    let result = git::run_input(repo, TIMEOUT, &args, &[], Some(text.as_bytes().to_vec()));
    if result.ok() {
        return Ok(parse(&result.stdout));
    }
    if !git::ref_ok(repo, "HEAD") || !git::run(repo, &["cat-file", "-e", &format!("HEAD:./{path}")]).ok() {
        return Err(format!("{path} is not committed yet."));
    }
    Err(result.message())
}

/// `--porcelain`: per line `<hash> <old line> <line> [<lines in group>]`, the facts of the commit the
/// first time it comes by, and the line itself after a tab.
fn parse(out: &str) -> Blame {
    let mut blame = Blame::default();
    let mut known: HashMap<&str, usize> = HashMap::new();
    let mut lines = out.split('\n');
    while let Some(header) = lines.next() {
        let Some(hash) = header.split(' ').next().filter(|hash| !hash.is_empty()) else {
            continue;
        };
        let mut commit = BlameCommit { hash: hash.to_string(), ..Default::default() };
        for line in lines.by_ref() {
            if line.starts_with('\t') {
                break;
            }
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            match key {
                "author" => commit.author = value.to_string(),
                "author-time" => commit.time = value.parse().unwrap_or(0),
                "summary" => commit.summary = value.to_string(),
                _ => {}
            }
        }
        // all zeros: not committed
        let ix = hash.bytes().any(|b| b != b'0').then(|| {
            *known.entry(hash).or_insert_with(|| {
                blame.commits.push(commit);
                blame.commits.len() - 1
            })
        });
        blame.lines.push(ix);
    }
    blame
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{commit_all, git, init_repo, write};

    fn repo() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        init_repo(tmp.path(), "main");
        tmp
    }

    fn summaries(blame: &Blame, lines: usize) -> Vec<&str> {
        (0..lines).map(|line| blame.commit(line).map_or("-", |commit| commit.summary.as_str())).collect()
    }

    #[test]
    fn each_line_has_its_commit_and_unsaved_lines_none() {
        let tmp = repo();
        let dir = tmp.path();
        write(&dir.join("src/a b.txt"), "one\ntwo\nthree\n");
        commit_all(dir, "First");
        write(&dir.join("src/a b.txt"), "one\n2\nthree\n");
        commit_all(dir, "Second: with \ttab");
        // not what is on disk
        let blame = read(dir, "src/a b.txt", "one\n2\nnew\n\nthree\n").unwrap();
        assert_eq!(summaries(&blame, 6), ["First", "Second: with \ttab", "-", "-", "First", "-"]);
        let commit = blame.commit(1).unwrap();
        assert_eq!((commit.hash.as_str(), commit.author.as_str()), (git(dir, &["rev-parse", "HEAD"]).as_str(), "t"));
        assert!(commit.time > 1_600_000_000);
        assert_eq!(blame.commits.len(), 2);
    }

    #[test]
    fn a_renamed_file_keeps_its_history() {
        let tmp = repo();
        let dir = tmp.path();
        write(&dir.join("old.txt"), "one\ntwo\nthree\n");
        commit_all(dir, "First");
        git(dir, &["mv", "old.txt", "new.txt"]);
        commit_all(dir, "Move");
        assert_eq!(summaries(&read(dir, "new.txt", "one\ntwo\nthree\n").unwrap(), 3), ["First"; 3]);
    }

    #[test]
    fn a_file_without_a_commit_says_so() {
        let tmp = repo();
        let dir = tmp.path();
        write(&dir.join("a.txt"), "one\n");
        assert_eq!(read(dir, "a.txt", "one\n"), Err("a.txt is not committed yet.".into()));
        commit_all(dir, "First");
        write(&dir.join("b.txt"), "one\n");
        assert_eq!(read(dir, "b.txt", "one\n"), Err("b.txt is not committed yet.".into()));
        assert!(read(dir, "../b.txt", "").is_err());
    }

    #[test]
    fn lines_stay_in_place_while_typing() {
        let blame = |lines: &[usize]| Blame { commits: Vec::new(), lines: lines.iter().map(|ix| Some(*ix)).collect() };
        let after = |old: &str, new: &str| {
            let mut blame = blame(&[0, 1, 2]);
            blame.edited(old, new);
            blame.lines
        };
        assert_eq!(after("a\nb\nc", "a\nB\nc"), [Some(0), None, Some(2)]);
        assert_eq!(after("a\nb\nc", "a\nx\ny\nb\nc"), [Some(0), None, None, Some(1), Some(2)]);
        assert_eq!(after("a\nb\nc", "a\nc"), [Some(0), Some(2)]);
        assert_eq!(after("a\nb\nc", "a\nb\nc"), [Some(0), Some(1), Some(2)]);
        assert_eq!(after("a\na\na", "a\na"), [Some(0), Some(1)]);
        assert_eq!(after("a\nb\nc", ""), [None]);
        // the empty line after the last line break has no commit
        assert_eq!(after("a\nb\nc\n", "a\nb\nc\nd\n"), [Some(0), Some(1), Some(2), None, None]);
    }
}
