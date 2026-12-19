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

/// The lines of a text without their line endings. A final line ending does not start another
/// (empty) line.
fn lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').map(|l| l.strip_suffix('\n').unwrap_or(l)).map(|l| l.strip_suffix('\r').unwrap_or(l)).collect()
}

/// Compares two versions of the file `path` (relative, with `/`). `None` is a side where the
/// file does not exist (a new or a deleted file). Large inputs are given up to a second, after
/// which the diff is still correct but may be less minimal.
pub fn diff_versions(path: &str, old: Option<&str>, new: Option<&str>) -> FileDiff {
    diff(path, old, new, true)
}

/// [`diff_versions`] without the patch, which holds the whole file: for the side-by-side view,
/// which compares on every keystroke and draws from the changes alone.
pub fn diff_changes(path: &str, old: Option<&str>, new: Option<&str>) -> FileDiff {
    diff(path, old, new, false)
}

fn diff(path: &str, old: Option<&str>, new: Option<&str>, with_patch: bool) -> FileDiff {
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
            if !with_patch {
                continue;
            }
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
        if !with_patch {
            continue;
        }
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
    if !with_patch || (out.changes.is_empty() && old.is_some() == new.is_some()) {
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
/// outside the blocks come from `old`; lines taken from `new` get `old`'s line endings, so the
/// result has one style (a change of only the line endings is not kept). Whether the text ends
/// with a line ending follows `new` when the last line is not in a left-out block.
pub fn partial_text(old: &str, new: &str, changes: &[Change], keep: impl Fn(&Change) -> bool) -> String {
    let blocks: Vec<(usize, usize, usize, usize, bool)> =
        changes.iter().map(|c| (c.old_start, c.old_len, c.new_start, c.new_len, keep(c))).collect();
    merge(old, new, &blocks, true)
}

/// `new` with the blocks of `changes` (from [`diff_versions`] of `old` and `new`) for which
/// `revert` is true put back as `old` has them: what "Revert change" writes to disk. Everything
/// else, line endings included, stays as in `new`.
pub fn reverted_text(old: &str, new: &str, changes: &[Change], revert: impl Fn(&Change) -> bool) -> String {
    let blocks: Vec<(usize, usize, usize, usize, bool)> =
        changes.iter().map(|c| (c.new_start, c.new_len, c.old_start, c.old_len, revert(c))).collect();
    merge(new, old, &blocks, false)
}

/// `base` with some blocks taken from `other`. A block is (start in base, length in base, start
/// in other, length in other, take it); starts are 1-based as in [`Change`]. `final_from_other`:
/// whether the text ends with a line ending follows `other` (else `base`, as it is).
fn merge(base: &str, other: &str, blocks: &[(usize, usize, usize, usize, bool)], final_from_other: bool) -> String {
    let base_raw: Vec<&str> = base.split_inclusive('\n').collect();
    let other_raw: Vec<&str> = other.split_inclusive('\n').collect();
    let ending = if base_raw.first().is_some_and(|line| line.ends_with("\r\n")) || (base.is_empty() && other.contains("\r\n")) {
        "\r\n"
    } else {
        "\n"
    };
    let mut out = String::with_capacity(base.len().max(other.len()));
    // (text without its line ending, whether it had one)
    let mut push = |line: &str, own_ending: bool| {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(ending);
        }
        let had = line.ends_with('\n');
        let text = line.strip_suffix('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).unwrap_or(line);
        out.push_str(text);
        if had {
            if own_ending {
                out.push_str(&line[text.len()..]);
            } else {
                out.push_str(ending);
            }
        }
    };
    let mut at = 0;
    let mut tail_from_other = false;
    for &(start, len, other_start, other_len, take) in blocks {
        let start = (start - 1).min(base_raw.len());
        for line in &base_raw[at.min(start)..start] {
            push(line, true);
        }
        let end = (start + len).min(base_raw.len());
        if take {
            let from = (other_start - 1).min(other_raw.len());
            let to = (from + other_len).min(other_raw.len());
            for line in &other_raw[from..to] {
                push(line, false);
            }
            tail_from_other = to == other_raw.len() && end == base_raw.len();
        } else {
            for line in &base_raw[start..end] {
                push(line, true);
            }
            tail_from_other = false;
        }
        at = end;
    }
    let rest = &base_raw[at.min(base_raw.len())..];
    for line in rest {
        push(line, true);
    }
    // The diff compares lines without their endings, so a final line ending added or removed is
    // no block: when the last line is the same on both sides, `other`'s choice holds.
    if final_from_other && (!rest.is_empty() || tail_from_other || base_raw.is_empty()) {
        let wants = other.ends_with('\n');
        if wants && !out.is_empty() && !out.ends_with('\n') && !rest.is_empty() {
            out.push_str(ending);
        } else if !wants && !rest.is_empty() && out.ends_with('\n') && !other.is_empty() {
            let cut = if out.ends_with("\r\n") { 2 } else { 1 };
            out.truncate(out.len() - cut);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_without_patch_match_the_full_diff() {
        let old = "a\nb\nc\nd\n";
        for (new_side, old_side) in [(Some("a\nB\nc\ne\nf\n"), Some(old)), (Some("x\n"), None), (None, Some(old)), (Some(old), Some(old))] {
            let full = diff_versions("f.txt", old_side, new_side);
            let bare = diff_changes("f.txt", old_side, new_side);
            assert_eq!(bare.patch, "");
            assert_eq!((bare.changes, bare.added, bare.deleted), (full.changes, full.added, full.deleted));
        }
    }

    #[test]
    fn reverted_text_keeps_the_files_own_line_endings() {
        // HEAD's blob has LF, the file on disk CRLF (core.autocrlf): untouched lines stay CRLF
        let (old, new) = ("a\nb\nx\nc\n", "a\r\nB\r\nx\r\nC\r\n");
        let d = diff_versions("x", Some(old), Some(new));
        assert_eq!(d.changes.len(), 2);
        let first = d.changes[0];
        assert_eq!(reverted_text(old, new, &d.changes, |c| *c == first), "a\r\nb\r\nx\r\nC\r\n");
        assert_eq!(reverted_text(old, new, &d.changes, |_| false), new);
        // reverting everything gives HEAD's lines in the file's style
        assert_eq!(reverted_text(old, new, &d.changes, |_| true), "a\r\nb\r\nx\r\nc\r\n");
        // a missing final newline on disk stays missing
        let (old, new) = ("a\nb\n", "A\nb");
        let d = diff_versions("x", Some(old), Some(new));
        assert_eq!(reverted_text(old, new, &d.changes, |_| true), "a\nb");
    }

    #[test]
    fn partial_text_follows_a_final_newline_that_was_added() {
        let (old, new) = ("a\nb", "A\nb\n");
        let d = diff_versions("x", Some(old), Some(new));
        assert_eq!(partial_text(old, new, &d.changes, |_| true), new);
        let (old, new) = ("a\nb\n", "A\nb");
        let d = diff_versions("x", Some(old), Some(new));
        assert_eq!(partial_text(old, new, &d.changes, |_| true), new);
    }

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
        assert!(d.changes.is_empty());
        assert_eq!(d.patch, "");
        // CRLF against LF is not a change of the text.
        assert!(diff_versions("a.txt", Some("a\r\nb\r\n"), Some("a\nb\n")).changes.is_empty());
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
        assert!(empty.changes.is_empty());
        assert_eq!(empty.patch, "--- /dev/null\n+++ b/e.txt\n");
    }
}
