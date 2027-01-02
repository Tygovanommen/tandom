//! A diff of one file as an editor tab, as in PhpStorm: the old version (HEAD, or a branch) on
//! the left and the new one (the file on disk, or HEAD) on the right, side by side or unified.
//! Added lines are green, deleted ones grey-red, modified ones blue; a toolbar steps through the
//! changes (also F7 / Shift+F7), rolls the file back, opens it in the editor and switches the
//! layout. The drawing (virtualised rows, line numbers, syntax colours, word-level changes,
//! scrolling both sides as one) is gpui-kit's `Diff` component; the versions and the change
//! blocks come from `tandom_core` (`api::git_file_diff`).
//!
//! A diff against the file on disk is editable side by side: the file itself is on the right,
//! in a code editor, and the changes follow the typing (`editable.rs`). The unified layout and
//! diffs of commits only show, through gpui-kit's diff component.
//!
//! A diff of local changes has a check box at each change, as PhpStorm's commit diff: an
//! unticked change stays out of the next commit (`hunk_choices.rs`). A click on a line selects
//! its change (F7 steps through them); "Revert change" puts the selected one back as in HEAD,
//! and in the read-only layout a double click on a line opens the file in the editor there.
//!
//! Pictures are shown as pictures (`pictures.rs`), an SVG also as text. A video or a PDF is not
//! compared; a button opens it.

mod editable;
mod pictures;

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::component::diff::{
    Diff, DiffChangeIndicator, DiffDecoration, DiffFile, DiffGutterMarker, DiffHunkSeparator, DiffLineRange, DiffLinePosition, DiffMode, DiffSide,
    DiffState,
};
use gpui_kit::component::scroll::ScrollbarMode;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, ChangeKind, DiffChange, FileDiff, Version};

use crate::access::{self, Explained as _};
use crate::symbols::{Leads, Symbol};
use crate::theme::px;
use crate::editor_pane::FileStamp;
use crate::file_tree::RepoRoot;
use crate::theme::Tone;
use crate::{assets, change_marks, hunk_choices, theme, ui};

/// PhpStorm's diff colours, laid over the code as translucent fills.
const ADDED: Tone = theme::tone(0x3f8a4f, 0x4caf62);
const DELETED: Tone = theme::tone(0x8a5a57, 0xd9776f);
const MODIFIED: Tone = theme::tone(0x3d6fb4, 0x5b94e0);
const FILL: f32 = 0.32;
/// Lines of unchanged code kept around each change when unchanged parts are folded.
const FOLD_CONTEXT: usize = 4;

/// What a diff tab compares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffSource {
    pub repo: RepoRoot,
    /// Inside the repo, with `/`.
    pub path: String,
    /// The old version: `Version::Rev("HEAD")` for local changes, a branch for "Compare with".
    pub left: Version,
    /// The new version: `Version::WorkTree` for local changes.
    pub right: Version,
    /// The file's name in the old version when it was renamed since (Git History).
    pub left_path: Option<String>,
}

impl DiffSource {
    /// Local changes of a file: HEAD against the file on disk.
    pub fn local(repo: RepoRoot, path: String) -> Self {
        DiffSource { repo, path, left: Version::Rev("HEAD".into()), right: Version::WorkTree, left_path: None }
    }

    /// What commit `hash` changed in a file: its first parent against it.
    pub fn commit(repo: RepoRoot, hash: &str, path: String, left_path: Option<String>) -> Self {
        DiffSource { repo, path, left: Version::Rev(format!("{hash}^")), right: Version::Rev(hash.to_string()), left_path }
    }

    /// The editor-tab key: one tab per file and comparison.
    pub fn key(&self) -> String {
        let abs = self.abs_path();
        match (&self.left, &self.right) {
            (Version::Snapshot { file, .. }, _) | (_, Version::Snapshot { file, .. }) => format!("snapshot:{}:{}", file.display(), abs.display()),
            (Version::Rev(rev), Version::WorkTree) if rev == "HEAD" => format!("diff:{}", abs.display()),
            (Version::Rev(rev), Version::WorkTree) => format!("compare:{rev}:{}", abs.display()),
            (Version::Rev(rev), Version::Rev(right)) => format!("compare:{rev}:{right}:{}", abs.display()),
            (Version::WorkTree, _) => format!("diff-worktree:{}", abs.display()),
        }
    }

    pub fn abs_path(&self) -> PathBuf {
        self.repo.dir.join(&self.path)
    }

    pub fn file_name(&self) -> String {
        self.path.rsplit('/').next().unwrap_or(&self.path).to_string()
    }

    /// Only a diff against the file on disk can be rolled back.
    pub fn is_local(&self) -> bool {
        self.right == Version::WorkTree && self.left == Version::Rev("HEAD".into())
    }

    fn label(version: &Version) -> String {
        match version {
            Version::Rev(rev) if rev == "HEAD" => "HEAD (last commit)".to_string(),
            Version::Rev(rev) => match rev.strip_suffix('^') {
                Some(child) if is_hash(child) => format!("{} (before {})", short_rev(rev), short_rev(child)),
                _ => short_rev(rev),
            },
            Version::WorkTree => "Your version".to_string(),
            Version::Snapshot { label, .. } => label.clone(),
        }
    }

    /// The old side's path (differs from `path` for a renamed file).
    fn old_path(&self) -> &str {
        self.left_path.as_deref().unwrap_or(&self.path)
    }
}

/// A full commit hash.
fn is_hash(rev: &str) -> bool {
    rev.len() == 40 && rev.chars().all(|c| c.is_ascii_hexdigit())
}

/// A revision for people: hashes cut to 8 characters (`abc12345^` keeps its `^`).
pub fn short_rev(rev: &str) -> String {
    let (base, suffix) = match rev.strip_suffix('^') {
        Some(base) => (base, "^"),
        None => (rev, ""),
    };
    if is_hash(base) {
        format!("{}{suffix}", &base[..8])
    } else {
        rev.to_string()
    }
}

impl DiffSource {
    /// The commit this diff shows the changes of (`hash^` against `hash`).
    fn commit_hash(&self) -> Option<&str> {
        match (&self.left, &self.right) {
            (Version::Rev(left), Version::Rev(right)) if left.strip_suffix('^') == Some(right.as_str()) => Some(right),
            _ => None,
        }
    }
}

pub enum DiffViewEvent {
    /// "Open in editor", or a double click on a line: the file, and the 1-based line to show.
    OpenFile(PathBuf, Option<usize>),
    /// A change was reverted: the file on disk is different now.
    Changed,
    /// "Rollback": the shell asks first, then rolls back.
    Rollback(DiffSource),
    /// A name in the code was followed.
    Symbol(Symbol, Leads),
}

pub struct DiffView {
    source: DiffSource,
    state: Entity<DiffState>,
    /// The patch of the changes shown.
    patch: String,
    /// The patch the diff component has, to skip parsing one that did not change.
    parsed: String,
    /// The lines of the old version in `parsed`.
    old_lines: usize,
    changes: Vec<DiffChange>,
    added: usize,
    deleted: usize,
    /// The path as the diff component knows it (for decorations).
    file_path: SharedString,
    loading: bool,
    /// The Refresh icon turning while the diff is read again.
    spin: ui::Spin,
    /// Why there is nothing to show: an error, or "no differences".
    message: Option<SharedString>,
    mode: DiffMode,
    folded: bool,
    /// The new side does not exist (a deleted file): nothing to open.
    right_missing: bool,
    focus: FocusHandle,
    /// The change a click on a line (or F7) selected: index into `changes`.
    current: Option<usize>,
    /// The file on disk when it was last read, for a working tree side: a refresh that finds it
    /// the same skips the git call.
    stamp: Option<FileStamp>,
    /// Why "Revert change" did not work.
    revert_error: Option<SharedString>,
    /// The editors of the editable layout, once the file was read.
    edit: Option<editable::EditPair>,
    /// The versions of a picture, shown instead of text.
    pictures: Option<pictures::Pictures>,
    /// An SVG is shown as text, not as a picture.
    as_text: bool,
    /// Versions `reload` read, for the editors at the next frame (they need the window).
    pending: Option<editable::Loaded>,
    /// Counts the reads, so a slow one does not replace what a later one found.
    generation: usize,
    /// Redraws the check boxes when the Commit view ticks a file again.
    _choices: Subscription,
}

impl EventEmitter<DiffViewEvent> for DiffView {}

impl DiffView {
    pub fn new(source: DiffSource, cx: &mut Context<Self>) -> Self {
        let mode = DiffMode::Split;
        let state = cx.new(|cx| DiffState::new(Vec::<DiffFile>::new(), cx).with_mode(mode).with_context_lines(None));
        let focus = state.read(cx).focus_handle(cx);
        let mut this = DiffView {
            source,
            state,
            patch: String::new(),
            parsed: String::new(),
            old_lines: 0,
            changes: Vec::new(),
            added: 0,
            deleted: 0,
            file_path: SharedString::default(),
            loading: true,
            spin: ui::Spin::default(),
            message: None,
            mode,
            folded: false,
            right_missing: false,
            focus,
            current: None,
            stamp: None,
            revert_error: None,
            edit: None,
            pictures: None,
            as_text: false,
            pending: None,
            generation: 0,
            _choices: cx.observe_global::<hunk_choices::HunkChoices>(|_, cx| cx.notify()),
        };
        this.reload(cx);
        this
    }

    /// The name at the cursor, for Go to Definition; only the side by side editors have one.
    pub fn symbol_at_cursor(&self, window: &Window, cx: &App) -> Option<Symbol> {
        self.edit.as_ref()?.symbol_at_cursor(window, cx)
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    /// Shows another comparison in this view (the Git Log's diff preview tab).
    pub fn set_source(&mut self, source: DiffSource, cx: &mut Context<Self>) {
        if self.source == source {
            return;
        }
        self.source = source;
        self.edit = None;
        self.pictures = None;
        self.pending = None;
        self.patch.clear();
        self.changes.clear();
        self.message = None;
        self.loading = true;
        self.reload(cx);
        cx.notify();
    }

    pub fn title(&self) -> SharedString {
        if let Some(hash) = self.source.commit_hash() {
            return format!("{} @ {}", self.source.file_name(), short_rev(hash)).into();
        }
        match &self.source.left {
            Version::Rev(rev) if rev != "HEAD" => format!("{} ↔ {}", self.source.file_name(), short_rev(rev)).into(),
            _ => self.source.file_name().into(),
        }
    }

    /// Reads both versions again when they may have changed: the file on disk changed (or came
    /// or went), or the HEAD of the repo moved (`moved`, which can change what `HEAD` or a branch
    /// is). The changes of a commit never change.
    pub fn reload_if_stale(&mut self, moved: &[PathBuf], cx: &mut Context<Self>) {
        let disk = self.source.right == Version::WorkTree && FileStamp::of(&self.source.abs_path()) != self.stamp;
        if disk || (self.source.commit_hash().is_none() && moved.contains(&self.source.repo.dir)) {
            self.reload(cx);
        }
    }

    /// Reads both versions again (after a save, a rollback, a pull).
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let (source, as_text) = (self.source.clone(), self.as_text);
        self.generation += 1;
        let generation = self.generation;
        // Before git reads it: a write in between is seen by the next refresh.
        self.stamp = if source.right == Version::WorkTree { FileStamp::of(&source.abs_path()) } else { None };
        self.spin.start();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { load(&source, as_text) }).await;
            this.update(cx, |this, cx| {
                // Read again since, or another file is shown: that read has the last word.
                if this.generation != generation {
                    return;
                }
                this.loading = false;
                this.spin.stop(cx, |this| &mut this.spin);
                match result {
                    Err(error) => {
                        this.message = Some(error.into());
                        this.pictures = None;
                        this.patch.clear();
                        this.changes.clear();
                    }
                    Ok(Loaded::Pictures(loaded)) => {
                        this.message = None;
                        this.right_missing = loaded.new.is_none();
                        this.patch.clear();
                        this.changes.clear();
                        this.current = None;
                        let before = this.pictures.take();
                        this.pictures = Some(pictures::Pictures::new(loaded, &this.source, before, cx));
                    }
                    // the file is on disk: the editors show it (at the next frame)
                    Ok(Loaded::Text(diff, Some(loaded))) => {
                        this.message = None;
                        this.pictures = None;
                        this.pending = Some(loaded);
                        if !this.edit.as_ref().is_some_and(|pair| pair.is_dirty()) {
                            this.set_diff(diff, cx);
                        }
                    }
                    Ok(Loaded::Text(diff, None)) => {
                        this.edit = None;
                        this.pictures = None;
                        this.show_diff(diff, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Shows a diff that cannot be edited (of a commit, or of a deleted file).
    fn show_diff(&mut self, diff: FileDiff, cx: &mut Context<Self>) {
        if diff.patch.is_empty() {
            self.message = Some("No differences: both versions are the same.".into());
            self.patch.clear();
            self.changes.clear();
            self.added = 0;
            self.deleted = 0;
            return;
        }
        self.message = None;
        self.patch = diff.patch;
        self.show_patch(cx);
        self.right_missing = self.patch.contains("\n+++ /dev/null\n");
        if self.source.is_local() {
            hunk_choices::prune(&self.source.abs_path(), &diff.changes, cx);
        }
        // the selection stays on a change that is still there
        let kept = self.current.and_then(|ix| self.changes.get(ix)).and_then(|old| diff.changes.iter().position(|c| c == old));
        self.current = kept;
        self.changes = diff.changes;
        self.added = diff.added;
        self.deleted = diff.deleted;
    }

    /// Hands `patch` to the diff component when it has another one.
    fn show_patch(&mut self, cx: &mut Context<Self>) {
        if self.patch == self.parsed {
            return;
        }
        self.parsed = self.patch.clone();
        // one hunk with every line of the file
        self.old_lines = self.patch.lines().skip_while(|l| !l.starts_with("@@")).filter(|l| l.starts_with([' ', '-'])).count();
        if self.patch.is_empty() {
            self.state.update(cx, |state, cx| state.set_files(Vec::<DiffFile>::new(), cx));
            return;
        }
        match DiffFile::parse(&self.patch) {
            Ok(files) => {
                let language = api::language_for(&self.source.abs_path());
                let files: Vec<DiffFile> = files.into_iter().map(|f| f.with_language(language)).collect();
                let path = files.first().map(|f| f.path().clone()).unwrap_or_default();
                // The same file read again (a save, Claude's edit, the git poll, Refresh): keep the
                // reading place, as `set_files` resets the viewport to the top otherwise.
                let anchor = (path == self.file_path)
                    .then(|| {
                        let state = self.state.read(cx);
                        state.top_visible_line(DiffSide::Modified).or_else(|| state.top_visible_line(DiffSide::Original))
                    })
                    .flatten();
                self.file_path = path;
                self.state.update(cx, |state, cx| {
                    state.set_files(files, cx);
                    if let Some(anchor) = anchor {
                        state.scroll_to_line(anchor, cx);
                    }
                });
            }
            Err(error) => self.message = Some(format!("Could not show this diff: {error}").into()),
        }
    }

    fn set_mode(&mut self, mode: DiffMode, cx: &mut Context<Self>) {
        let was = std::mem::replace(&mut self.mode, mode);
        if mode == DiffMode::Unified {
            if self.edit.is_some() && was != mode {
                // the side-by-side view compares without making the patch
                self.rediff(cx);
            }
            self.show_patch(cx);
        }
        self.state.update(cx, |state, cx| state.set_mode(mode, cx));
        cx.notify();
    }

    /// Shows an SVG as text or as a picture again.
    fn toggle_text(&mut self, cx: &mut Context<Self>) {
        // the picture is of the file on disk
        self.save_edits(false, cx);
        self.as_text = !self.as_text;
        self.pictures = None;
        self.message = None;
        self.loading = true;
        self.reload(cx);
    }

    fn toggle_fold(&mut self, cx: &mut Context<Self>) {
        self.folded = !self.folded;
        let lines = self.folded.then_some(FOLD_CONTEXT);
        self.state.update(cx, |state, cx| state.set_context_lines(lines, cx));
        cx.notify();
    }

    /// Selects the next or previous change and scrolls to it (wrapping around).
    fn step(&mut self, next: bool, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.changes.len();
        if count == 0 {
            return;
        }
        let ix = match (self.current, next) {
            (None, true) => 0,
            (None, false) => count - 1,
            (Some(ix), true) => (ix + 1) % count,
            (Some(ix), false) => (ix + count - 1) % count,
        };
        if self.is_editable() {
            self.reveal_change(ix, window, cx);
            return;
        }
        self.select_change(ix, true, cx);
        self.focus.focus(window, cx);
    }

    fn select_change(&mut self, ix: usize, scroll: bool, cx: &mut Context<Self>) {
        self.current = Some(ix);
        self.revert_error = None;
        if scroll {
            let position = self.change_position(&self.changes[ix]);
            self.state.update(cx, |state, cx| state.scroll_to_line(position, cx));
        }
        cx.notify();
    }

    /// Where a change starts: on the new side, or the old side for lines that were deleted.
    fn change_position(&self, change: &DiffChange) -> DiffLinePosition {
        if change.new_len > 0 {
            DiffLinePosition::new(self.file_path.clone(), DiffSide::Modified, change.new_start)
        } else {
            DiffLinePosition::new(self.file_path.clone(), DiffSide::Original, change.old_start)
        }
    }

    /// A click on a line: selects the change it is in; a double click opens the file there.
    fn line_clicked(&mut self, position: &DiffLinePosition, clicks: usize, cx: &mut Context<Self>) {
        let line = position.line();
        let side = position.side();
        let hit = self.changes.iter().position(|c| match side {
            DiffSide::Modified => line >= c.new_start && line < c.new_start + c.new_len,
            DiffSide::Original => line >= c.old_start && line < c.old_start + c.old_len,
        });
        if clicks >= 2 && self.source.right == Version::WorkTree && !self.right_missing {
            let new_line = match side {
                DiffSide::Modified => line,
                DiffSide::Original => new_line_of(&self.changes, line),
            };
            cx.emit(DiffViewEvent::OpenFile(self.source.abs_path(), Some(new_line)));
            return;
        }
        match hit {
            Some(ix) => self.select_change(ix, false, cx),
            None if self.current.is_some() => {
                self.current = None;
                cx.notify();
            }
            None => {}
        }
    }

    /// Puts the selected change back as HEAD has it (in the editable layout: as the left side
    /// has it, as an edit).
    fn revert_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(change) = self.current.and_then(|ix| self.changes.get(ix)).copied() else {
            return;
        };
        if self.edit.is_some() {
            if let Some(ix) = self.current {
                self.revert_in_editor(ix, window, cx);
            }
            return;
        }
        let (dir, path) = (self.source.repo.dir.clone(), self.source.path.clone());
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { api::git_revert_change(&dir, &path, &change) }).await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(_) => {
                        this.revert_error = None;
                        cx.emit(DiffViewEvent::Changed);
                    }
                    Err(error) => this.revert_error = Some(error.message.into()),
                }
                this.reload(cx);
            })
            .ok();
        })
        .detach();
    }

    /// PhpStorm's colours: green for added lines, grey-red for deleted ones, blue for modified
    /// ones on both sides (unified: the old lines red, the new ones green).
    fn decorations(&self) -> Vec<DiffDecoration> {
        let path = self.file_path.clone();
        let fill = |hex: Tone| theme::hsla(hex).opacity(FILL);
        let range = |side: DiffSide, start: usize, len: usize| DiffLineRange::new(path.clone(), side, start, start + len - 1);
        let unified = self.mode == DiffMode::Unified;
        let mut out = Vec::new();
        for (ix, change) in self.changes.iter().enumerate() {
            // the selected change a little stronger
            let fill = |hex: Tone| if Some(ix) == self.current { theme::hsla(hex).opacity(0.55) } else { fill(hex) };
            let (old, new) = match change.kind {
                ChangeKind::Added => (DELETED, ADDED),
                ChangeKind::Deleted => (DELETED, ADDED),
                ChangeKind::Modified if unified => (DELETED, ADDED),
                ChangeKind::Modified => (MODIFIED, MODIFIED),
            };
            if change.old_len > 0 {
                out.push(DiffDecoration::new(range(DiffSide::Original, change.old_start, change.old_len)).with_background(fill(old)));
            }
            if change.new_len > 0 {
                out.push(DiffDecoration::new(range(DiffSide::Modified, change.new_start, change.new_len)).with_background(fill(new)));
            }
        }
        out
    }

    /// The changes for the lane next to the scroll bar, at `rows` of the view.
    fn marks(&self, rows: Vec<std::ops::Range<usize>>) -> Vec<change_marks::Mark> {
        let mark = |(ix, (change, rows)): (usize, (&DiffChange, _))| {
            let hex = match change.kind {
                ChangeKind::Added => ADDED,
                ChangeKind::Deleted => DELETED,
                ChangeKind::Modified => MODIFIED,
            };
            change_marks::Mark { rows, color: theme::hsla(hex).opacity(if Some(ix) == self.current { 1. } else { 0.8 }) }
        };
        self.changes.iter().zip(rows).enumerate().map(mark).collect()
    }

    /// The lane of the read-only layouts. Fragments unfolded by hand are not known here, the
    /// marks are a little off then; a click still goes to the right change.
    fn render_lane(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (rows, total) = change_marks::change_rows(&self.changes, self.old_lines, self.mode == DiffMode::Unified, self.folded.then_some(FOLD_CONTEXT));
        // the row height of gpui-kit's diff
        let line_height = cx.theme().mono_font_size * (window.rem_size() / theme::raw_px(16.)) * 1.6;
        let view = cx.weak_entity();
        change_marks::lane("diff-marks", self.marks(rows), move |_| (total as f32, line_height), move |ix, window, cx| {
            view.update(cx, |this, cx| {
                this.select_change(ix, true, cx);
                this.focus.focus(window, cx);
            })
            .ok();
        })
    }

    /// Whether the changes get check boxes: local changes of a file that is still there.
    fn pick_changes(&self) -> bool {
        let dirty = self.edit.as_ref().is_some_and(|pair| pair.is_dirty());
        self.source.is_local() && !self.right_missing && !self.changes.is_empty() && self.message.is_none() && !dirty
    }

    /// A check box at the first line of each change: on the new side, or the old side for
    /// lines that were only deleted.
    fn gutter_markers(&self) -> Vec<DiffGutterMarker> {
        let path = self.file_path.clone();
        self.changes
            .iter()
            .enumerate()
            .map(|(ix, change)| {
                let position = if change.new_len > 0 {
                    DiffLinePosition::new(path.clone(), DiffSide::Modified, change.new_start)
                } else {
                    DiffLinePosition::new(path.clone(), DiffSide::Original, change.old_start)
                };
                DiffGutterMarker::new(ElementId::NamedInteger("diff-hunk".into(), ix as u64), position).with_label("Include this change in the commit")
            })
            .collect()
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let has_changes = !self.changes.is_empty() && self.message.is_none();
        let split = self.mode == DiffMode::Split;
        let count = self.changes.len();
        let left_out = if self.pick_changes() {
            let file = self.source.abs_path();
            self.changes.iter().filter(|change| hunk_choices::is_excluded(&file, change, cx)).count()
        } else {
            0
        };
        let editable = self.is_editable();
        let pictures = self.pictures.as_ref();
        let summary = if let Some(pictures) = pictures {
            pictures.summary().to_string()
        } else if (self.loading && self.edit.is_none()) || self.message.is_some() {
            String::new()
        } else if let Some(ix) = self.current.filter(|ix| *ix < count) {
            format!("Change {} of {count} · +{} −{}", ix + 1, self.added, self.deleted)
        } else if left_out > 0 {
            format!("{} of {count} changes ticked for the commit · +{} −{}", count - left_out, self.added, self.deleted)
        } else {
            format!("{} · +{} −{}", if count == 1 { "1 change".to_string() } else { format!("{count} changes") }, self.added, self.deleted)
        };
        let summary = if count == 0 && self.edit.is_some() && pictures.is_none() && self.message.is_none() { "No differences".to_string() } else { summary };
        let alone = pictures.is_some_and(|pictures| !pictures.has_both());
        let local = self.source.is_local();
        let exists_on_disk = self.source.right == Version::WorkTree && !self.right_missing;
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .h(px(34.))
            .px(px(8.))
            .border_b_1()
            .border_color(theme::border())
            .text_size(theme::font_small())
            .child(
                tool("diff-prev", assets::ICON_ARROW_UP, "Previous difference (Shift+F7)", false, !has_changes)
                    .when(has_changes, |b| b.on_click(cx.listener(|this, _, window, cx| this.step(false, window, cx)))),
            )
            .child(
                tool("diff-next", assets::ICON_ARROW_DOWN, "Next difference (F7)", false, !has_changes)
                    .when(has_changes, |b| b.on_click(cx.listener(|this, _, window, cx| this.step(true, window, cx)))),
            )
            .child(div().w(px(1.)).h(px(16.)).mx(px(6.)).bg(theme::border_input()))
            .child(tool("diff-split", assets::ICON_SPLIT, "Side-by-side viewer", split && !alone, alone)
                .when(!alone, |b| b.on_click(cx.listener(|this, _, _, cx| this.set_mode(DiffMode::Split, cx)))))
            .child(
                tool("diff-unified", assets::ICON_UNIFIED, if pictures.is_some() { "One above the other" } else { "Unified viewer" }, !split && !alone, alone)
                    .when(!alone, |b| b.on_click(cx.listener(|this, _, _, cx| this.set_mode(DiffMode::Unified, cx)))),
            )
            .when(pictures::has_text(&self.source.path), |bar| {
                bar.child(tool("diff-as-text", assets::ICON_CODE, "Show as text", self.as_text, false).on_click(cx.listener(|this, _, _, cx| this.toggle_text(cx))))
            })
            .when(!editable && pictures.is_none(), |bar| {
                bar.child(
                    tool("diff-fold", assets::ICON_FOLD, "Collapse unchanged fragments", self.folded, false)
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_fold(cx))),
                )
            })
            .child(div().w(px(1.)).h(px(16.)).mx(px(6.)).bg(theme::border_input()))
            .when(local, |bar| {
                bar.child(tool("diff-rollback", assets::ICON_ROLLBACK, "Rollback…", false, false).on_click(cx.listener(|this, _, _, cx| {
                    cx.emit(DiffViewEvent::Rollback(this.source.clone()));
                })))
            })
            .when(exists_on_disk, |bar| {
                bar.child(tool("diff-open", assets::ICON_EXTERNAL, "Open in editor", false, false).on_click(cx.listener(|this, _, _, cx| {
                    let line = if this.is_editable() { this.caret_line(cx) } else { this.current.and_then(|ix| this.changes.get(ix)).map(|c| c.new_start.max(1)) };
                    cx.emit(DiffViewEvent::OpenFile(this.source.abs_path(), line));
                })))
            })
            .child(
                tool_with("diff-reload", self.spin.icon("diff-reload-spin", tool_glyph(assets::ICON_RELOAD, false), cx), "Refresh", false, false)
                    .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
            )
            .child(div().ml(px(8.)).flex_none().text_color(theme::muted()).child(access::text("diff-summary", summary)))
            .when((local || editable) && exists_on_disk && self.current.is_some(), |bar| {
                bar.child(
                    div().ml(px(8.)).child(
                        ui::button("diff-revert-change", "Revert change", ui::ButtonKind::Secondary, false)
                            .h(px(22.))
                            .px(px(8.))
                            .explain("Put the selected change back as on the left")
                            .on_click(cx.listener(|this, _, window, cx| this.revert_current(window, cx))),
                    ),
                )
            })
            .when_some(self.revert_error.clone(), |bar, error| bar.child(div().ml(px(8.)).min_w_0().truncate().text_color(theme::red_text()).child(error)))
            .children(self.render_conflict(cx))
            .child(div().flex_1())
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(theme::muted())
                    .child(format!("{} · {}", self.source.repo.name, self.source.path)),
            )
    }

    /// The names of the two versions above the code.
    fn render_sides(&self) -> impl IntoElement {
        let left = DiffSource::label(&self.source.left);
        let right = DiffSource::label(&self.source.right);
        let cell = |text: String| div().flex_1().min_w_0().px(px(12.)).truncate().child(text);
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(24.))
            .border_b_1()
            .border_color(theme::border())
            .text_size(theme::font_tiny())
            .text_color(theme::muted())
            .map(|row| {
                if self.mode == DiffMode::Split {
                    row.child(cell(left)).child(div().w(px(1.)).h_full().bg(theme::border())).child(cell(right))
                } else {
                    row.child(cell(format!("{left}  →  {right}")))
                }
            })
    }
}

/// What `load` read.
enum Loaded {
    /// The diff, and when the new side is the file on disk the texts for the editable layout.
    Text(FileDiff, Option<editable::Loaded>),
    Pictures(pictures::Loaded),
}

/// Both versions of the file.
fn load(source: &DiffSource, as_text: bool) -> Result<Loaded, String> {
    if pictures::is_picture(source, as_text) {
        return pictures::load(source).map(Loaded::Pictures);
    }
    if let Some(what) = media(&source.path) {
        return Err(format!("{what} can not be compared here."));
    }
    let dir = &source.repo.dir;
    if source.right != Version::WorkTree {
        return api::git_file_diff_renamed(dir, source.old_path(), &source.path, &source.left, &source.right).map(|diff| Loaded::Text(diff, None)).map_err(|e| e.message);
    }
    let old = api::git_file_text(dir, source.old_path(), &source.left).map_err(|e| e.message)?;
    let new = api::git_file_text(dir, &source.path, &Version::WorkTree).map_err(|e| e.message)?;
    if old.is_none() && new.is_none() {
        return Err(format!("{} exists in neither version.", source.path));
    }
    let diff = api::diff_versions(&source.path, old.as_deref(), new.as_deref());
    // The text of a link is where it points; saving would write that into the file there.
    let link = std::fs::symlink_metadata(source.abs_path()).is_ok_and(|meta| meta.is_symlink());
    Ok(Loaded::Text(diff, new.filter(|_| !link).map(|new| editable::Loaded { old, new })))
}

/// Files with a viewer of their own that have no diff.
fn media(path: &str) -> Option<&'static str> {
    let path = Path::new(path);
    if api::is_video(path) {
        Some("Videos")
    } else {
        path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("pdf")).then_some("PDFs")
    }
}

/// The line on the new side that line `old_line` of the old side became (for a deleted line: the
/// line where it was).
fn new_line_of(changes: &[DiffChange], old_line: usize) -> usize {
    let mut shift: isize = 0;
    for change in changes {
        if old_line < change.old_start {
            break;
        }
        if old_line < change.old_start + change.old_len {
            return change.new_start.max(1);
        }
        shift += change.new_len as isize - change.old_len as isize;
    }
    (old_line as isize + shift).max(1) as usize
}

/// The check box of a change in the gutter, a little smaller than the line.
fn hunk_box(id: ElementId, ticked: bool) -> ui::Press {
    ui::clickable(id)
        .role(Role::CheckBox)
        .aria_toggled(ticked.into())
        .flex()
        .size_full()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(13.))
                .rounded(px(3.))
                .border_1()
                .map(|b| {
                    if ticked {
                        b.bg(theme::text()).border_color(theme::text()).child(ui::glyph(assets::ICON_CHECK, px(10.), theme::panel()))
                    } else {
                        b.bg(theme::input_bg()).border_color(theme::border_popover())
                    }
                }),
        )
}

/// A square toolbar button with a tooltip; `on` draws it pressed.
fn tool(id: &'static str, icon: &'static str, tip: &'static str, on: bool, disabled: bool) -> ui::Press {
    tool_with(id, tool_glyph(icon, on).into_any_element(), tip, on, disabled)
}

fn tool_glyph(icon: &'static str, on: bool) -> Svg {
    ui::glyph(icon, px(15.), if on { theme::text() } else { theme::text_soft() })
}

fn tool_with(id: &'static str, icon: AnyElement, tip: &'static str, on: bool, disabled: bool) -> ui::Press {
    ui::clickable(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(26.))
        .rounded(theme::radius())
        .when(on, |b| b.bg(theme::raised()))
        .when(!disabled, |b| b.cursor_pointer().hover(|s| s.bg(theme::raised())))
        .when(disabled, |b| b.opacity(0.4).unusable(true))
        .explain(tip)
        .child(icon)
}

impl Render for DiffView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.apply_loaded(window, cx);
        let no_differences = self.pictures.is_none() && self.edit.is_some() && self.mode == DiffMode::Unified && self.changes.is_empty();
        let message = self.message.clone().or_else(|| no_differences.then(|| "No differences: both versions are the same.".into()));
        let body = match &message {
            Some(message) => div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(12.))
                .px(px(24.))
                .text_color(theme::muted())
                .child(message.clone())
                // `stamp`: the file is on disk
                .when(media(&self.source.path).is_some() && self.stamp.is_some(), |body| {
                    body.child(ui::small_button("diff-open-media", "Open").on_click(cx.listener(|this, _, _, cx| {
                        cx.emit(DiffViewEvent::OpenFile(this.source.abs_path(), None));
                    })))
                })
                .into_any_element(),
            None if self.pictures.is_some() => self.pictures.as_ref().map(|pictures| pictures.render(&self.source, self.mode)).unwrap_or_else(|| div().into_any_element()),
            None if self.is_editable() => self.render_editable(window, cx),
            None if self.loading => ui::loading_area("Reading…").into_any_element(),
            None => {
                let view = cx.entity().downgrade();
                let mut diff = Diff::new(&self.state)
                    .on_line_click(move |position, event, _, cx| {
                        let clicks = event.click_count();
                        view.update(cx, |this, cx| this.line_clicked(position, clicks, cx)).ok();
                    })
                    .header_visible(false)
                    .hunk_separator(DiffHunkSeparator::Simple)
                    .change_indicator(DiffChangeIndicator::Bars)
                    .change_background(false)
                    .decorations(self.decorations())
                    .horizontal_scrollbar_mode(ScrollbarMode::Scrolling);
                if self.pick_changes() {
                    let file = self.source.abs_path();
                    let changes = Rc::new(self.changes.clone());
                    diff = diff.gutter_markers(self.gutter_markers()).render_gutter_marker(move |marker, _, cx| {
                        let ix = match marker.id() {
                            ElementId::NamedInteger(_, ix) => *ix as usize,
                            _ => 0,
                        };
                        let change = changes.get(ix).copied();
                        let ticked = change.is_some_and(|change| !hunk_choices::is_excluded(&file, &change, cx));
                        let (file, all) = (file.clone(), changes.clone());
                        hunk_box(marker.id().clone(), ticked)
                            .explain("Include this change in the commit")
                            .on_click(move |_, _, cx| {
                                if let Some(change) = change {
                                    hunk_choices::toggle(&file, change, &all, cx);
                                }
                            })
                    });
                }
                let lane = self.render_lane(window, cx);
                div().flex_1().min_h_0().flex().child(div().flex_1().min_w_0().h_full().child(diff.size_full())).child(lane).into_any_element()
            }
        };
        div()
            .id("diff-view")
            .key_context("DiffView")
            // JetBrains Mono would draw `->` as an arrow.
            .font_features(FontFeatures::disable_ligatures())
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::panel())
            .when(self.is_editable(), |view| view.track_focus(&self.focus))
            .on_action(cx.listener(|this, _: &crate::Save, _, cx| {
                if this.edit.is_some() {
                    this.save_edits(false, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "f7" {
                    this.step(!event.keystroke.modifiers.shift, window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(self.render_toolbar(cx))
            .when(self.message.is_none() && self.pictures.is_none(), |view| view.child(self.render_sides()))
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::{load, pictures, DiffSource, Loaded, RepoRoot};

    fn repo(name: &str) -> RepoRoot {
        let dir = std::env::temp_dir().join(format!("tandom-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(tandom_core::git::run(&dir, &["init", "-q"]).ok());
        RepoRoot { name: "r".into(), dir }
    }

    /// Its text is where it points: saved from an editor, that would land in the file there.
    #[test]
    fn a_link_is_shown_but_not_edited() {
        let repo = repo("link-diff");
        std::fs::write(repo.dir.join("real.txt"), "precious\n").unwrap();
        std::os::unix::fs::symlink("real.txt", repo.dir.join("link.txt")).unwrap();
        std::os::unix::fs::symlink("real.png", repo.dir.join("link.png")).unwrap();
        let open = |path: &str| match load(&DiffSource::local(repo.clone(), path.into()), false).unwrap() {
            Loaded::Text(diff, editable) => (diff, editable),
            Loaded::Pictures(_) => panic!("{path} is not a picture"),
        };
        assert!(open("real.txt").1.is_some());
        let (diff, editable) = open("link.txt");
        assert!(editable.is_none());
        assert!(diff.patch.contains("+real.txt"), "{}", diff.patch);
        assert!(open("link.png").0.patch.contains("+real.png"));
        std::fs::remove_dir_all(&repo.dir).unwrap();
    }

    #[test]
    fn pictures_are_read_as_bytes_and_an_svg_also_as_text() {
        let repo = repo("picture-diff");
        let write = |name: &str, bytes: &[u8]| std::fs::write(repo.dir.join(name), bytes).unwrap();
        let git = |args: &[&str]| {
            let args = [&["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"], args].concat();
            assert!(tandom_core::git::run(&repo.dir, &args).ok(), "{args:?}");
        };
        write("changed.png", b"\x89PNG\0old");
        write("gone.PNG", b"\x89PNG\0gone");
        write("icon.svg", b"<svg/>\n");
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "one"]);
        write("changed.png", b"\x89PNG\0new");
        write("new.png", b"\x89PNG\0added");
        write("demo.mp4", b"\0\0");
        std::fs::remove_file(repo.dir.join("gone.PNG")).unwrap();

        let source = |path: &str| DiffSource::local(repo.clone(), path.into());
        let versions = |path: &str| match load(&source(path), false) {
            Ok(Loaded::Pictures(pictures::Loaded { old, new })) => (old, new),
            _ => panic!("{path} is a picture"),
        };
        assert_eq!(versions("changed.png"), (Some(b"\x89PNG\0old".to_vec()), Some(b"\x89PNG\0new".to_vec())));
        assert_eq!(versions("new.png"), (None, Some(b"\x89PNG\0added".to_vec())));
        assert_eq!(versions("gone.PNG"), (Some(b"\x89PNG\0gone".to_vec()), None));
        assert!(versions("icon.svg").1.is_some());
        assert!(matches!(load(&source("icon.svg"), true), Ok(Loaded::Text(_, Some(_)))));
        assert!(load(&source("nowhere.png"), false).is_err());
        assert!(load(&source("demo.mp4"), false).is_err_and(|e| e.starts_with("Videos")));
        std::fs::remove_dir_all(&repo.dir).unwrap();
    }
}
