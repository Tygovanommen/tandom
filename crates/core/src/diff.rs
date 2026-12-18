//! Line diff of two versions of a file, for the diff viewer: the change blocks (to colour added,
//! deleted and modified lines as PhpStorm does) and a unified patch with the whole file as
//! context (what gpui-kit's diff component reads). Pure computation, no git and no disk.

use std::time::Duration;

use similar::{Algorithm, DiffOp, TextDiff};

/// What a change block did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    /// Lines only in the new version.
    Added,
    /// Lines only in the old version.
    Deleted,
    /// Lines replaced by other lines.
    Modified,
}

/// One contiguous change. Line numbers are 1-based; a `len` of 0 means the block has no lines
/// on that side (then `start` is the line before which the other side's lines sit).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Change {
    pub kind: ChangeKind,
    pub old_start: usize,
    pub old_len: usize,
    pub new_start: usize,
    pub new_len: usize,
}

/// A version of a file compared with another one, and what changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileDiff {
    /// The change blocks, top to bottom. Empty when both versions have the same lines.
    pub changes: Vec<Change>,
    /// Lines only in the new and only in the old version (a modified line counts in both).
    pub added: usize,
    pub deleted: usize,
    /// A unified patch (`--- a/path`, `+++ b/path`, one hunk with every line of the file as
    /// context). `/dev/null` stands for a side that does not exist. Empty when nothing changed.
    pub patch: String,
}

impl FileDiff {
    pub fn is_identical(&self) -> bool {
        self.changes.is_empty()
    }
}

/// The lines of a text without their line endings. A final line ending does not start another
/// (empty) line.
fn lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').map(|l| l.strip_suffix('\n').unwrap_or(l)).map(|l| l.strip_suffix('\r').unwrap_or(l)).collect()
}

/// Compares two versions of the file `path` (relative, with `/`). `None` is a side where the
/// file does not exist (a new or a deleted file). Large inputs are given up to a second, after
/// which the diff is still correct but may be less minimal.
pub fn diff_versions(path: &str, old: Option<&str>, new: Option<&str>) -> FileDiff {
    let old_lines = lines(old.unwrap_or(""));
    let new_lines = lines(new.unwrap_or(""));
    let diff = TextDiff::configure().algorithm(Algorithm::Myers).timeout(Duration::from_secs(1)).diff_slices(&old_lines, &new_lines);

    // (old start, old len, new start, new len, equal); a deletion right before an insertion is
    // one replaced block.
    let mut ops: Vec<(usize, usize, usize, usize, bool)> = Vec::new();
    for op in diff.ops() {
        let (o, ol, n, nl, eq) = match *op {
            DiffOp::Equal { old_index, new_index, len } => (old_index, len, new_index, len, true),
            DiffOp::Delete { old_index, old_len, new_index } => (old_index, old_len, new_index, 0, false),
            DiffOp::Insert { old_index, new_index, new_len } => (old_index, 0, new_index, new_len, false),
            DiffOp::Replace { old_index, old_len, new_index, new_len } => (old_index, old_len, new_index, new_len, false),
        };
        if let Some(last) = ops.last_mut() {
            if !eq && !last.4 && last.0 + last.1 == o && last.2 + last.3 == n {
                last.1 += ol;
                last.3 += nl;
                continue;
            }
        }
        ops.push((o, ol, n, nl, eq));
    }

    let mut out = FileDiff::default();
    let mut body = String::new();
    for &(o, ol, n, nl, eq) in &ops {
        if eq {
            for line in &old_lines[o..o + ol] {
                body.push(' ');
                body.push_str(line);
                body.push('\n');
            }
            continue;
        }
        let kind = match (ol, nl) {
            (_, 0) => ChangeKind::Deleted,
            (0, _) => ChangeKind::Added,
            _ => ChangeKind::Modified,
        };
        out.changes.push(Change { kind, old_start: o + 1, old_len: ol, new_start: n + 1, new_len: nl });
        out.added += nl;
        out.deleted += ol;
        for line in &old_lines[o..o + ol] {
            body.push('-');
            body.push_str(line);
            body.push('\n');
        }
        for line in &new_lines[n..n + nl] {
            body.push('+');
            body.push_str(line);
            body.push('\n');
        }
    }
    if out.changes.is_empty() && old.is_some() == new.is_some() {
        return out;
    }
    let range = |len: usize| if len == 0 { "0,0".to_string() } else { format!("1,{len}") };
    let old_name = if old.is_some() { format!("a/{path}") } else { "/dev/null".to_string() };
    let new_name = if new.is_some() { format!("b/{path}") } else { "/dev/null".to_string() };
    out.patch = format!("--- {old_name}\n+++ {new_name}\n");
    if !old_lines.is_empty() || !new_lines.is_empty() {
        out.patch.push_str(&format!("@@ -{} +{} @@\n", range(old_lines.len()), range(new_lines.len())));
        out.patch.push_str(&body);
    }
    out
}

/// The text of a file with only some of its changes: `old` with every block of `changes`
/// (from [`diff_versions`] of `old` and `new`) for which `keep` is true taken from `new`. Lines
/// outside the blocks, line endings included, come from `old`, so a change of only the line
/// endings is not kept.
pub fn partial_text(old: &str, new: &str, changes: &[Change], keep: impl Fn(&Change) -> bool) -> String {
    let old_raw: Vec<&str> = old.split_inclusive('\n').collect();
    let new_raw: Vec<&str> = new.split_inclusive('\n').collect();
    let mut out = String::with_capacity(old.len().max(new.len()));
    let mut push = |lines: &[&str]| {
        for line in lines {
            // a line without its line ending (the last one of a file) is followed by more
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(line);
        }
    };
    let mut at = 0;
    for change in changes {
        let start = (change.old_start - 1).min(old_raw.len());
        push(&old_raw[at.min(start)..start]);
        if keep(change) {
            let from = (change.new_start - 1).min(new_raw.len());
            push(&new_raw[from..(from + change.new_len).min(new_raw.len())]);
        } else {
            push(&old_raw[start..(start + change.old_len).min(old_raw.len())]);
        }
        at = start + change.old_len;
    }
    push(&old_raw[at.min(old_raw.len())..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_text_takes_only_the_kept_blocks() {
        let (old, new) = ("a\nb\nc\nd\n", "a\nB\nc\nd\ne\n");
        let d = diff_versions("x", Some(old), Some(new));
        assert_eq!(d.changes.len(), 2);
        let with = |keep: [bool; 2]| partial_text(old, new, &d.changes, |c| keep[d.changes.iter().position(|x| x == c).unwrap()]);
        assert_eq!(with([true, true]), new);
        assert_eq!(with([false, false]), old);
        assert_eq!(with([true, false]), "a\nB\nc\nd\n");
        assert_eq!(with([false, true]), "a\nb\nc\nd\ne\n");
    }

    #[test]
    fn partial_text_keeps_line_endings_and_a_missing_last_newline() {
        // CRLF lines that did not change keep their CRLF
        let (old, new) = ("a\r\nb\r\n", "a\r\nB\r\nc\r\n");
        let d = diff_versions("x", Some(old), Some(new));
        let first = d.changes[0];
        assert_eq!(partial_text(old, new, &d.changes, |c| *c == first), "a\r\nB\r\nc\r\n");
        // lines added after a last line without a newline
        let (old, new) = ("a", "a\nb\n");
        let d = diff_versions("x", Some(old), Some(new));
        assert_eq!(partial_text(old, new, &d.changes, |_| true), "a\nb\n");
        assert_eq!(partial_text(old, new, &d.changes, |_| false), "a");
        // a new file: everything or nothing
        let d = diff_versions("x", None, Some("one\ntwo\n"));
        assert_eq!(partial_text("", "one\ntwo\n", &d.changes, |_| true), "one\ntwo\n");
        // a deleted block
        let (old, new) = ("a\nb\nc\n", "a\nc\n");
        let d = diff_versions("x", Some(old), Some(new));
        assert_eq!(partial_text(old, new, &d.changes, |_| true), new);
        assert_eq!(partial_text(old, new, &d.changes, |_| false), old);
    }

    #[test]
    fn identical_versions_have_no_changes_and_no_patch() {
        let d = diff_versions("a.txt", Some("a\nb\n"), Some("a\nb\n"));
        assert!(d.is_identical());
        assert_eq!(d.patch, "");
        // CRLF against LF is not a change of the text.
        assert!(diff_versions("a.txt", Some("a\r\nb\r\n"), Some("a\nb\n")).is_identical());
    }

    #[test]
    fn blocks_and_patch_of_a_modified_file() {
        let d = diff_versions("src/x.php", Some("a\nb\nc\nd\n"), Some("a\nB\nB2\nd\ne\n"));
        assert_eq!(
            d.changes,
            vec![
                Change { kind: ChangeKind::Modified, old_start: 2, old_len: 2, new_start: 2, new_len: 2 },
                Change { kind: ChangeKind::Added, old_start: 5, old_len: 0, new_start: 5, new_len: 1 },
            ]
        );
        assert_eq!((d.added, d.deleted), (3, 2));
        assert_eq!(d.patch, "--- a/src/x.php\n+++ b/src/x.php\n@@ -1,4 +1,5 @@\n a\n-b\n-c\n+B\n+B2\n d\n+e\n");
    }

    #[test]
    fn new_deleted_and_empty_files() {
        let added = diff_versions("n.txt", None, Some("one\ntwo"));
        assert_eq!(added.changes[0].kind, ChangeKind::Added);
        assert_eq!(added.patch, "--- /dev/null\n+++ b/n.txt\n@@ -0,0 +1,2 @@\n+one\n+two\n");
        let deleted = diff_versions("d.txt", Some("one\n"), None);
        assert_eq!(deleted.changes[0].kind, ChangeKind::Deleted);
        assert_eq!(deleted.patch, "--- a/d.txt\n+++ /dev/null\n@@ -1,1 +0,0 @@\n-one\n");
        // A new empty file is a change without lines.
        let empty = diff_versions("e.txt", None, Some(""));
        assert!(empty.is_identical());
        assert_eq!(empty.patch, "--- /dev/null\n+++ b/e.txt\n");
    }
}
