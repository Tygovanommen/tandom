//! The editable form of a diff against the file on disk, as in PhpStorm: two code editors side
//! by side, the old version (read-only) on the left and the file itself on the right, where it
//! can be edited. Blank rows (spacers) pad the shorter side of each change so that the lines
//! stay level, both sides scroll as one, and the changes are worked out again as you type.
//!
//! Between the editors a strip shows each change, with » to put it back as the left side has
//! it (undoable, as any edit) and, for local changes, the box that keeps it in or out of the
//! next commit. The caret picks the change "Revert change" and F7 act on.
//!
//! Edits are written to disk a moment after typing stops, on ⌘S, when the right side loses
//! focus and when the tab closes, so the editor tabs, the Commit view and Claude see them. A
//! file that another program changed meanwhile is not overwritten unasked.

use std::cell::RefCell;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::diff::DiffMode;
use gpui_kit::component::input::{
    Editor, EditorState, InputEvent, LineDecoration, LineDecorationCollection, LineDecorationProvider, Position, RopeExt as _, Spacer,
    SpacerProvider,
};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, ChangeKind, DiffChange, FileDiff};

use crate::access::Explained as _;
use super::{hunk_box, DiffView, DiffViewEvent, ADDED, DELETED, FILL, MODIFIED};
use crate::symbols::{self, Symbol};
use crate::theme::px;
use crate::{assets, change_marks, hunk_choices, theme, ui};

/// How long after the last keystroke the file is written.
const SAVE_DELAY: Duration = Duration::from_millis(800);
/// Texts larger than this (both sides together) are compared off the main thread, a moment
/// after typing stops; smaller ones on every keystroke. Kept small: comparing many changed
/// lines can take long (up to the diff's one second limit).
const SYNC_DIFF_BYTES: usize = 64_000;
const DIFF_DELAY: Duration = Duration::from_millis(120);
/// The strip between the two editors.
const STRIP: f32 = 44.;
/// The fill of the blank rows that stand for lines the other side has.
const SPACER_FILL: f32 = 0.14;
/// The fill of the selected change.
const SELECTED_FILL: f32 = 0.55;

/// Both versions of the file, as read from git and from disk.
pub(super) struct Loaded {
    /// `None`: the file is not in the old version (a new file).
    pub old: Option<String>,
    pub new: String,
}

/// What the editors' line colours and spacers are drawn from.
#[derive(Default)]
struct Shared {
    changes: Vec<DiffChange>,
    current: Option<usize>,
    left_lines: usize,
    right_lines: usize,
}

/// The two editors of an editable diff, and the file's state on disk.
pub(super) struct EditPair {
    left: Entity<EditorState>,
    right: Entity<EditorState>,
    shared: Rc<RefCell<Shared>>,
    path: PathBuf,
    /// The old version; `None` when the file is new.
    old: Option<String>,
    /// The text as last read from or written to disk.
    on_disk: String,
    /// The text being written right now.
    saving: Option<String>,
    /// The right side has edits that are not on disk yet.
    dirty: bool,
    /// The edits, for writing them when the tab closes before the save timer ran.
    unsaved: Option<SharedString>,
    /// Another program changed the file after it was read here, and there are edits here:
    /// nothing is written until the user picks Overwrite or Reload.
    conflict: bool,
    /// The scroll offsets of the editors as last seen (left, right), to tell which one moved.
    seen_scroll: [Point<Pixels>; 2],
    /// An editor was told to follow the other one's scroll and has not got there yet: its next
    /// scroll is that (applied a layout later, maybe clamped) and is not passed back, or the
    /// sides would pull each other back while one is still scrolling.
    following: [bool; 2],
    /// The caret's line on the right as last seen.
    cursor_line: Option<u32>,
    diff_task: Option<Task<()>>,
    save_task: Option<Task<()>>,
    _decorations: [LineDecorationCollection; 2],
    _subscriptions: Vec<Subscription>,
}

impl Drop for EditPair {
    fn drop(&mut self) {
        // the tab closed before the save timer ran
        if let Some(text) = self.unsaved.take().filter(|_| !self.conflict) {
            if !api::changed_on_disk(&self.path, &self.on_disk) {
                let _ = api::save_edit(&self.path, &text);
            }
        }
    }
}

impl EditPair {
    fn new(view: &DiffView, window: &mut Window, cx: &mut Context<DiffView>) -> Self {
        let language = api::language_for(&view.source.abs_path());
        let make = |readonly: bool, window: &mut Window, cx: &mut Context<DiffView>| {
            let editor = cx.new(|cx| EditorState::new(window, cx).language(language).line_number(true).soft_wrap(false).indent_guides(true));
            editor.update(cx, |editor, cx| {
                editor.set_scrollbar_renderer(Some(ui::editor_scrollbars()));
                // one side would stretch past its end without the other and the strip
                editor.set_scroll_bounce(false, cx);
                editor.set_readonly(readonly, cx);
            });
            editor
        };
        let left = make(true, window, cx);
        let right = make(false, window, cx);
        for editor in [&left, &right] {
            let diff = cx.weak_entity();
            symbols::attach(editor, view.source.abs_path(), vec![view.source.repo.dir.clone()], move |symbol, leads, _, cx| {
                diff.update(cx, |_, cx| cx.emit(DiffViewEvent::Symbol(symbol, leads))).ok();
            }, cx);
        }
        let shared = Rc::new(RefCell::new(Shared::default()));
        let decorations = [(&left, true), (&right, false)].map(|(editor, is_left)| {
            editor.update(cx, |editor, cx| {
                editor.set_spacer_provider(Some(Rc::new(Spacers { shared: shared.clone(), left: is_left })), cx);
                editor.create_line_decorations_collection(Rc::new(Colors { shared: shared.clone(), left: is_left }), cx)
            })
        });
        let subscriptions = vec![
            cx.subscribe(&right, |this, _, event: &InputEvent, cx| match event {
                InputEvent::Change => this.edited(cx),
                InputEvent::Blur => this.save_edits(false, cx),
                _ => {}
            }),
            cx.observe(&left, |this, _, cx| this.editor_moved(true, cx)),
            cx.observe(&right, |this, _, cx| this.editor_moved(false, cx)),
        ];
        EditPair {
            left,
            right,
            shared,
            path: view.source.abs_path(),
            old: None,
            on_disk: String::new(),
            saving: None,
            dirty: false,
            unsaved: None,
            conflict: false,
            seen_scroll: [Point::default(); 2],
            following: [false; 2],
            cursor_line: None,
            diff_task: None,
            save_task: None,
            _decorations: decorations,
            _subscriptions: subscriptions,
        }
    }

    /// The name at the cursor of the side with the keyboard.
    pub(super) fn symbol_at_cursor(&self, window: &Window, cx: &App) -> Option<Symbol> {
        let editor = [&self.left, &self.right].into_iter().find(|editor| editor.read(cx).focus_handle(cx).is_focused(window))?;
        Symbol::at_cursor(editor, &self.path, cx)
    }

    pub(super) fn is_dirty(&self) -> bool {
        self.dirty
    }
}

/// The colours of the changed lines on one side.
struct Colors {
    shared: Rc<RefCell<Shared>>,
    left: bool,
}

impl LineDecorationProvider for Colors {
    fn line_decorations(&self, rows: Range<usize>, _: &App) -> Vec<LineDecoration> {
        let shared = self.shared.borrow();
        let mut out = Vec::new();
        for (ix, change) in shared.changes.iter().enumerate() {
            let (start, len) = if self.left { (change.old_start - 1, change.old_len) } else { (change.new_start - 1, change.new_len) };
            if start + len <= rows.start || start >= rows.end {
                continue;
            }
            let fill = theme::hsla(side_colour(change.kind, self.left)).opacity(if Some(ix) == shared.current { SELECTED_FILL } else { FILL });
            out.extend((start.max(rows.start)..(start + len).min(rows.end)).map(|row| LineDecoration::new(row).with_background(fill)));
        }
        out
    }
}

/// PhpStorm's colours: modified lines blue on both sides, deleted ones grey-red on the left,
/// added ones green on the right.
fn side_colour(kind: ChangeKind, left: bool) -> theme::Tone {
    match (kind, left) {
        (ChangeKind::Modified, _) => MODIFIED,
        (_, true) => DELETED,
        (_, false) => ADDED,
    }
}

/// Blank rows on one side where the other side of a change has more lines.
struct Spacers {
    shared: Rc<RefCell<Shared>>,
    left: bool,
}

impl SpacerProvider for Spacers {
    fn spacers(&self, lines: Range<usize>, _: &App) -> Vec<Spacer> {
        let shared = self.shared.borrow();
        let count = if self.left { shared.left_lines } else { shared.right_lines }.max(1);
        shared
            .changes
            .iter()
            .filter_map(|change| {
                let (start, len, other) =
                    if self.left { (change.old_start - 1, change.old_len, change.new_len) } else { (change.new_start - 1, change.new_len, change.old_len) };
                let rows = other.checked_sub(len).filter(|rows| *rows > 0)?;
                let spacer = if len > 0 {
                    Spacer::below(start + len - 1, rows)
                } else if start < count {
                    Spacer::above(start, rows)
                } else {
                    Spacer::below(count - 1, rows)
                };
                let fill = theme::hsla(side_colour(change.kind, !self.left)).opacity(SPACER_FILL);
                lines.contains(&spacer.line()).then(|| spacer.with_background(fill))
            })
            .collect()
    }
}

/// The row (counting spacers) where each change starts; the same on both sides.
fn aligned_rows(changes: &[DiffChange]) -> impl Iterator<Item = usize> + '_ {
    changes.iter().scan(0, |padded, change| {
        let row = change.old_start - 1 + *padded;
        *padded += change.new_len.saturating_sub(change.old_len);
        Some(row)
    })
}

/// The change at line `line` (0-based) on the right; for lines that were only deleted, the line
/// after them.
fn change_at(changes: &[DiffChange], line: usize) -> Option<usize> {
    changes.iter().position(|c| line + 1 >= c.new_start && line + 1 < c.new_start + c.new_len).or_else(|| {
        changes.iter().position(|c| c.new_len == 0 && c.new_start == line + 1)
    })
}

/// The byte range of `from` that differs from `to`, and what `to` has there instead.
fn changed_span<'a>(from: &str, to: &'a str) -> (Range<usize>, &'a str) {
    let mut start = from.bytes().zip(to.bytes()).take_while(|(a, b)| a == b).count();
    while !from.is_char_boundary(start) || !to.is_char_boundary(start) {
        start -= 1;
    }
    let room = from.len().min(to.len()) - start;
    let mut tail = from.bytes().rev().zip(to.bytes().rev()).take(room).take_while(|(a, b)| a == b).count();
    while !from.is_char_boundary(from.len() - tail) || !to.is_char_boundary(to.len() - tail) {
        tail -= 1;
    }
    (start..from.len() - tail, &to[start..to.len() - tail])
}

impl DiffView {
    /// Shows the editable editors (side by side, when the file is on disk and there is no
    /// error).
    pub(super) fn is_editable(&self) -> bool {
        self.edit.is_some() && self.pictures.is_none() && self.mode == DiffMode::Split && self.message.is_none()
    }

    /// Puts the versions read by `reload` into the editors (makes them the first time).
    pub(super) fn apply_loaded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(loaded) = self.pending.take() else {
            return;
        };
        if self.edit.is_none() {
            let pair = EditPair::new(self, window, cx);
            self.edit = Some(pair);
        }
        let Some(pair) = self.edit.as_mut() else {
            return;
        };
        if pair.old != loaded.old || pair.left.read(cx).value().is_empty() {
            let text = loaded.old.clone().unwrap_or_default();
            let offset = pair.left.read(cx).scroll_offset();
            pair.left.update(cx, |editor, cx| {
                editor.set_value(text, window, cx);
                editor.set_scroll_offset(offset, cx);
            });
            pair.old = loaded.old;
        }
        let shown = pair.right.read(cx).value();
        if pair.dirty {
            // Changed on disk under edits made here, unless it is what was just written.
            if loaded.new != pair.on_disk && pair.saving.as_deref() != Some(loaded.new.as_str()) && loaded.new != shown.as_ref() {
                pair.conflict = true;
            }
        } else {
            if shown.as_ref() != loaded.new {
                let (offset, position) = (pair.right.read(cx).scroll_offset(), pair.right.read(cx).cursor_position());
                let focused = pair.right.read(cx).focus_handle(cx).is_focused(window);
                let text = loaded.new.clone();
                pair.right.update(cx, |editor, cx| {
                    editor.set_value(text, window, cx);
                    if focused {
                        editor.set_cursor_position(position, window, cx);
                    }
                    editor.set_scroll_offset(offset, cx);
                });
            }
            pair.on_disk = loaded.new;
            pair.conflict = false;
        }
        self.rediff(cx);
    }

    /// The right side was edited.
    fn edited(&mut self, cx: &mut Context<Self>) {
        let Some(pair) = self.edit.as_mut() else {
            return;
        };
        let text = pair.right.read(cx).value();
        pair.dirty = text.as_ref() != pair.on_disk;
        pair.unsaved = pair.dirty.then(|| text.clone());
        pair.save_task = None;
        if pair.dirty && !pair.conflict {
            pair.save_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SAVE_DELAY).await;
                this.update(cx, |this, cx| this.save_edits(false, cx)).ok();
            }));
        }
        self.revert_error = None;
        self.rediff_text(text, cx);
    }

    /// Works out the changes between the left side and the text on the right.
    pub(super) fn rediff(&mut self, cx: &mut Context<Self>) {
        let Some(pair) = self.edit.as_ref() else {
            return;
        };
        let text = pair.right.read(cx).value();
        self.rediff_text(text, cx);
    }

    /// [`Self::rediff`] with the text on the right (`new`) read already. The patch is only made
    /// for the unified view (`set_mode` compares again when that is picked).
    fn rediff_text(&mut self, new: SharedString, cx: &mut Context<Self>) {
        let path = self.source.path.clone();
        let compare = if self.mode == DiffMode::Unified { api::diff_versions } else { api::diff_changes };
        let Some(pair) = self.edit.as_mut() else {
            return;
        };
        if pair.old.as_ref().map_or(0, |old| old.len()) + new.len() <= SYNC_DIFF_BYTES {
            pair.diff_task = None;
            let diff = compare(&path, pair.old.as_deref(), Some(&new));
            self.set_diff(diff, cx);
            return;
        }
        let old = pair.old.clone();
        pair.diff_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DIFF_DELAY).await;
            let diff = cx.background_spawn(async move { compare(&path, old.as_deref(), Some(&new)) }).await;
            this.update(cx, |this, cx| this.set_diff(diff, cx)).ok();
        }));
    }

    /// Shows `diff` (of the text on screen): colours, spacers, the strip and the counts.
    pub(super) fn set_diff(&mut self, diff: FileDiff, cx: &mut Context<Self>) {
        let kept = self.current.and_then(|ix| self.changes.get(ix)).and_then(|old| diff.changes.iter().position(|c| c == old));
        self.changes = diff.changes;
        self.added = diff.added;
        self.deleted = diff.deleted;
        self.patch = diff.patch;
        self.right_missing = false;
        self.current = kept.or_else(|| self.caret_change(cx));
        if self.mode == DiffMode::Unified {
            self.show_patch(cx);
        }
        let dirty = self.edit.as_ref().is_some_and(|pair| pair.dirty);
        if self.source.is_local() && !dirty {
            hunk_choices::prune(&self.source.abs_path(), &self.changes, cx);
        }
        self.sync_shared(cx);
        cx.notify();
    }

    /// The change the caret on the right is in.
    fn caret_change(&self, cx: &App) -> Option<usize> {
        let pair = self.edit.as_ref()?;
        change_at(&self.changes, pair.right.read(cx).cursor_position().line as usize)
    }

    /// Hands the changes to the editors' colours and spacers.
    pub(super) fn sync_shared(&mut self, cx: &mut Context<Self>) {
        let Some(pair) = self.edit.as_ref() else {
            return;
        };
        {
            let mut shared = pair.shared.borrow_mut();
            shared.changes = self.changes.clone();
            shared.current = self.current;
            shared.left_lines = pair.left.read(cx).text().lines_len();
            shared.right_lines = pair.right.read(cx).text().lines_len();
        }
        for editor in [&pair.left, &pair.right] {
            editor.update(cx, |editor, cx| editor.refresh_spacers(cx));
        }
    }

    /// An editor scrolled or its caret moved: the other side follows, the selection follows
    /// the caret.
    fn editor_moved(&mut self, left: bool, cx: &mut Context<Self>) {
        let Some(pair) = self.edit.as_mut() else {
            return;
        };
        let (moved, other, ix) = if left { (&pair.left, &pair.right, 0) } else { (&pair.right, &pair.left, 1) };
        let offset = moved.read(cx).scroll_offset();
        let mut redraw = false;
        if offset != pair.seen_scroll[ix] {
            pair.seen_scroll[ix] = offset;
            if std::mem::take(&mut pair.following[ix]) {
                // the scroll this side was told to follow, not one of its own
            } else if other.read(cx).scroll_offset() != offset {
                pair.following[1 - ix] = true;
                other.update(cx, |editor, cx| editor.set_scroll_offset(offset, cx));
            }
            redraw = true;
        }
        if !left {
            let line = pair.right.read(cx).cursor_position().line;
            if pair.cursor_line != Some(line) {
                pair.cursor_line = Some(line);
                let hit = change_at(&self.changes, line as usize);
                if hit != self.current {
                    self.current = hit;
                    self.revert_error = None;
                    self.sync_shared(cx);
                    redraw = true;
                }
            }
        }
        if redraw {
            cx.notify();
        }
    }

    /// F7 / Shift+F7 in the editable view: scrolls both sides to change `ix` and puts the caret
    /// there.
    pub(super) fn reveal_change(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pair) = self.edit.as_mut() else {
            return;
        };
        let Some(change) = self.changes.get(ix).copied() else {
            return;
        };
        let line_height = pair.right.read(cx).line_height().unwrap_or(px(18.));
        let top = aligned_rows(&self.changes).nth(ix).unwrap_or_default().saturating_sub(4);
        let line = (change.new_start - 1).min(pair.right.read(cx).text().lines_len().saturating_sub(1));
        pair.cursor_line = Some(line as u32);
        pair.right.update(cx, |editor, cx| editor.set_cursor_position(Position::new(line as u32, 0), window, cx));
        for editor in [&pair.left, &pair.right] {
            editor.update(cx, |editor, cx| {
                let x = editor.scroll_offset().x;
                editor.set_scroll_offset(point(x, -(line_height * top as f32)), cx);
            });
        }
        self.current = Some(ix);
        self.sync_shared(cx);
        cx.notify();
    }

    /// Puts change `ix` back as the left side has it, as an edit (undo brings it back).
    pub(super) fn revert_in_editor(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pair) = self.edit.as_ref() else {
            return;
        };
        let Some(change) = self.changes.get(ix).copied() else {
            return;
        };
        let old = pair.old.clone().unwrap_or_default();
        let new = pair.right.read(cx).value().to_string();
        let reverted = tandom_core::diff::reverted_text(&old, &new, &self.changes, |c| *c == change);
        let (range, text) = changed_span(&new, &reverted);
        let text = text.to_string();
        pair.right.update(cx, |editor, cx| {
            editor.set_selected_range(range, cx);
            editor.replace(text, window, cx);
        });
        pair.right.read(cx).focus_handle(cx).focus(window, cx);
        self.edited(cx);
    }

    /// Writes the right side to disk; `overwrite` also when another program changed the file.
    pub(super) fn save_edits(&mut self, overwrite: bool, cx: &mut Context<Self>) {
        let Some(pair) = self.edit.as_mut() else {
            return;
        };
        pair.save_task = None;
        if !pair.dirty || (pair.conflict && !overwrite) {
            return;
        }
        let text = pair.right.read(cx).value().to_string();
        let (path, expected) = (pair.path.clone(), pair.on_disk.clone());
        pair.saving = Some(text.clone());
        cx.spawn(async move |this, cx| {
            let written = text.clone();
            // None: changed on disk, nothing was written
            let result = cx
                .background_spawn(async move {
                    if !overwrite && api::changed_on_disk(&path, &expected) {
                        return None;
                    }
                    Some(api::save_edit(&path, &written))
                })
                .await;
            this.update(cx, |this, cx| {
                let Some(pair) = this.edit.as_mut() else {
                    return;
                };
                pair.saving = None;
                match result {
                    None => pair.conflict = true,
                    Some(Ok(())) => {
                        pair.conflict = false;
                        pair.dirty = pair.right.read(cx).value().as_ref() != text;
                        if !pair.dirty {
                            pair.unsaved = None;
                        }
                        pair.on_disk = text;
                        if this.source.is_local() && !pair.dirty {
                            hunk_choices::prune(&this.source.abs_path(), &this.changes, cx);
                        }
                        cx.emit(DiffViewEvent::Changed);
                    }
                    Some(Err(message)) => this.revert_error = Some(message.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// "Reload" after a conflict: drops the edits made here and shows the file as it is now.
    fn discard_edits(&mut self, cx: &mut Context<Self>) {
        if let Some(pair) = self.edit.as_mut() {
            pair.dirty = false;
            pair.unsaved = None;
            pair.conflict = false;
            pair.save_task = None;
        }
        self.reload(cx);
    }

    /// The line on the right the caret is on (1-based), for "Open in editor".
    pub(super) fn caret_line(&self, cx: &App) -> Option<usize> {
        self.edit.as_ref().map(|pair| pair.right.read(cx).cursor_position().line as usize + 1)
    }

    /// The edit pair has a conflict to show in the toolbar: what is there and the two ways out.
    pub(super) fn render_conflict(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.edit.as_ref().filter(|pair| pair.conflict)?;
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .ml(px(8.))
                .min_w_0()
                .child(div().min_w_0().truncate().text_color(theme::red_text()).child("Changed on disk by another program; your edits here are not saved."))
                .child(
                    ui::button("diff-overwrite", "Overwrite", ui::ButtonKind::Danger, false)
                        .h(px(22.))
                        .px(px(8.))
                        .explain("Write the text shown here over the file on disk")
                        .on_click(cx.listener(|this, _, _, cx| this.save_edits(true, cx))),
                )
                .child(
                    ui::button("diff-discard", "Reload", ui::ButtonKind::Secondary, false)
                        .h(px(22.))
                        .px(px(8.))
                        .explain("Drop the edits made here and show the file as it is on disk")
                        .on_click(cx.listener(|this, _, _, cx| this.discard_edits(cx))),
                )
                .into_any_element(),
        )
    }

    /// The two editors with the strip between them.
    pub(super) fn render_editable(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // Dragging a scroll bar only redraws this view, the editor tells nobody: pass the scroll
        // on now, or the other side follows a frame later.
        self.editor_moved(true, cx);
        self.editor_moved(false, cx);
        let Some(pair) = self.edit.as_ref() else {
            return div().flex_1().into_any_element();
        };
        if self.focus.is_focused(window) {
            pair.right.read(cx).focus_handle(cx).focus(window, cx);
        }
        let (mono, mono_size) = (cx.theme().mono_font_family.clone(), cx.theme().mono_font_size);
        let editor = |state: &Entity<EditorState>| {
            div().flex_1().min_w_0().h_full().child(
                Editor::new(state)
                    .appearance(false)
                    .bordered(false)
                    .h_full()
                    .font_family(mono.clone())
                    .font_features(FontFeatures::disable_ligatures())
                    .text_size(mono_size),
            )
        };
        let left = editor(&pair.left);
        let right = editor(&pair.right);
        let strip = self.render_strip(window, cx);
        let lane = self.render_editable_lane(cx);
        div().flex_1().min_h_0().flex().pt(px(6.)).child(left).child(strip).child(right).child(lane).into_any_element()
    }

    /// Where the changes are in the whole file, next to the right side's scroll bar.
    fn render_editable_lane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pair = self.edit.as_ref().expect("render_lane without editors");
        let right = pair.right.read(cx);
        let line_height = right.line_height().unwrap_or(px(18.));
        let rows = change_marks::change_rows(&self.changes, 0, false, None).0;
        let right = pair.right.clone();
        let view = cx.weak_entity();
        change_marks::lane("diff-marks", self.marks(rows), change_marks::editor_rows(&right), move |ix, window, cx| {
            view.update(cx, |this, cx| this.reveal_change(ix, window, cx)).ok();
        })
        .on_scroll(move |event: &ScrollEvent, _, cx| {
            let delta = event.delta.pixel_delta(line_height);
            right.update(cx, |editor, cx| editor.scroll_by_y_f64(f64::from(f32::from(delta.y)), cx));
        })
    }

    /// The strip between the editors: a band per change, with » and the commit check box.
    fn render_strip(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pair = self.edit.as_ref().expect("render_strip without editors");
        let line_height = pair.left.read(cx).line_height().unwrap_or(px(18.));
        let scroll_y = pair.left.read(cx).scroll_offset().y;
        let pick = self.source.is_local() && !pair.dirty;
        let file = self.source.abs_path();
        let all = Rc::new(self.changes.clone());
        let bands: Vec<AnyElement> = self
            .changes
            .iter()
            .zip(aligned_rows(&self.changes))
            .enumerate()
            .filter_map(|(ix, (change, row))| {
                let top = line_height * row as f32;
                let rows = change.old_len.max(change.new_len).max(1);
                // Far out of view: the strip is never higher than the window. A window more on
                // both ends, as the editors may still scroll in this frame.
                let (shown, room) = (scroll_y + top, window.viewport_size().height);
                if shown > room * 2. || shown + line_height * rows as f32 <= -room {
                    return None;
                }
                let colour = if change.kind == ChangeKind::Modified { MODIFIED } else if change.new_len == 0 { DELETED } else { ADDED };
                let selected = Some(ix) == self.current;
                let ticked = !hunk_choices::is_excluded(&file, change, cx);
                let (file, all, change) = (file.clone(), all.clone(), *change);
                Some(div()
                    .id(ElementId::NamedInteger("diff-strip-band".into(), ix as u64))
                    .absolute()
                    .top(top)
                    .left_0()
                    .right_0()
                    .h(line_height * rows as f32)
                    .bg(theme::hsla(colour).opacity(if selected { SELECTED_FILL } else { FILL }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.current = Some(ix);
                        this.revert_error = None;
                        this.sync_shared(cx);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .h(line_height)
                            .px(px(4.))
                            .child(
                                ui::clickable(ElementId::NamedInteger("diff-strip-revert".into(), ix as u64))
                                    .aria_label(format!("Revert the change at line {}", change.new_start + 1))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .size(px(16.))
                                    .rounded(px(3.))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme::raised()))
                                    .child(ui::glyph(assets::ICON_ARROW_RIGHT, px(12.), theme::text()))
                                    .explain("Revert: put this change back as on the left")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.revert_in_editor(ix, window, cx);
                                    })),
                            )
                            .when(pick, |row| {
                                row.child(
                                    div().size(px(16.)).child(
                                        hunk_box(ElementId::NamedInteger("diff-strip-hunk".into(), ix as u64), ticked).aria_label(format!("Commit the change at line {}", change.new_start + 1))
                                            .explain("Include this change in the commit")
                                            .on_click(move |_, _, cx| {
                                                cx.stop_propagation();
                                                hunk_choices::toggle(&file, change, &all, cx);
                                            }),
                                    ),
                                )
                            }),
                    )
                    .into_any_element())
            })
            .collect();
        let right = pair.right.clone();
        div()
            .id("diff-strip")
            .relative()
            .flex_none()
            .w(px(STRIP))
            .h_full()
            .overflow_hidden()
            .border_l_1()
            .border_r_1()
            .border_color(theme::border())
            .on_scroll(move |event: &ScrollEvent, _, cx| {
                let delta = event.delta.pixel_delta(line_height);
                right.update(cx, |editor, cx| editor.scroll_by_y_f64(f64::from(f32::from(delta.y)), cx));
            })
            .child(change_marks::follow(&pair.left, line_height, div().absolute().top_0().left_0().size_full().children(bands)))
    }
}

#[cfg(test)]
mod tests {
    use super::{aligned_rows, change_at, changed_span};
    use tandom_core::api::{ChangeKind, DiffChange};

    fn change(kind: ChangeKind, old_start: usize, old_len: usize, new_start: usize, new_len: usize) -> DiffChange {
        DiffChange { kind, old_start, old_len, new_start, new_len }
    }

    #[test]
    fn rows_line_up_after_padding() {
        // line 2 replaced by three lines, line 6 deleted, a line added before old line 9
        let changes = [
            change(ChangeKind::Modified, 2, 1, 2, 3),
            change(ChangeKind::Deleted, 6, 1, 8, 0),
            change(ChangeKind::Added, 9, 0, 10, 1),
        ];
        // the left side got two blank rows after old line 2
        assert_eq!(aligned_rows(&changes).collect::<Vec<_>>(), [1, 5 + 2, 8 + 2]);
    }

    #[test]
    fn caret_finds_its_change() {
        let changes = [change(ChangeKind::Modified, 2, 1, 2, 3), change(ChangeKind::Deleted, 6, 1, 8, 0)];
        assert_eq!(change_at(&changes, 0), None);
        assert_eq!(change_at(&changes, 1), Some(0));
        assert_eq!(change_at(&changes, 3), Some(0));
        assert_eq!(change_at(&changes, 4), None);
        // the line after deleted lines stands for them
        assert_eq!(change_at(&changes, 7), Some(1));
    }

    #[test]
    fn span_is_the_smallest_edit() {
        assert_eq!(changed_span("a\nb\nc\n", "a\nX\nc\n"), (2..3, "X"));
        assert_eq!(changed_span("a\nc\n", "a\nb\nc\n"), (2..2, "b\n"));
        assert_eq!(changed_span("aaa", "aa"), (2..3, ""));
        assert_eq!(changed_span("é", "è"), (0..2, "è"));
        assert_eq!(changed_span("same", "same"), (4..4, ""));
    }
}
