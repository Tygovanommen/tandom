//! The merge window of a conflicted file as an editor tab, after PhpStorm's: your version on the
//! left, the result in the middle and the incoming version on the right, level with each other
//! (blank rows pad the shorter side of each change), scrolling as one.
//!
//! Changes only one side made are in the result already. A conflict keeps the lines of the
//! common ancestor in the result until you take a side with » (yours) or « (theirs); taking the
//! other side too puts its lines after the first. ✕ leaves a side out. The result is a code
//! editor: type in it as in any file, and the changes follow (`tandom_core::merge3`).
//!
//! Apply writes the result over the file and marks it resolved (`git add`); with conflicts left
//! it asks first. Accept Yours / Accept Theirs resolve the whole file as one side has it. Either
//! way the tab closes and the shell shows the Conflicts dialog again.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::component::input::{
    Editor, EditorState, InputEvent, LineDecoration, LineDecorationCollection, LineDecorationProvider, Position, RopeExt as _, Spacer,
    SpacerProvider,
};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, Merge, MergeChunk, MergeChunkKind, MergeSide, MergeTaken};

use crate::access::{self, Explained as _};
use crate::file_tree::RepoRoot;
use crate::theme::{px, Tone};
use crate::{assets, change_marks, theme, ui};

/// PhpStorm's merge colours.
const ADDED: Tone = theme::tone(0x3f8a4f, 0x4caf62);
const DELETED: Tone = theme::tone(0x8a5a57, 0xd9776f);
const MODIFIED: Tone = theme::tone(0x3d6fb4, 0x5b94e0);
const CONFLICT: Tone = theme::tone(0xb07a20, 0xe0a030);
const FILL: f32 = 0.32;
/// Chunks with nothing left to decide.
const RESOLVED_FILL: f32 = 0.14;
const SELECTED_FILL: f32 = 0.55;
const SPACER_FILL: f32 = 0.10;
/// The strips between the editors.
const STRIP: f32 = 40.;

pub enum MergeViewEvent {
    /// The file was resolved (Apply, or Accept Yours / Theirs).
    Resolved,
}

/// The three panes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pane {
    Ours,
    Result,
    Theirs,
}

impl Pane {
    fn range(self, chunk: &MergeChunk) -> &Range<usize> {
        match self {
            Pane::Ours => &chunk.ours,
            Pane::Result => &chunk.result,
            Pane::Theirs => &chunk.theirs,
        }
    }
}

/// What the editors' colours and blank rows are drawn from.
#[derive(Default)]
struct Shared {
    chunks: Vec<MergeChunk>,
    current: Option<usize>,
    /// Lines of each pane (ours, result, theirs).
    lines: [usize; 3],
}

/// The colour of chunk `chunk` in `pane`, `None` where that pane has nothing to show for it.
fn colour(chunk: &MergeChunk, pane: Pane) -> Option<Tone> {
    let shape = |range: &Range<usize>| {
        if range.is_empty() {
            DELETED
        } else if chunk.base.is_empty() {
            ADDED
        } else {
            MODIFIED
        }
    };
    match (chunk.kind, pane) {
        (MergeChunkKind::Conflict, _) => Some(CONFLICT),
        (MergeChunkKind::Edited, Pane::Result) => Some(MODIFIED),
        (MergeChunkKind::Edited, _) => None,
        (MergeChunkKind::Ours, Pane::Theirs) | (MergeChunkKind::Theirs, Pane::Ours) => None,
        (_, Pane::Result) => Some(shape(&chunk.result)),
        (_, side) => Some(shape(side.range(chunk))),
    }
}

fn fill_of(chunk: &MergeChunk, ix: usize, current: Option<usize>) -> f32 {
    if Some(ix) == current {
        SELECTED_FILL
    } else if chunk.is_resolved() {
        RESOLVED_FILL
    } else {
        FILL
    }
}

struct Colors {
    shared: Rc<RefCell<Shared>>,
    pane: Pane,
}

impl LineDecorationProvider for Colors {
    fn line_decorations(&self, rows: Range<usize>, _: &App) -> Vec<LineDecoration> {
        let shared = self.shared.borrow();
        let mut out = Vec::new();
        for (ix, chunk) in shared.chunks.iter().enumerate() {
            let range = self.pane.range(chunk);
            if range.end <= rows.start || range.start >= rows.end {
                continue;
            }
            let Some(hex) = colour(chunk, self.pane) else { continue };
            let fill = theme::hsla(hex).opacity(fill_of(chunk, ix, shared.current));
            out.extend((range.start.max(rows.start)..range.end.min(rows.end)).map(|row| LineDecoration::new(row).with_background(fill)));
        }
        out
    }
}

/// Blank rows in one pane where another pane has more lines for a chunk.
struct Spacers {
    shared: Rc<RefCell<Shared>>,
    pane: Pane,
}

impl SpacerProvider for Spacers {
    fn spacers(&self, lines: Range<usize>, _: &App) -> Vec<Spacer> {
        let shared = self.shared.borrow();
        let count = shared.lines[self.pane as usize].max(1);
        shared
            .chunks
            .iter()
            .filter_map(|chunk| {
                let range = self.pane.range(chunk);
                let rows = chunk.rows().checked_sub(range.len()).filter(|rows| *rows > 0)?;
                let spacer = if !range.is_empty() {
                    Spacer::below(range.end - 1, rows)
                } else if range.start < count {
                    Spacer::above(range.start, rows)
                } else {
                    Spacer::below(count - 1, rows)
                };
                let hex = colour(chunk, Pane::Result).unwrap_or(MODIFIED);
                lines.contains(&spacer.line()).then(|| spacer.with_background(theme::hsla(hex).opacity(SPACER_FILL)))
            })
            .collect()
    }
}

/// The three editors.
struct Editors {
    ours: Entity<EditorState>,
    result: Entity<EditorState>,
    theirs: Entity<EditorState>,
    seen_scroll: [Point<Pixels>; 3],
    cursor_line: Option<u32>,
    _decorations: [LineDecorationCollection; 3],
    _subscriptions: Vec<Subscription>,
}

impl Editors {
    fn get(&self, pane: Pane) -> &Entity<EditorState> {
        match pane {
            Pane::Ours => &self.ours,
            Pane::Result => &self.result,
            Pane::Theirs => &self.theirs,
        }
    }
}

/// What `load` read, for the editors at the next frame (they need the window).
struct Loaded {
    merge: Merge,
    result: String,
    labels: (String, String),
}

pub struct MergeView {
    repo: RepoRoot,
    /// Inside the repo, with `/`.
    path: String,
    labels: (String, String),
    merge: Option<Merge>,
    editors: Option<Editors>,
    pending: Option<Loaded>,
    shared: Rc<RefCell<Shared>>,
    /// The result text as last seen, to tell what an edit changed.
    last_result: String,
    /// The next change of the result is a side being taken (the chunks were updated already).
    applying: bool,
    current: Option<usize>,
    /// Apply was clicked with conflicts left: it asks first.
    confirm_apply: bool,
    busy: bool,
    /// Why it can not be merged here (read error, a side deleted the file), or what went wrong.
    message: Option<SharedString>,
    error: Option<SharedString>,
    focus: FocusHandle,
}

impl EventEmitter<MergeViewEvent> for MergeView {}

impl MergeView {
    pub fn new(repo: RepoRoot, path: String, cx: &mut Context<Self>) -> Self {
        let mut this = MergeView {
            repo,
            path,
            labels: ("Yours".into(), "Theirs".into()),
            merge: None,
            editors: None,
            pending: None,
            shared: Rc::new(RefCell::new(Shared::default())),
            last_result: String::new(),
            applying: false,
            current: None,
            confirm_apply: false,
            busy: false,
            message: None,
            error: None,
            focus: cx.focus_handle(),
        };
        this.load(cx);
        this
    }

    /// The editor-tab key of the merge window of `path` in `repo`.
    pub fn key(repo: &RepoRoot, path: &str) -> String {
        format!("merge:{}", repo.dir.join(path).display())
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    pub fn title(&self) -> SharedString {
        let name = self.path.rsplit('/').next().unwrap_or(&self.path);
        format!("Merge {name}").into()
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let (dir, path) = (self.repo.dir.clone(), self.path.clone());
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_spawn(async move {
                    let versions = api::git_conflict_versions(&dir, &path).map_err(|e| e.message)?;
                    let (Some(ours), Some(theirs)) = (versions.ours, versions.theirs) else {
                        return Err("One side deleted this file, so there is nothing to merge line by line. Use Accept Yours or Accept Theirs.".to_string());
                    };
                    let (merge, result) = Merge::new(versions.base.as_deref().unwrap_or(""), &ours, &theirs);
                    let labels = api::git_in_progress(&dir).map(|s| (s.ours_label, s.theirs_label)).unwrap_or_else(|| ("Yours".into(), "Theirs".into()));
                    Ok(Loaded { merge, result, labels })
                })
                .await;
            this.update(cx, |this, cx| {
                match loaded {
                    Ok(loaded) => this.pending = Some(loaded),
                    Err(message) => this.message = Some(message.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Puts what `load` read into the editors (makes them the first time).
    fn apply_loaded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(loaded) = self.pending.take() else {
            return;
        };
        if self.editors.is_none() {
            self.editors = Some(self.make_editors(window, cx));
        }
        let Some(editors) = self.editors.as_ref() else {
            return;
        };
        for (pane, text) in [(Pane::Ours, loaded.merge.ours.clone()), (Pane::Theirs, loaded.merge.theirs.clone()), (Pane::Result, loaded.result)] {
            editors.get(pane).update(cx, |editor, cx| editor.set_value(text, window, cx));
        }
        self.last_result = editors.result.read(cx).value().to_string();
        self.applying = false;
        self.labels = loaded.labels;
        self.merge = Some(loaded.merge);
        self.current = None;
        self.sync_shared(cx);
        // the first conflict in view
        if let Some(ix) = self.next_conflict(None, true) {
            self.reveal(ix, window, cx);
        }
    }

    fn make_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Editors {
        let language = api::language_for(&self.repo.dir.join(&self.path));
        let make = |readonly: bool, window: &mut Window, cx: &mut Context<Self>| {
            let editor = cx.new(|cx| EditorState::new(window, cx).language(language).line_number(true).soft_wrap(false).indent_guides(true));
            editor.update(cx, |editor, cx| {
                editor.set_scrollbar_renderer(Some(ui::editor_scrollbars()));
                // one pane would stretch past its end without the others and the strips
                editor.set_scroll_bounce(false, cx);
                editor.set_readonly(readonly, cx);
            });
            editor
        };
        let ours = make(true, window, cx);
        let result = make(false, window, cx);
        let theirs = make(true, window, cx);
        let shared = self.shared.clone();
        let decorations = [(&ours, Pane::Ours), (&result, Pane::Result), (&theirs, Pane::Theirs)].map(|(editor, pane)| {
            editor.update(cx, |editor, cx| {
                editor.set_spacer_provider(Some(Rc::new(Spacers { shared: shared.clone(), pane })), cx);
                editor.create_line_decorations_collection(Rc::new(Colors { shared: shared.clone(), pane }), cx)
            })
        });
        let subscriptions = vec![
            cx.subscribe(&result, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.result_changed(cx);
                }
            }),
            cx.observe(&ours, |this, _, cx| this.editor_moved(Pane::Ours, cx)),
            cx.observe(&result, |this, _, cx| this.editor_moved(Pane::Result, cx)),
            cx.observe(&theirs, |this, _, cx| this.editor_moved(Pane::Theirs, cx)),
        ];
        Editors { ours, result, theirs, seen_scroll: [Point::default(); 3], cursor_line: None, _decorations: decorations, _subscriptions: subscriptions }
    }

    /// The result was edited: by taking a side (the chunks know already) or by typing.
    fn result_changed(&mut self, cx: &mut Context<Self>) {
        let Some(editors) = self.editors.as_ref() else {
            return;
        };
        let text = editors.result.read(cx).value().to_string();
        if !std::mem::take(&mut self.applying) {
            if let Some(merge) = self.merge.as_mut() {
                merge.edited(&self.last_result, &text);
            }
        }
        self.last_result = text;
        self.confirm_apply = false;
        self.error = None;
        self.sync_shared(cx);
        cx.notify();
    }

    fn sync_shared(&mut self, cx: &mut Context<Self>) {
        let Some(editors) = self.editors.as_ref() else {
            return;
        };
        {
            let mut shared = self.shared.borrow_mut();
            shared.chunks = self.merge.as_ref().map(|m| m.chunks.clone()).unwrap_or_default();
            shared.current = self.current;
            for (ix, pane) in [Pane::Ours, Pane::Result, Pane::Theirs].into_iter().enumerate() {
                shared.lines[ix] = editors.get(pane).read(cx).text().lines_len();
            }
        }
        for pane in [Pane::Ours, Pane::Result, Pane::Theirs] {
            editors.get(pane).update(cx, |editor, cx| editor.refresh_spacers(cx));
        }
    }

    /// An editor scrolled or its caret moved: the others follow up and down (each keeps its own
    /// sideways scroll); the caret in the result picks the chunk.
    fn editor_moved(&mut self, pane: Pane, cx: &mut Context<Self>) {
        let Some(editors) = self.editors.as_mut() else {
            return;
        };
        let ix = pane as usize;
        let offset = editors.get(pane).read(cx).scroll_offset();
        let mut redraw = false;
        if offset.y != editors.seen_scroll[ix].y {
            editors.seen_scroll[ix] = offset;
            for other in [Pane::Ours, Pane::Result, Pane::Theirs] {
                let theirs = editors.get(other).read(cx).scroll_offset();
                if other != pane && theirs.y != offset.y {
                    editors.get(other).update(cx, |editor, cx| editor.set_scroll_offset(point(theirs.x, offset.y), cx));
                }
            }
            redraw = true;
        }
        if pane == Pane::Result {
            let line = editors.result.read(cx).cursor_position().line;
            if editors.cursor_line != Some(line) {
                editors.cursor_line = Some(line);
                let hit = self.merge.as_ref().and_then(|m| chunk_at(&m.chunks, line as usize));
                if hit != self.current {
                    self.current = hit;
                    self.sync_shared(cx);
                    redraw = true;
                }
            }
        }
        if redraw {
            cx.notify();
        }
    }

    /// The next (or previous) chunk with something to decide after `from`, wrapping around.
    fn next_conflict(&self, from: Option<usize>, forward: bool) -> Option<usize> {
        let chunks = &self.merge.as_ref()?.chunks;
        let open: Vec<usize> = chunks.iter().enumerate().filter(|(_, c)| !c.is_resolved()).map(|(ix, _)| ix).collect();
        let list = if open.is_empty() { (0..chunks.len()).collect() } else { open };
        if list.is_empty() {
            return None;
        }
        Some(match (from, forward) {
            (None, true) => list[0],
            (None, false) => *list.last()?,
            (Some(at), true) => list.iter().copied().find(|ix| *ix > at).unwrap_or(list[0]),
            (Some(at), false) => list.iter().rev().copied().find(|ix| *ix < at).unwrap_or(*list.last()?),
        })
    }

    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.next_conflict(self.current, forward) {
            self.reveal(ix, window, cx);
        }
    }

    /// Scrolls the panes to chunk `ix` and puts the caret there.
    fn reveal(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(editors), Some(merge)) = (self.editors.as_mut(), self.merge.as_ref()) else {
            return;
        };
        let Some(chunk) = merge.chunks.get(ix) else {
            return;
        };
        let line_height = editors.result.read(cx).line_height().unwrap_or(px(18.));
        let top = merge.aligned_rows().nth(ix).unwrap_or_default().saturating_sub(4);
        let line = chunk.result.start.min(editors.result.read(cx).text().lines_len().saturating_sub(1));
        editors.cursor_line = Some(line as u32);
        editors.result.update(cx, |editor, cx| editor.set_cursor_position(Position::new(line as u32, 0), window, cx));
        for pane in [Pane::Ours, Pane::Result, Pane::Theirs] {
            editors.get(pane).update(cx, |editor, cx| {
                let x = editor.scroll_offset().x;
                editor.set_scroll_offset(point(x, -(line_height * top as f32)), cx);
            });
        }
        self.current = Some(ix);
        self.sync_shared(cx);
        cx.notify();
    }

    /// » / «: takes `side`'s lines of chunk `ix` into the result, as an edit (undo works).
    fn take(&mut self, ix: usize, side: MergeSide, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(editors), Some(merge)) = (self.editors.as_ref(), self.merge.as_mut()) else {
            return;
        };
        let old = editors.result.read(cx).value().to_string();
        let new = merge.apply(&old, ix, side);
        let (range, text) = changed_span(&old, &new);
        let text = text.to_string();
        self.applying = true;
        self.current = Some(ix);
        let line = merge.chunks.get(ix).map_or(0, |c| c.result.start) as u32;
        editors.result.update(cx, |editor, cx| {
            editor.set_selected_range(range, cx);
            editor.replace(text, window, cx);
            // the caret at the start of the chunk, so the view does not jump sideways
            editor.set_cursor_position(Position::new(line, 0), window, cx);
        });
        if editors.result.read(cx).value().as_ref() == old {
            // nothing changed in the text (the side had the same lines): no change event comes
            self.applying = false;
        }
        self.confirm_apply = false;
        self.sync_shared(cx);
        cx.notify();
    }

    /// ✕: leaves `side` of chunk `ix` out.
    fn ignore(&mut self, ix: usize, side: MergeSide, cx: &mut Context<Self>) {
        if let Some(merge) = self.merge.as_mut() {
            merge.ignore(ix, side);
        }
        self.current = Some(ix);
        self.confirm_apply = false;
        self.sync_shared(cx);
        cx.notify();
    }

    /// Writes the result over the file and marks it resolved; with conflicts left, only after a
    /// second click.
    fn apply(&mut self, cx: &mut Context<Self>) {
        let Some(editors) = self.editors.as_ref() else {
            return;
        };
        if self.busy {
            return;
        }
        let left = self.merge.as_ref().map_or(0, |m| m.unresolved());
        if left > 0 && !self.confirm_apply {
            self.confirm_apply = true;
            cx.notify();
            return;
        }
        let text = editors.result.read(cx).value().to_string();
        let (dir, path) = (self.repo.dir.clone(), self.path.clone());
        self.run(cx, move || api::git_resolve_file(&dir, &path, &text));
    }

    /// Accept Yours / Accept Theirs: the whole file as one side has it.
    fn accept(&mut self, side: MergeSide, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let (dir, path) = (self.repo.dir.clone(), self.path.clone());
        self.run(cx, move || api::git_accept_side(&dir, &path, side));
    }

    fn run(&mut self, cx: &mut Context<Self>, job: impl FnOnce() -> Result<String, api::GitError> + Send + 'static) {
        self.busy = true;
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { job() }).await;
            this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(_) => cx.emit(MergeViewEvent::Resolved),
                    Err(error) => this.error = Some(error.message.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let ready = self.merge.is_some() && self.message.is_none();
        let (left, total) = self.merge.as_ref().map_or((0, 0), |m| (m.unresolved(), m.chunks.len()));
        let summary = if !ready {
            String::new()
        } else if total == 0 {
            "No differences".to_string()
        } else if left == 0 {
            format!("All conflicts resolved, {total} change{}", if total == 1 { "" } else { "s" })
        } else {
            format!("{left} conflict{} left, {total} change{}", if left == 1 { "" } else { "s" }, if total == 1 { "" } else { "s" })
        };
        let busy = self.busy;
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .h(px(38.))
            .px(px(8.))
            .border_b_1()
            .border_color(theme::border())
            .text_size(theme::font_small())
            .child(
                tool("merge-prev", assets::ICON_ARROW_UP, "Previous conflict (Shift+F7)", !ready)
                    .when(ready, |b| b.on_click(cx.listener(|this, _, window, cx| this.step(false, window, cx)))),
            )
            .child(
                tool("merge-next", assets::ICON_ARROW_DOWN, "Next conflict (F7)", !ready)
                    .when(ready, |b| b.on_click(cx.listener(|this, _, window, cx| this.step(true, window, cx)))),
            )
            // (asked to confirm, the question says how many are left)
            .when(!self.confirm_apply, |bar| {
                bar.child(div().ml(px(8.)).min_w_0().truncate().text_color(theme::text_soft()).child(access::text("merge-summary", summary)))
            })
            .when_some(self.error.clone(), |bar, error| bar.child(div().ml(px(8.)).min_w_0().truncate().text_color(theme::red_text()).child(error)))
            .child(div().flex_1())
            // while Apply asks, its two answers take the room of these
            .when(!self.confirm_apply, |bar| {
                bar.child(
                    small("merge-accept-ours", "Accept Yours", busy)
                        .explain("Resolve the whole file as your version has it")
                        .when(!busy, |b| b.on_click(cx.listener(|this, _, _, cx| this.accept(MergeSide::Ours, cx)))),
                )
                .child(
                    small("merge-accept-theirs", "Accept Theirs", busy)
                        .ml(px(6.))
                        .explain("Resolve the whole file as the incoming version has it")
                        .when(!busy, |b| b.on_click(cx.listener(|this, _, _, cx| this.accept(MergeSide::Theirs, cx)))),
                )
            })
            .when(self.confirm_apply, |bar| {
                bar.child(div().min_w_0().truncate().ml(px(8.)).mr(px(8.)).text_color(theme::red_text()).child(format!(
                    "{left} conflict{} not resolved",
                    if left == 1 { " is" } else { "s are" }
                )))
                .child(
                    ui::button("merge-apply-cancel", "Keep Merging", ui::ButtonKind::Secondary, false)
                        .h(px(24.))
                        .mr(px(6.))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.confirm_apply = false;
                            cx.notify();
                        })),
                )
            })
            .child(
                ui::button("merge-apply", if self.confirm_apply { "Apply Anyway" } else { "Apply" }, if left > 0 { ui::ButtonKind::Secondary } else { ui::ButtonKind::Primary(accent) }, !ready || busy)
                    .h(px(26.))
                    .ml(px(8.))
                    .when(ready && !busy, |b| {
                        b.explain("Write the result to the file and mark it resolved")
                            .on_click(cx.listener(|this, _, _, cx| this.apply(cx)))
                    }),
            )
    }

    /// The names of the three panes.
    fn render_labels(&self) -> impl IntoElement {
        let cell = |name: &'static str, detail: String| {
            div().flex_1().min_w_0().px(px(14.)).flex().items_baseline().gap(px(8.)).child(div().flex_none().font_weight(FontWeight::SEMIBOLD).child(name)).child(
                div().min_w_0().truncate().text_size(theme::font_small()).text_color(theme::muted()).child(detail),
            )
        };
        let after = |label: &str| label.split_once(" · ").map(|(_, rest)| rest.to_string()).unwrap_or_default();
        let gap = || div().flex_none().w(px(STRIP)).h_full().border_l_1().border_r_1().border_color(theme::border());
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(34.))
            .border_b_1()
            .border_color(theme::border())
            .child(cell("Yours", after(&self.labels.0)))
            .child(gap())
            .child(cell("Result", self.path.rsplit('/').next().unwrap_or_default().to_string()))
            .child(gap())
            .child(cell("Theirs", after(&self.labels.1)))
    }

    /// A strip between two editors: per chunk a band, with the buttons for `side` (», ✕ left of
    /// the result; «, ✕ right of it).
    fn render_strip(&self, side: MergeSide, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (Some(editors), Some(merge)) = (self.editors.as_ref(), self.merge.as_ref()) else {
            return div().flex_none().w(px(STRIP)).into_any_element();
        };
        let line_height = editors.result.read(cx).line_height().unwrap_or(px(18.));
        let scroll_y = editors.result.read(cx).scroll_offset().y;
        let left = side == MergeSide::Ours;
        let bands: Vec<AnyElement> = merge
            .chunks
            .iter()
            .zip(merge.aligned_rows())
            .enumerate()
            .filter_map(|(ix, (chunk, row))| {
                let top = line_height * row as f32;
                let rows = chunk.rows().max(1);
                // Far out of view: the strip is never higher than the window. A window more on
                // both ends, as the editors may still scroll in this frame.
                let (shown, room) = (scroll_y + top, window.viewport_size().height);
                if shown > room * 2. || shown + line_height * rows as f32 <= -room {
                    return None;
                }
                let hex = colour(chunk, Pane::Result).unwrap_or(MODIFIED);
                let open = chunk.taken(side) == MergeTaken::Open;
                let (take_icon, take_tip, ignore_tip) = if left {
                    (assets::ICON_ARROW_RIGHT, take_tip(chunk, side), "Leave your change out")
                } else {
                    (assets::ICON_ARROW_LEFT, take_tip(chunk, side), "Leave the incoming change out")
                };
                let id = |name: &str| ElementId::NamedInteger(format!("merge-{name}-{}", if left { "l" } else { "r" }).into(), ix as u64);
                let buttons = div()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .h(line_height)
                    .px(px(2.))
                    .when(!left, |row| row.flex_row_reverse())
                    .child(
                        strip_button(id("take"), take_icon, take_tip).on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.take(ix, side, window, cx);
                        })),
                    )
                    .child(
                        strip_button(id("ignore"), assets::ICON_CLOSE, ignore_tip).on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.ignore(ix, side, cx);
                        })),
                    );
                Some(div()
                    .id(id("band"))
                    .absolute()
                    .top(top)
                    .left_0()
                    .right_0()
                    .h(line_height * rows as f32)
                    .bg(theme::hsla(hex).opacity(fill_of(chunk, ix, self.current)))
                    .on_click(cx.listener(move |this, _, window, cx| this.reveal(ix, window, cx)))
                    .when(open, |band| band.child(buttons))
                    .into_any_element())
            })
            .collect();
        let result = editors.result.clone();
        div()
            .id(if left { "merge-strip-left" } else { "merge-strip-right" })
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
                result.update(cx, |editor, cx| editor.scroll_by_y_f64(f64::from(f32::from(delta.y)), cx));
            })
            // the pane left of the strip: it has its scroll of this frame already
            .child(change_marks::follow(if left { &editors.ours } else { &editors.result }, line_height, div().absolute().top_0().left_0().size_full().children(bands)))
            .into_any_element()
    }

    fn render_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if let Some(message) = self.message.clone() {
            return div().flex_1().flex().items_center().justify_center().px(px(24.)).text_color(theme::muted()).child(message).into_any_element();
        }
        // Dragging a scroll bar only redraws this view, the editor tells nobody: pass the scroll
        // on now, or the other panes follow a frame later.
        for pane in [Pane::Ours, Pane::Result, Pane::Theirs] {
            self.editor_moved(pane, cx);
        }
        let Some(editors) = self.editors.as_ref() else {
            return ui::loading_area("Reading…").into_any_element();
        };
        if self.focus.is_focused(window) {
            editors.result.read(cx).focus_handle(cx).focus(window, cx);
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
        let (ours, result, theirs) = (editor(&editors.ours), editor(&editors.result), editor(&editors.theirs));
        let left = self.render_strip(MergeSide::Ours, window, cx);
        let right = self.render_strip(MergeSide::Theirs, window, cx);
        let lane = self.render_lane(cx);
        div().flex_1().min_h_0().flex().pt(px(6.)).child(ours).child(left).child(result).child(right).child(theirs).children(lane).into_any_element()
    }

    /// Where the changes and conflicts are in the whole file, next to the last scroll bar.
    fn render_lane(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let (editors, merge) = (self.editors.as_ref()?, self.merge.as_ref()?);
        let line_height = editors.result.read(cx).line_height().unwrap_or(px(18.));
        let marks = merge
            .chunks
            .iter()
            .zip(merge.aligned_rows())
            .enumerate()
            .map(|(ix, (chunk, row))| {
                let strength = if Some(ix) == self.current { 1. } else if chunk.is_resolved() { 0.35 } else { 0.8 };
                change_marks::Mark { rows: row..row + chunk.rows(), color: theme::hsla(colour(chunk, Pane::Result).unwrap_or(MODIFIED)).opacity(strength) }
            })
            .collect();
        let result = editors.result.clone();
        let view = cx.weak_entity();
        Some(
            change_marks::lane("merge-marks", marks, change_marks::editor_rows(&result), move |ix, window, cx| {
                view.update(cx, |this, cx| this.reveal(ix, window, cx)).ok();
            })
            .on_scroll(move |event: &ScrollEvent, _, cx| {
                let delta = event.delta.pixel_delta(line_height);
                result.update(cx, |editor, cx| editor.scroll_by_y_f64(f64::from(f32::from(delta.y)), cx));
            }),
        )
    }
}

fn take_tip(chunk: &MergeChunk, side: MergeSide) -> &'static str {
    let other = match side {
        MergeSide::Ours => chunk.theirs_taken,
        MergeSide::Theirs => chunk.ours_taken,
    };
    match (side, other == MergeTaken::Applied) {
        (MergeSide::Ours, false) => "Take your change",
        (MergeSide::Ours, true) => "Add your change after the incoming one",
        (MergeSide::Theirs, false) => "Take the incoming change",
        (MergeSide::Theirs, true) => "Add the incoming change after yours",
    }
}

/// The chunk the result's line `line` (0-based) is in; for a chunk without lines, the line
/// where it sits.
fn chunk_at(chunks: &[MergeChunk], line: usize) -> Option<usize> {
    chunks.iter().position(|c| c.result.contains(&line)).or_else(|| chunks.iter().position(|c| c.result.is_empty() && c.result.start == line))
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

fn tool(id: &'static str, icon: &'static str, tip: &'static str, disabled: bool) -> ui::Press {
    ui::clickable(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(26.))
        .rounded(theme::radius())
        .when(!disabled, |b| b.cursor_pointer().hover(|s| s.bg(theme::raised())))
        .when(disabled, |b| b.opacity(0.4).unusable(true))
        .explain(tip)
        .child(ui::glyph(icon, px(15.), theme::text_soft()))
}

fn small(id: &'static str, label: &'static str, disabled: bool) -> ui::Fade {
    ui::ghost_button(id, label).h(px(26.)).px(px(10.)).when(disabled, |b| b.opacity(0.45).unusable(true))
}

fn strip_button(id: ElementId, icon: &'static str, tip: &'static str) -> impl ui::Clickable {
    ui::clickable(id)
        .flex()
        .items_center()
        .justify_center()
        .size(px(16.))
        .rounded(px(3.))
        .cursor_pointer()
        .hover(|s| s.bg(theme::raised()))
        .child(ui::glyph(icon, px(12.), theme::text()))
        .explain(tip)
}

impl Render for MergeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.apply_loaded(window, cx);
        let body = self.render_body(window, cx);
        div()
            .id("merge-view")
            .key_context("MergeView")
            .font_features(FontFeatures::disable_ligatures())
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::panel())
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "f7" {
                    this.step(!event.keystroke.modifiers.shift, window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(self.render_toolbar(cx))
            .when(self.message.is_none(), |view| view.child(self.render_labels()))
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::{chunk_at, changed_span};
    use tandom_core::api::Merge;

    #[test]
    fn caret_finds_its_chunk() {
        let (merge, _) = Merge::new("a\nb\nc\n", "a\nB\nc\n", "a\nb\nc\nd\n");
        assert_eq!(chunk_at(&merge.chunks, 0), None);
        assert_eq!(chunk_at(&merge.chunks, 1), Some(0));
        assert_eq!(chunk_at(&merge.chunks, 3), Some(1));
    }

    #[test]
    fn span_is_the_smallest_edit() {
        assert_eq!(changed_span("a\nb\nc\n", "a\nX\nc\n"), (2..3, "X"));
        assert_eq!(changed_span("same", "same"), (4..4, ""));
    }
}
