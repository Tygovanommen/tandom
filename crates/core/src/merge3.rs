//! Three-way merge of one file, for the merge window: the common ancestor (base), your version
//! (ours) and the incoming one (theirs), split into chunks where at least one side changed the
//! base. A chunk that only one side changed (or both the same way) is taken over into the result
//! at once; a chunk both changed differently is a conflict, for which the result keeps the base
//! lines until you take a side (or both), or mark a side as ignored.
//!
//! The result is edited as text in the window, so the chunks follow the edits ([`Merge::edited`]):
//! an edit inside a chunk resizes it, an edit elsewhere becomes a chunk of its own, one across
//! several chunks merges them. Outside the chunks all four texts have the same lines, which is
//! what lets the three editors stay level. A text that was there before (undo, redo) gets back the
//! chunks it had then, with what was taken and what was still open.
//!
//! Pure computation: no git and no disk. Line numbers are 0-based; ranges are half-open.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use similar::{Algorithm, DiffOp, TextDiff};

/// Which of the two versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// Your version (the left pane).
    Ours,
    /// The incoming version (the right pane).
    Theirs,
}

/// What became of one side of a chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Taken {
    /// Not decided yet (only in a conflict).
    Open,
    /// Its lines are in the result.
    Applied,
    /// Its lines are left out (or there was nothing to take: it has the base lines).
    Ignored,
}

/// Who changed a chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkKind {
    /// Only your version changed it.
    Ours,
    /// Only the incoming version changed it.
    Theirs,
    /// Both changed it in the same way.
    Same,
    /// Both changed it, differently.
    Conflict,
    /// Typed in the result over lines that no side changed, or over several chunks.
    Edited,
}

/// Lines where at least one side differs from the base, and where they are in each text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub kind: ChunkKind,
    pub base: Range<usize>,
    pub ours: Range<usize>,
    pub theirs: Range<usize>,
    pub result: Range<usize>,
    pub ours_taken: Taken,
    pub theirs_taken: Taken,
}

impl Chunk {
    pub fn range(&self, side: Side) -> &Range<usize> {
        match side {
            Side::Ours => &self.ours,
            Side::Theirs => &self.theirs,
        }
    }

    pub fn taken(&self, side: Side) -> Taken {
        match side {
            Side::Ours => self.ours_taken,
            Side::Theirs => self.theirs_taken,
        }
    }

    fn set_taken(&mut self, side: Side, taken: Taken) {
        match side {
            Side::Ours => self.ours_taken = taken,
            Side::Theirs => self.theirs_taken = taken,
        }
    }

    /// Nothing left to decide.
    pub fn is_resolved(&self) -> bool {
        self.ours_taken != Taken::Open && self.theirs_taken != Taken::Open
    }

    /// The number of rows the chunk takes in each pane when they are level.
    pub fn rows(&self) -> usize {
        self.ours.len().max(self.theirs.len()).max(self.result.len())
    }
}

/// A file being merged: the three versions and the chunks, against a result text that lives
/// elsewhere (the editor) and is handed in where needed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merge {
    pub base: String,
    pub ours: String,
    pub theirs: String,
    pub chunks: Vec<Chunk>,
    seen: Seen,
}

/// The chunks each earlier result text had when it was left, by the hash of that text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Seen {
    texts: HashMap<u64, Arc<Vec<Chunk>>>,
    /// The last ones added: typing inside a line does not change them, so the texts share them.
    last: Arc<Vec<Chunk>>,
}

impl Seen {
    fn key(text: &str) -> u64 {
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        hasher.finish()
    }

    fn leave(&mut self, text: &str, chunks: &[Chunk]) {
        if self.last.as_slice() != chunks {
            self.last = Arc::new(chunks.to_vec());
        }
        self.texts.insert(Self::key(text), self.last.clone());
    }

    fn back_at(&self, text: &str) -> Option<Vec<Chunk>> {
        self.texts.get(&Self::key(text)).map(|chunks| chunks.to_vec())
    }
}

/// Both sets of changes to `base` in one text, or `None` when they clash (both changed the same
/// lines, differently). For an editor tab with unsaved text (`ours`) whose file was changed on
/// disk (`theirs`) since it was read (`base`).
pub fn merge_clean(base: &str, ours: &str, theirs: &str) -> Option<String> {
    let (merge, result) = Merge::new(base, ours, theirs);
    (merge.unresolved() == 0).then_some(result)
}

/// The lines of a text, each with its line ending (the last one may have none).
pub fn lines_of(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

/// Appends `line` to `out`, first ending the last line when it has no line ending (a last line
/// that moved up).
fn push_line(out: &mut String, line: &str) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(line);
}

/// The changed blocks from `base` to `side`: (base range, side range).
fn hunks(base: &[&str], side: &[&str]) -> Vec<(Range<usize>, Range<usize>)> {
    let diff = TextDiff::configure().algorithm(Algorithm::Myers).timeout(Duration::from_secs(1)).diff_slices(base, side);
    let mut out: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    for op in diff.ops() {
        let (b, s) = match *op {
            DiffOp::Equal { .. } => continue,
            DiffOp::Delete { old_index, old_len, new_index } => (old_index..old_index + old_len, new_index..new_index),
            DiffOp::Insert { old_index, new_index, new_len } => (old_index..old_index, new_index..new_index + new_len),
            DiffOp::Replace { old_index, old_len, new_index, new_len } => (old_index..old_index + old_len, new_index..new_index + new_len),
        };
        match out.last_mut() {
            Some(last) if last.0.end == b.start && last.1.end == s.start => {
                last.0.end = b.end;
                last.1.end = s.end;
            }
            _ => out.push((b, s)),
        }
    }
    out
}

/// Where `side` has the base lines `base` of a group, given the side's hunks in that group and
/// the line shift its earlier hunks caused.
fn side_range(base: &Range<usize>, in_group: &[(Range<usize>, Range<usize>)], shift: isize) -> Range<usize> {
    let grown: isize = in_group.iter().map(|(b, s)| s.len() as isize - b.len() as isize).sum();
    let start = (base.start as isize + shift) as usize;
    let end = (base.end as isize + shift + grown) as usize;
    start..end
}

impl Merge {
    /// Splits the three versions into chunks and works out the first result: the base with
    /// every change that is not a conflict taken over. Returns the merge and that result.
    pub fn new(base: &str, ours: &str, theirs: &str) -> (Merge, String) {
        let (b, o, t) = (lines_of(base), lines_of(ours), lines_of(theirs));
        let ho = hunks(&b, &o);
        let ht = hunks(&b, &t);

        // Groups of overlapping (or touching) hunks of either side, by base range.
        let mut groups: Vec<(Range<usize>, Vec<usize>, Vec<usize>)> = Vec::new();
        let (mut i, mut j) = (0, 0);
        while i < ho.len() || j < ht.len() {
            let take_ours = j >= ht.len() || (i < ho.len() && ho[i].0.start <= ht[j].0.start);
            let range = if take_ours { ho[i].0.clone() } else { ht[j].0.clone() };
            match groups.last_mut() {
                Some(group) if range.start <= group.0.end => {
                    group.0.end = group.0.end.max(range.end);
                    if take_ours { group.1.push(i) } else { group.2.push(j) }
                }
                _ => groups.push((range, if take_ours { vec![i] } else { vec![] }, if take_ours { vec![] } else { vec![j] })),
            }
            if take_ours {
                i += 1;
            } else {
                j += 1;
            }
        }

        let mut chunks = Vec::new();
        let mut result = String::new();
        let mut result_line = 0;
        let mut base_line = 0;
        let (mut ours_shift, mut theirs_shift) = (0isize, 0isize);
        let shift_of = |hs: &[(Range<usize>, Range<usize>)], ids: &[usize]| -> isize {
            ids.iter().map(|&ix| hs[ix].1.len() as isize - hs[ix].0.len() as isize).sum()
        };
        for (range, oi, ti) in groups {
            for line in &b[base_line..range.start] {
                push_line(&mut result, line);
            }
            result_line += range.start - base_line;
            let in_ours: Vec<_> = oi.iter().map(|&ix| ho[ix].clone()).collect();
            let in_theirs: Vec<_> = ti.iter().map(|&ix| ht[ix].clone()).collect();
            let ours_range = side_range(&range, &in_ours, ours_shift);
            let theirs_range = side_range(&range, &in_theirs, theirs_shift);
            let kind = match (oi.is_empty(), ti.is_empty()) {
                (false, true) => ChunkKind::Ours,
                (true, false) => ChunkKind::Theirs,
                _ if o[ours_range.clone()] == t[theirs_range.clone()] => ChunkKind::Same,
                _ => ChunkKind::Conflict,
            };
            let (taken, ours_taken, theirs_taken): (&[&str], _, _) = match kind {
                ChunkKind::Ours => (&o[ours_range.clone()], Taken::Applied, Taken::Ignored),
                ChunkKind::Theirs => (&t[theirs_range.clone()], Taken::Ignored, Taken::Applied),
                ChunkKind::Same => (&o[ours_range.clone()], Taken::Applied, Taken::Applied),
                _ => (&b[range.clone()], Taken::Open, Taken::Open),
            };
            for line in taken {
                push_line(&mut result, line);
            }
            chunks.push(Chunk {
                kind,
                base: range.clone(),
                ours: ours_range,
                theirs: theirs_range,
                result: result_line..result_line + taken.len(),
                ours_taken,
                theirs_taken,
            });
            result_line += taken.len();
            base_line = range.end;
            ours_shift += shift_of(&ho, &oi);
            theirs_shift += shift_of(&ht, &ti);
        }
        for line in &b[base_line..] {
            push_line(&mut result, line);
        }
        (Merge { base: base.to_string(), ours: ours.to_string(), theirs: theirs.to_string(), chunks, seen: Seen::default() }, result)
    }

    /// Chunks with a side still to decide.
    pub fn unresolved(&self) -> usize {
        self.chunks.iter().filter(|c| !c.is_resolved()).count()
    }

    /// The lines of `side`.
    pub fn text(&self, side: Side) -> &str {
        match side {
            Side::Ours => &self.ours,
            Side::Theirs => &self.theirs,
        }
    }

    /// Takes `side`'s lines of chunk `ix` into `result`: in place of what is there, or after
    /// it when the other side was taken already (both). Returns the new result text; the chunks
    /// are updated for it.
    pub fn apply(&mut self, result: &str, ix: usize, side: Side) -> String {
        let Some(chunk) = self.chunks.get(ix).cloned() else {
            return result.to_string();
        };
        self.seen.leave(result, &self.chunks);
        let other = match side {
            Side::Ours => Side::Theirs,
            Side::Theirs => Side::Ours,
        };
        let side_lines = lines_of(self.text(side));
        let incoming = &side_lines[chunk.range(side).clone()];
        let result_lines = lines_of(result);
        let mut replacement: Vec<&str> = Vec::new();
        if chunk.taken(other) == Taken::Applied {
            replacement.extend_from_slice(&result_lines[chunk.result.clone()]);
        }
        replacement.extend_from_slice(incoming);
        let text = replace_lines(result, chunk.result.clone(), &replacement);
        let start = chunk.result.start;
        let added = replacement.len();
        drop(replacement);
        self.shift_after(ix, added as isize - chunk.result.len() as isize);
        let c = &mut self.chunks[ix];
        c.result = start..start + added;
        c.set_taken(side, Taken::Applied);
        if c.taken(other) == Taken::Open && c.kind != ChunkKind::Conflict {
            c.set_taken(other, Taken::Ignored);
        }
        text
    }

    /// Leaves `side`'s lines of chunk `ix` out (PhpStorm's ✕). The result does not change.
    pub fn ignore(&mut self, ix: usize, side: Side) {
        if let Some(chunk) = self.chunks.get_mut(ix) {
            if chunk.taken(side) == Taken::Open {
                chunk.set_taken(side, Taken::Ignored);
            }
        }
    }

    /// Every chunk as one side has it: "Accept Yours" / "Accept Theirs" of the whole file.
    pub fn take_all(&mut self, side: Side) -> String {
        for chunk in &mut self.chunks {
            chunk.result = chunk.range(side).clone();
            chunk.ours_taken = if side == Side::Ours { Taken::Applied } else { Taken::Ignored };
            chunk.theirs_taken = if side == Side::Theirs { Taken::Applied } else { Taken::Ignored };
        }
        self.text(side).to_string()
    }

    fn shift_after(&mut self, ix: usize, delta: isize) {
        for chunk in &mut self.chunks[ix + 1..] {
            chunk.result = shift(&chunk.result, delta);
        }
    }

    /// The result text changed from `old` to `new` (typing in the result pane): the chunks
    /// follow. Applying a side should go through [`Merge::apply`] instead, which also records
    /// what was taken.
    pub fn edited(&mut self, old: &str, new: &str) {
        let (start, removed, added) = line_edit(old, new);
        if removed == 0 && added == 0 {
            return;
        }
        self.seen.leave(old, &self.chunks);
        if let Some(chunks) = self.seen.back_at(new) {
            self.chunks = chunks;
            return;
        }
        let edit = start..start + removed;
        let delta = added as isize - removed as isize;
        let hit: Vec<usize> = self.chunks.iter().enumerate().filter(|(_, c)| touches(&c.result, &edit)).map(|(ix, _)| ix).collect();
        match (hit.first().copied(), hit.last().copied()) {
            (None, _) | (_, None) => {
                // over lines no side changed: they map one to one from the chunk before
                let at = self.chunks.iter().position(|c| c.result.start >= edit.end).unwrap_or(self.chunks.len());
                let map = |pick: fn(&Chunk) -> &Range<usize>| -> usize {
                    match at.checked_sub(1).map(|p| &self.chunks[p]) {
                        Some(prev) => start - prev.result.end + pick(prev).end,
                        None => start,
                    }
                };
                let (b, o, t) = (map(|c| &c.base), map(|c| &c.ours), map(|c| &c.theirs));
                let chunk = Chunk {
                    kind: ChunkKind::Edited,
                    base: b..b + removed,
                    ours: o..o + removed,
                    theirs: t..t + removed,
                    result: start..start + added,
                    ours_taken: Taken::Ignored,
                    theirs_taken: Taken::Ignored,
                };
                self.chunks.insert(at, chunk);
                self.shift_after(at, delta);
            }
            (Some(first), Some(last)) => {
                let before = self.chunks[first].result.start.saturating_sub(edit.start);
                let after = edit.end.saturating_sub(self.chunks[last].result.end);
                let grow = |a: &Range<usize>, b: &Range<usize>| a.start - before..b.end + after;
                let (fc, lc) = (self.chunks[first].clone(), self.chunks[last].clone());
                let mut chunk = Chunk {
                    kind: fc.kind,
                    base: grow(&fc.base, &lc.base),
                    ours: grow(&fc.ours, &lc.ours),
                    theirs: grow(&fc.theirs, &lc.theirs),
                    result: fc.result.start.min(edit.start)..((fc.result.end.max(lc.result.end).max(edit.end)) as isize + delta) as usize,
                    ours_taken: fc.ours_taken,
                    theirs_taken: fc.theirs_taken,
                };
                if first != last || before > 0 || after > 0 {
                    // typed over more than one chunk, or past its edges: what is there now is
                    // your own resolution
                    chunk.kind = if first == last && fc.kind != ChunkKind::Conflict { fc.kind } else { ChunkKind::Edited };
                    if chunk.kind == ChunkKind::Edited {
                        chunk.ours_taken = Taken::Ignored;
                        chunk.theirs_taken = Taken::Ignored;
                    }
                }
                self.chunks.splice(first..=last, [chunk]);
                self.shift_after(first, delta);
            }
        }
    }

    /// The row (counting the blank rows that keep the panes level) where each chunk starts; the
    /// same in all three panes.
    pub fn aligned_rows(&self) -> impl Iterator<Item = usize> + '_ {
        self.chunks.iter().scan(0, |padded, chunk| {
            let row = chunk.result.start + *padded;
            *padded += chunk.rows() - chunk.result.len();
            Some(row)
        })
    }
}

fn shift(range: &Range<usize>, delta: isize) -> Range<usize> {
    (range.start as isize + delta) as usize..(range.end as isize + delta) as usize
}

/// Whether an edit of lines `edit` belongs to a chunk at `chunk`: they share a line, or one of
/// them is empty (an insertion, or a chunk with no lines) and sits at the other's edge or inside.
fn touches(chunk: &Range<usize>, edit: &Range<usize>) -> bool {
    if chunk.is_empty() || edit.is_empty() {
        chunk.start <= edit.end && edit.start <= chunk.end
    } else {
        chunk.start < edit.end && edit.start < chunk.end
    }
}

/// The lines that differ between two texts, as (first line, lines removed, lines added): what
/// is left after the lines both start and end with.
pub fn line_edit(old: &str, new: &str) -> (usize, usize, usize) {
    let (a, b) = (lines_of(old), lines_of(new));
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let room = a.len().min(b.len()) - prefix;
    let suffix = a.iter().rev().zip(b.iter().rev()).take(room).take_while(|(x, y)| x == y).count();
    (prefix, a.len() - prefix - suffix, b.len() - prefix - suffix)
}

/// `text` with lines `range` replaced by `with`.
pub fn replace_lines(text: &str, range: Range<usize>, with: &[&str]) -> String {
    let lines = lines_of(text);
    let mut out = String::with_capacity(text.len());
    for line in lines[..range.start].iter().chain(with).chain(&lines[range.end..]) {
        push_line(&mut out, line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "a\nb\nc\nd\ne\nf\ng\n";

    #[test]
    fn changes_of_one_side_are_taken_and_clashes_are_conflicts() {
        // ours changes b and f; theirs changes b differently and adds after d
        let ours = "a\nB1\nc\nd\ne\nF\ng\n";
        let theirs = "a\nB2\nc\nd\nX\ne\nf\ng\n";
        let (merge, result) = Merge::new(BASE, ours, theirs);
        let kinds: Vec<_> = merge.chunks.iter().map(|c| c.kind).collect();
        assert_eq!(kinds, [ChunkKind::Conflict, ChunkKind::Theirs, ChunkKind::Ours]);
        // the conflict keeps the base line until a side is taken
        assert_eq!(result, "a\nb\nc\nd\nX\ne\nF\ng\n");
        assert_eq!(merge.unresolved(), 1);
        assert_eq!(merge.chunks[0].result, 1..2);
        assert_eq!(merge.chunks[1].result, 4..5);
        assert_eq!(merge.chunks[1].base, 4..4);
        assert_eq!(merge.chunks[2].ours, 5..6);
        assert_eq!(merge.chunks[2].theirs, 6..7);
        assert_eq!(merge.chunks[2].result, 6..7);
    }

    #[test]
    fn merge_clean_keeps_both_changes_or_refuses_a_clash() {
        // typed on line b here, a block removed further down on disk
        assert_eq!(merge_clean(BASE, "a\nB\nc\nd\ne\nf\ng\n", "a\nb\nc\nd\ng\n").as_deref(), Some("a\nB\nc\nd\ng\n"));
        // nothing typed that the disk does not have: the disk text
        assert_eq!(merge_clean(BASE, BASE, "a\ng\n").as_deref(), Some("a\ng\n"));
        // both changed line b, differently
        assert_eq!(merge_clean(BASE, "a\nB1\nc\nd\ne\nf\ng\n", "a\nB2\nc\nd\ne\nf\ng\n"), None);
    }

    #[test]
    fn same_change_on_both_sides_is_no_conflict() {
        let both = "a\nB\nc\nd\ne\nf\ng\n";
        let (merge, result) = Merge::new(BASE, both, both);
        assert_eq!(merge.chunks.len(), 1);
        assert_eq!(merge.chunks[0].kind, ChunkKind::Same);
        assert_eq!(result, both);
        assert_eq!(merge.unresolved(), 0);
    }

    #[test]
    fn apply_one_side_then_the_other_appends() {
        let (mut merge, result) = Merge::new(BASE, "a\nOURS\nc\nd\ne\nf\ng\n", "a\nT1\nT2\nc\nd\ne\nf\ng\n");
        assert_eq!(merge.chunks[0].kind, ChunkKind::Conflict);
        let result = merge.apply(&result, 0, Side::Theirs);
        assert_eq!(result, "a\nT1\nT2\nc\nd\ne\nf\ng\n");
        assert_eq!(merge.chunks[0].result, 1..3);
        assert_eq!(merge.unresolved(), 1);
        let result = merge.apply(&result, 0, Side::Ours);
        assert_eq!(result, "a\nT1\nT2\nOURS\nc\nd\ne\nf\ng\n");
        assert_eq!(merge.chunks[0].result, 1..4);
        assert_eq!(merge.unresolved(), 0);
    }

    #[test]
    fn apply_shifts_later_chunks_and_ignore_resolves() {
        let (mut merge, result) = Merge::new(BASE, "a\nO\nc\nd\ne\nO2\ng\n", "a\nT\nc\nd\ne\nT2\ng\n");
        assert_eq!(merge.chunks.len(), 2);
        let result = merge.apply(&result, 0, Side::Ours);
        let result = merge.apply(&result, 0, Side::Theirs);
        assert_eq!(merge.chunks[1].result, 6..7);
        merge.ignore(1, Side::Ours);
        let result = merge.apply(&result, 1, Side::Theirs);
        assert_eq!(result, "a\nO\nT\nc\nd\ne\nT2\ng\n");
        assert_eq!(merge.unresolved(), 0);
    }

    #[test]
    fn typing_follows_the_chunks() {
        let (mut merge, result) = Merge::new(BASE, "a\nO\nc\nd\ne\nf\ng\n", "a\nT\nc\nd\ne\nf\nG\n");
        assert_eq!(merge.chunks.iter().map(|c| c.kind).collect::<Vec<_>>(), [ChunkKind::Conflict, ChunkKind::Theirs]);
        // a line typed inside the conflict
        let typed = "a\nb\nmine\nc\nd\ne\nf\nG\n";
        merge.edited(&result, typed);
        assert_eq!(merge.chunks[0].result, 1..3);
        assert_eq!(merge.chunks[0].kind, ChunkKind::Conflict);
        assert_eq!(merge.chunks[1].result, 7..8);
        // a line changed where no side changed anything: a chunk of its own, level with the rest
        let typed2 = "a\nb\nmine\nc\nD\ne\nf\nG\n";
        merge.edited(typed, typed2);
        assert_eq!(merge.chunks.len(), 3);
        assert_eq!(merge.chunks[1].kind, ChunkKind::Edited);
        assert_eq!(merge.chunks[1].result, 4..5);
        assert_eq!(merge.chunks[1].ours, 3..4);
        assert_eq!(merge.chunks[1].theirs, 3..4);
        assert_eq!(merge.chunks[2].result, 7..8);
        // the rows still line up: the first chunk has 2 result lines against 1 on each side
        assert_eq!(merge.aligned_rows().skip(1).take(2).collect::<Vec<_>>(), [4, 7]);
    }

    #[test]
    fn undo_and_redo_bring_the_chunks_back() {
        let (mut merge, result) = Merge::new(BASE, "a\nO\nc\nd\ne\nf\ng\n", "a\nT\nc\nd\ne\nf\ng\n");
        let first = merge.chunks.clone();
        // typed where no side changed anything, and undone: no change is left
        let typed = "a\nb\nc\nD\ne\nf\ng\n";
        merge.edited(&result, typed);
        assert_eq!(merge.chunks.len(), 2);
        merge.edited(typed, &result);
        assert_eq!(merge.chunks, first);
        // a side taken, and undone: the conflict is open again; redo takes it again
        let taken = merge.apply(&result, 0, Side::Ours);
        merge.ignore(0, Side::Theirs);
        assert_eq!(merge.unresolved(), 0);
        merge.edited(&taken, &result);
        assert_eq!(merge.chunks, first);
        assert_eq!(merge.unresolved(), 1);
        merge.edited(&result, &taken);
        assert_eq!(merge.unresolved(), 0);
        // typed over the conflict and lines around it, and undone
        merge.edited(&taken, &result);
        let over = "X\nd\ne\nf\ng\n";
        merge.edited(&result, over);
        assert_eq!(merge.unresolved(), 0);
        merge.edited(over, &result);
        assert_eq!(merge.chunks, first);
    }

    #[test]
    fn typing_over_two_chunks_merges_them() {
        let (mut merge, result) = Merge::new(BASE, "a\nO\nc\nd\ne\nf\ng\n", "a\nb\nc\nT\ne\nf\ng\n");
        assert_eq!(merge.chunks.len(), 2);
        // b..d replaced by one line
        let typed = "a\nX\ne\nf\ng\n";
        merge.edited(&result, typed);
        assert_eq!(merge.chunks.len(), 1);
        let c = &merge.chunks[0];
        assert_eq!(c.kind, ChunkKind::Edited);
        assert_eq!(c.result, 1..2);
        assert_eq!(c.ours, 1..4);
        assert_eq!(c.theirs, 1..4);
        assert!(c.is_resolved());
    }

    #[test]
    fn take_all_and_missing_final_newline() {
        let (mut merge, _) = Merge::new("x\ny", "x\nours", "x\ntheirs");
        assert_eq!(merge.unresolved(), 1);
        assert_eq!(merge.take_all(Side::Theirs), "x\ntheirs");
        assert_eq!(merge.unresolved(), 0);
        // a last line without line ending that gets a line after it
        assert_eq!(replace_lines("a\nb", 1..2, &["b", "c\n"]), "a\nb\nc\n");
    }

    #[test]
    fn line_edit_finds_the_changed_lines() {
        assert_eq!(line_edit("a\nb\nc\n", "a\nX\nY\nc\n"), (1, 1, 2));
        assert_eq!(line_edit("a\nb\n", "a\nb\n"), (2, 0, 0));
        assert_eq!(line_edit("a\n", "a\nb\n"), (1, 0, 1));
    }
}
