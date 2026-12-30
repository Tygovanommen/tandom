//! The column left of a file's line numbers that says who changed each line last, and when. It is
//! laid out by us beside the editor (whose own gutter only draws bars), level with the lines, also
//! around folded code. A click on a line shows its commit in the Git log.

use std::rc::Rc;

use gpui_kit::component::input::EditorState;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::*;
use tandom_core::api::{self, LocalMoment};
use tandom_core::blame::{Blame, BlameCommit};
use tandom_core::gitlog;

use crate::theme::px;
use crate::{change_marks, theme, ui};

fn width() -> Pixels {
    px(190.)
}

fn day(at: LocalMoment) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let month = MONTHS.get((at.month as usize).wrapping_sub(1)).copied().unwrap_or_default();
    format!("{} {month} {}", at.date, at.year)
}

/// What the tooltip of a line says.
fn about(commit: &BlameCommit, at: LocalMoment) -> String {
    format!("{}\n{}, {}, {:02}:{:02} · {}", commit.summary, commit.author, day(at), at.hour, at.minute, gitlog::short(&commit.hash))
}

/// The rows to lay out: those in view and half a window more on both ends, as the editor may still
/// scroll in this frame. `scroll` is zero or less.
fn rows_near(scroll: f32, line_height: f32, view: f32, total: usize) -> std::ops::Range<usize> {
    let line_height = line_height.max(1.);
    let first = ((-scroll - view / 2.) / line_height).max(0.) as usize;
    let end = ((-scroll + view * 1.5) / line_height).max(0.).ceil() as usize;
    first.min(total)..end.min(total)
}

/// The column. It must come after `editor` among the children ([`change_marks::follow`]). `blame` is
/// `None` while it is being read. `pick` gets the hash of the commit of the line that was clicked.
pub fn column(editor: &Entity<EditorState>, blame: Option<&Blame>, window: &Window, cx: &App, pick: impl Fn(String, &mut Window, &mut App) + 'static) -> impl IntoElement {
    let state = editor.read(cx);
    let line_height = state.line_height().unwrap_or(px(18.));
    let map = state.display_map();
    let near = rows_near(state.scroll_offset().y.into(), line_height.into(), window.viewport_size().height.into(), map.display_row_count());
    let pick = Rc::new(pick);
    let rows: Vec<AnyElement> = blame
        .into_iter()
        .flat_map(|blame| near.clone().filter_map(|row| Some((row, blame.commit(map.display_row_to_buffer_line(row))?))))
        .map(|(row, commit)| {
            let at = api::local_moment(commit.time);
            let (about, hash, pick) = (SharedString::from(about(commit, at)), commit.hash.clone(), pick.clone());
            div()
                .id(ui::eid("blame-line", row))
                .absolute()
                .top(line_height * row as f32)
                .left_0()
                .right_0()
                .h(line_height)
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(10.))
                .whitespace_nowrap()
                .cursor_pointer()
                .hover(|row| row.bg(theme::hover()).text_color(theme::text()))
                .tooltip(move |window, cx| Tooltip::new(about.clone()).max_w(px(420.)).build(window, cx))
                .on_click(move |_, window, cx| pick(hash.clone(), window, cx))
                .child(div().flex_none().w(px(76.)).child(day(at)))
                .child(div().flex_1().min_w_0().truncate().child(commit.author.clone()))
                .into_any_element()
        })
        .collect();
    let scrolled = editor.clone();
    div()
        .id("blame-column")
        .relative()
        .flex_none()
        .w(width())
        .h_full()
        .overflow_hidden()
        .border_r_1()
        .border_color(theme::border())
        .text_size(theme::font_tiny())
        .text_color(theme::muted())
        .on_scroll(move |event: &ScrollEvent, _, cx| {
            let delta = event.delta.pixel_delta(line_height);
            scrolled.update(cx, |editor, cx| editor.scroll_by_y_f64(f64::from(f32::from(delta.y)), cx));
        })
        .child(change_marks::follow(editor, line_height, div().absolute().top_0().left_0().size_full().children(rows)))
        .children(blame.is_none().then(|| div().px(px(10.)).py(px(4.)).child(ui::loading_small("Reading blame…"))))
}

#[cfg(test)]
mod tests {
    use super::{about, rows_near};
    use tandom_core::api::LocalMoment;
    use tandom_core::blame::BlameCommit;

    #[test]
    fn only_rows_near_the_view_are_laid_out() {
        assert_eq!(rows_near(0., 20., 200., 1000), 0..15);
        assert_eq!(rows_near(-2000., 20., 200., 1000), 95..115);
        assert_eq!(rows_near(-2000., 20., 200., 98), 95..98);
        assert_eq!(rows_near(-9000., 20., 200., 98), 98..98);
    }

    #[test]
    fn the_tooltip_names_the_commit() {
        let commit = BlameCommit { hash: "0123456789abcdef".into(), author: "Ada".into(), time: 0, summary: "Fix login".into() };
        let at = LocalMoment { day: 0, year: 2026, month: 12, date: 7, hour: 9, minute: 5 };
        assert_eq!(about(&commit, at), "Fix login\nAda, 7 Dec 2026, 09:05 · 01234567");
    }
}
