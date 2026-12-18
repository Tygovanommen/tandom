//! A diff of one file as an editor tab, as in PhpStorm: the old version (HEAD, or a branch) on
//! the left and the new one (the file on disk, or HEAD) on the right, side by side or unified.
//! Added lines are green, deleted ones grey-red, modified ones blue; a toolbar steps through the
//! changes (also F7 / Shift+F7), rolls the file back, opens it in the editor and switches the
//! layout. The drawing (virtualised rows, line numbers, syntax colours, word-level changes,
//! scrolling both sides as one) is gpui-kit's `Diff` component; the versions and the change
//! blocks come from `tandom_core` (`api::git_file_diff`).
//!
//! A diff of local changes has a check box in the gutter at each change, as PhpStorm's commit
//! diff: an unticked change stays out of the next commit (`hunk_choices.rs`). A click on a line
//! selects its change (F7 steps through them); "Revert change" puts the selected one back as in
//! HEAD, and a double click on a line opens the file in the editor at that line. The text
//! itself is edited in the editor: gpui-kit's diff component only shows.

use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::component::diff::{
    Diff, DiffChangeIndicator, DiffDecoration, DiffFile, DiffGutterMarker, DiffHunkSeparator, DiffLineRange, DiffLinePosition, DiffMode, DiffSide,
    DiffState,
};
use gpui_kit::component::scroll::ScrollbarMode;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, ChangeKind, DiffChange, Version};

use crate::theme::px;
use crate::file_tree::RepoRoot;
use crate::{assets, hunk_choices, theme, ui};

/// PhpStorm's dark diff colours, laid over the code as translucent fills.
const ADDED: u32 = 0x3f8a4f;
const DELETED: u32 = 0x8a5a57;
const MODIFIED: u32 = 0x3d6fb4;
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
}

pub struct DiffView {
    source: DiffSource,
    state: Entity<DiffState>,
    /// The patch on screen, to skip reloads that changed nothing.
    patch: String,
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
    /// Why "Revert change" did not work.
    revert_error: Option<SharedString>,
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
            revert_error: None,
            _choices: cx.observe_global::<hunk_choices::HunkChoices>(|_, cx| cx.notify()),
        };
        this.reload(cx);
        this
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

    /// Reads both versions again (after a save, a rollback, a pull).
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let source = self.source.clone();
        self.spin.start();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    api::git_file_diff_renamed(&source.repo.dir, source.old_path(), &source.path, &source.left, &source.right)
                })
                .await;
            this.update(cx, |this, cx| {
                this.loading = false;
                this.spin.stop(cx, |this| &mut this.spin);
                match result {
                    Err(error) => {
                        this.message = Some(error.message.into());
                        this.patch.clear();
                        this.changes.clear();
                    }
                    Ok(diff) if diff.patch.is_empty() => {
                        this.message = Some("No differences: both versions are the same.".into());
                        this.patch.clear();
                        this.changes.clear();
                        this.added = 0;
                        this.deleted = 0;
                    }
                    Ok(diff) => {
                        if diff.patch != this.patch || this.message.is_some() {
                            match DiffFile::parse(&diff.patch) {
                                Ok(files) => {
                                    let language = api::language_for(&this.source.abs_path());
                                    let files: Vec<DiffFile> = files.into_iter().map(|f| f.with_language(language)).collect();
                                    this.file_path = files.first().map(|f| f.path().clone()).unwrap_or_default();
                                    this.state.update(cx, |state, cx| state.set_files(files, cx));
                                    this.message = None;
                                }
                                Err(error) => this.message = Some(format!("Could not show this diff: {error}").into()),
                            }
                            this.patch = diff.patch;
                        }
                        this.right_missing = this.patch.contains("\n+++ /dev/null\n");
                        if this.source.is_local() {
                            hunk_choices::prune(&this.source.abs_path(), &diff.changes, cx);
                        }
                        // the selection stays on a change that is still there
                        let kept = this.current.and_then(|ix| this.changes.get(ix)).and_then(|old| diff.changes.iter().position(|c| c == old));
                        this.current = kept;
                        this.changes = diff.changes;
                        this.added = diff.added;
                        this.deleted = diff.deleted;
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn set_mode(&mut self, mode: DiffMode, cx: &mut Context<Self>) {
        self.mode = mode;
        self.state.update(cx, |state, cx| state.set_mode(mode, cx));
        cx.notify();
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

    /// Puts the selected change back as HEAD has it.
    fn revert_current(&mut self, cx: &mut Context<Self>) {
        let Some(change) = self.current.and_then(|ix| self.changes.get(ix)).copied() else {
            return;
        };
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
        let fill = |hex: u32| theme::hsla(hex).opacity(FILL);
        let range = |side: DiffSide, start: usize, len: usize| DiffLineRange::new(path.clone(), side, start, start + len - 1);
        let unified = self.mode == DiffMode::Unified;
        let mut out = Vec::new();
        for (ix, change) in self.changes.iter().enumerate() {
            // the selected change a little stronger
            let fill = |hex: u32| if Some(ix) == self.current { theme::hsla(hex).opacity(0.55) } else { fill(hex) };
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

    /// Whether the changes get check boxes: local changes of a file that is still there, with
    /// more than one change (one change is the whole file, ticked in the Commit view).
    fn pick_changes(&self) -> bool {
        self.source.is_local() && !self.right_missing && self.changes.len() > 1 && self.message.is_none()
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
        let summary = if self.loading {
            "Reading…".to_string()
        } else if self.message.is_some() {
            String::new()
        } else if let Some(ix) = self.current.filter(|ix| *ix < count) {
            format!("Change {} of {count} · +{} −{}", ix + 1, self.added, self.deleted)
        } else if left_out > 0 {
            format!("{} of {count} changes ticked for the commit · +{} −{}", count - left_out, self.added, self.deleted)
        } else {
            format!("{} · +{} −{}", if count == 1 { "1 change".to_string() } else { format!("{count} changes") }, self.added, self.deleted)
        };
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
            .child(tool("diff-split", assets::ICON_SPLIT, "Side-by-side viewer", split, false).on_click(cx.listener(|this, _, _, cx| this.set_mode(DiffMode::Split, cx))))
            .child(
                tool("diff-unified", assets::ICON_UNIFIED, "Unified viewer", !split, false)
                    .on_click(cx.listener(|this, _, _, cx| this.set_mode(DiffMode::Unified, cx))),
            )
            .child(
                tool("diff-fold", assets::ICON_FOLD, "Collapse unchanged fragments", self.folded, false)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_fold(cx))),
            )
            .child(div().w(px(1.)).h(px(16.)).mx(px(6.)).bg(theme::border_input()))
            .when(local, |bar| {
                bar.child(tool("diff-rollback", assets::ICON_ROLLBACK, "Rollback…", false, false).on_click(cx.listener(|this, _, _, cx| {
                    cx.emit(DiffViewEvent::Rollback(this.source.clone()));
                })))
            })
            .when(exists_on_disk, |bar| {
                bar.child(tool("diff-open", assets::ICON_EXTERNAL, "Open in editor", false, false).on_click(cx.listener(|this, _, _, cx| {
                    let line = this.current.and_then(|ix| this.changes.get(ix)).map(|c| c.new_start.max(1));
                    cx.emit(DiffViewEvent::OpenFile(this.source.abs_path(), line));
                })))
            })
            .child(
                tool_with("diff-reload", self.spin.icon("diff-reload-spin", tool_glyph(assets::ICON_RELOAD, false), cx), "Refresh", false, false)
                    .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
            )
            .child(div().ml(px(8.)).flex_none().text_color(theme::muted()).child(summary))
            .when(local && exists_on_disk && self.current.is_some(), |bar| {
                bar.child(
                    div().ml(px(8.)).child(
                        ui::button("diff-revert-change", "Revert change", ui::ButtonKind::Secondary, false)
                            .h(px(22.))
                            .px(px(8.))
                            .tooltip(|window, cx| Tooltip::new("Put the selected change back as in the last commit").build(window, cx))
                            .on_click(cx.listener(|this, _, _, cx| this.revert_current(cx))),
                    ),
                )
            })
            .when_some(self.revert_error.clone(), |bar, error| bar.child(div().ml(px(8.)).min_w_0().truncate().text_color(theme::red_text()).child(error)))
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
fn hunk_box(id: ElementId, ticked: bool, accent: Hsla) -> impl ui::Clickable {
    ui::clickable(id)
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
                        b.bg(accent).border_color(accent).child(ui::glyph(assets::ICON_CHECK, px(10.), theme::on_accent()))
                    } else {
                        b.bg(theme::input_bg()).border_color(theme::border_popover())
                    }
                }),
        )
}

/// A square toolbar button with a tooltip; `on` draws it pressed.
fn tool(id: &'static str, icon: &'static str, tip: &'static str, on: bool, disabled: bool) -> impl ui::Clickable {
    tool_with(id, tool_glyph(icon, on).into_any_element(), tip, on, disabled)
}

fn tool_glyph(icon: &'static str, on: bool) -> Svg {
    ui::glyph(icon, px(15.), if on { theme::text() } else { theme::text_soft() })
}

fn tool_with(id: &'static str, icon: AnyElement, tip: &'static str, on: bool, disabled: bool) -> impl ui::Clickable {
    ui::clickable(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(26.))
        .rounded(theme::radius())
        .when(on, |b| b.bg(theme::raised()))
        .when(!disabled, |b| b.cursor_pointer().hover(|s| s.bg(theme::raised())))
        .when(disabled, |b| b.opacity(0.4))
        .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
        .child(icon)
}

impl Render for DiffView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match &self.message {
            Some(message) => div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .px(px(24.))
                .text_color(theme::muted())
                .child(message.clone())
                .into_any_element(),
            None if self.loading => div().flex_1().into_any_element(),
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
                    let accent = theme::active_accent(cx).color();
                    diff = diff.gutter_markers(self.gutter_markers()).render_gutter_marker(move |marker, _, cx| {
                        let ix = match marker.id() {
                            ElementId::NamedInteger(_, ix) => *ix as usize,
                            _ => 0,
                        };
                        let change = changes.get(ix).copied();
                        let ticked = change.is_some_and(|change| !hunk_choices::is_excluded(&file, &change, cx));
                        let file = file.clone();
                        hunk_box(marker.id().clone(), ticked, accent)
                            .tooltip(|window, cx| Tooltip::new("Include this change in the commit").build(window, cx))
                            .on_click(move |_, _, cx| {
                                if let Some(change) = change {
                                    hunk_choices::toggle(&file, change, cx);
                                }
                            })
                    });
                }
                div().flex_1().min_h_0().child(diff.size_full()).into_any_element()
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
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "f7" {
                    this.step(!event.keystroke.modifiers.shift, window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(self.render_toolbar(cx))
            .when(self.message.is_none(), |view| view.child(self.render_sides()))
            .child(body)
    }
}
