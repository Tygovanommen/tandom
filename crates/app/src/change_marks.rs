//! What the diff and the merge window draw beside their editors: `follow` keeps the strip between
//! two editors level with the code while it scrolls, and `lane` marks where the changes are in
//! the whole file, next to the scroll bar (PhpStorm's error stripe). A click there goes to the
//! change nearest to it.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::component::input::EditorState;
use gpui_kit::*;
use tandom_core::api::DiffChange;

use crate::theme::px;

/// The width of the lane with the marks.
pub const LANE: f32 = 10.;
/// A change of one line in a long file still has to be seen and hit.
const MIN_MARK: f32 = 4.;
/// Unchanged runs shorter than this are not folded (gpui-kit's default).
const MIN_FOLDED: usize = 2;

/// One change in the lane.
pub struct Mark {
    /// The rows it takes in the view, blank rows included.
    pub rows: Range<usize>,
    pub color: Hsla,
}

/// The rows each change takes in the view, and how many rows there are. `unified` puts the old
/// lines of a change above the new ones; `context` is how many unchanged lines stay around a
/// change when the rest is folded (each fold is one row).
pub fn change_rows(changes: &[DiffChange], old_lines: usize, unified: bool, context: Option<usize>) -> (Vec<Range<usize>>, usize) {
    let unchanged = |lines: usize, ends: usize| match context {
        Some(context) if lines >= context * ends + MIN_FOLDED => context * ends + 1,
        _ => lines,
    };
    let (mut row, mut line) = (0, 0);
    let mut out = Vec::with_capacity(changes.len());
    for (ix, change) in changes.iter().enumerate() {
        let start = change.old_start.saturating_sub(1);
        row += unchanged(start.saturating_sub(line), if ix == 0 { 1 } else { 2 });
        let rows = if unified { change.old_len + change.new_len } else { change.old_len.max(change.new_len) };
        out.push(row..row + rows);
        row += rows;
        line = start + change.old_len;
    }
    (out, row + unchanged(old_lines.saturating_sub(line), 1))
}

/// Where a mark is in a lane of height `height`, for a view of `total` rows.
fn place(rows: &Range<usize>, total: f32, height: f32) -> (f32, f32) {
    let scale = height / total.max(1.);
    let size = (rows.len() as f32 * scale).max(MIN_MARK).min(height);
    ((rows.start as f32 * scale).min(height - size), size)
}

/// The mark nearest to `y`.
fn nearest(marks: &[Range<usize>], total: f32, height: f32, y: f32) -> Option<usize> {
    let distance = |rows: &Range<usize>| {
        let (top, size) = place(rows, total, height);
        (top - y).max(y - top - size).max(0.)
    };
    (0..marks.len()).min_by(|a, b| distance(&marks[*a]).total_cmp(&distance(&marks[*b])))
}

/// How many rows `editor` scrolls over and how high they are, for `lane`.
pub fn editor_rows(editor: &Entity<EditorState>) -> impl Fn(&App) -> (f32, Pixels) + 'static {
    let editor = editor.clone();
    move |cx| {
        let editor = editor.read(cx);
        let line_height = editor.line_height().unwrap_or(px(18.));
        (editor.content_height_f64() as f32 / f32::from(line_height), line_height)
    }
}

/// The lane with the marks. `content` tells how many rows the view beside it scrolls over and
/// how high they are; it is asked during layout, so the view must come before the lane among
/// the children. `pick` gets the index of the mark that was clicked.
pub fn lane(id: &'static str, marks: Vec<Mark>, content: impl Fn(&App) -> (f32, Pixels) + 'static, pick: impl Fn(usize, &mut Window, &mut App) + 'static) -> Stateful<Div> {
    // where the lane is, and the rows it stands for
    let drawn = Rc::new(Cell::new((Bounds::<Pixels>::default(), 1.)));
    let rows: Vec<Range<usize>> = marks.iter().map(|mark| mark.rows.clone()).collect();
    let clicked = drawn.clone();
    let any = !marks.is_empty();
    let lane = div().id(id).relative().flex_none().w(px(LANE)).h_full().child(
        canvas(
            move |area, _, cx| {
                let (rows, line_height) = content(cx);
                // a file that fits in the view: the marks are level with their lines
                let total = rows.max(area.size.height / line_height);
                drawn.set((area, total));
                total
            },
            move |area, total, window, _| {
                for mark in &marks {
                    let (top, size) = place(&mark.rows, total, f32::from(area.size.height));
                    let at = Bounds::new(area.origin + point(gpui_kit::px(1.), gpui_kit::px(top)), gpui_kit::size(area.size.width - gpui_kit::px(2.), gpui_kit::px(size)));
                    window.paint_quad(fill(at, mark.color));
                }
            },
        )
        .absolute()
        .size_full(),
    );
    if !any {
        return lane;
    }
    lane.cursor_pointer().on_click(move |event, window, cx| {
        let (area, total) = clicked.get();
        let y = f32::from(event.position().y - area.top());
        if let Some(ix) = nearest(&rows, total, f32::from(area.size.height), y) {
            pick(ix, window, cx);
        }
    })
}

/// `content`, whose top is the first row of `editor`, level with that row. The place is read
/// when this is laid out in the frame, not when the view renders: an editor scrolls during its
/// own layout, so earlier it still has the offset of the last frame. `editor` must therefore
/// come before this among the children. `line_height` is what `content` was made with; when the
/// editor turns out to have another one (its first layout, another font size), the view is
/// drawn once more.
pub fn follow(editor: &Entity<EditorState>, line_height: Pixels, content: impl IntoElement) -> Follow {
    Follow { editor: editor.clone(), line_height, content: content.into_any_element() }
}

pub struct Follow {
    editor: Entity<EditorState>,
    line_height: Pixels,
    content: AnyElement,
}

impl Element for Follow {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        let content = self.content.request_layout(window, cx);
        let style = Style { position: Position::Absolute, size: gpui_kit::size(relative(1.).into(), relative(1.).into()), ..Default::default() };
        (window.request_layout(style, [content], cx), ())
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) {
        let editor = self.editor.read(cx);
        let y = editor.input_bounds().top() + editor.scroll_offset().y - bounds.top();
        if editor.line_height().is_some_and(|height| height != self.line_height) {
            window.request_animation_frame();
        }
        window.with_element_offset(point(gpui_kit::px(0.), y), |window| self.content.prepaint(window, cx));
    }

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), _: &mut (), window: &mut Window, cx: &mut App) {
        self.content.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{change_rows, nearest, place};
    use tandom_core::api::{ChangeKind, DiffChange};

    /// Line 2 became three lines, line 30 went, a line was added before old line 60.
    fn changes() -> Vec<DiffChange> {
        let change = |kind, old_start, old_len, new_start, new_len| DiffChange { kind, old_start, old_len, new_start, new_len };
        vec![change(ChangeKind::Modified, 2, 1, 2, 3), change(ChangeKind::Deleted, 30, 1, 32, 0), change(ChangeKind::Added, 60, 0, 61, 1)]
    }

    #[test]
    fn rows_of_each_layout() {
        // two blank rows on the left at the first change, one at the last
        assert_eq!(change_rows(&changes(), 100, false, None), (vec![1..4, 31..32, 61..62], 103));
        // the old line stands above the three new ones
        assert_eq!(change_rows(&changes(), 100, true, None), (vec![1..5, 32..33, 62..63], 104));
        // 4 lines, the fold and 4 lines between changes; line 1 is not worth a fold
        assert_eq!(change_rows(&changes(), 100, false, Some(4)), (vec![1..4, 13..14, 23..24], 29));
    }

    #[test]
    fn marks_stay_visible_and_inside() {
        assert_eq!(place(&(500..600), 1000., 200.), (100., 20.));
        assert_eq!(place(&(999..1000), 1000., 200.), (196., 4.));
    }

    #[test]
    fn a_click_finds_the_nearest_mark() {
        let marks = [10..11, 50..60, 90..91];
        assert_eq!(nearest(&marks, 100., 100., 0.), Some(0));
        assert_eq!(nearest(&marks, 100., 100., 59.), Some(1));
        assert_eq!(nearest(&marks, 100., 100., 80.), Some(2));
        assert_eq!(nearest(&[], 100., 100., 80.), None);
    }
}
