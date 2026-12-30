//! The results in the search popup and in the one with the recent files: their rows, and how they
//! are drawn. The searching itself is `tandom_core::search`.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::search::{ClassHit, FileHit, TextHit};

use crate::theme::px;
use crate::{assets, file_icons, theme, ui};

pub const FILE_LIMIT: usize = 30;
pub const CLASS_LIMIT: usize = 100;
pub const TEXT_LIMIT: usize = 200;

/// One row of the result list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchRow {
    /// "Files", "Classes", "Text".
    Header(SharedString),
    /// Index into `files`.
    File(usize),
    /// Index into `classes`.
    Class(usize),
    /// The file a group of text hits is in; index of its first hit in `text`.
    TextFile(usize),
    /// Index into `text`.
    Text(usize),
    /// "No results".
    Info(SharedString),
    /// The search is still going on.
    Searching,
}

/// Where a result leads: the file and, for text hits, the 1-based line and column.
pub type Target = (PathBuf, Option<(usize, usize)>);

#[derive(Debug, Clone, Default)]
pub struct SearchResults {
    pub files: Vec<FileHit>,
    pub classes: Vec<ClassHit>,
    /// Lines; of a symbol first its definitions, then its other usages.
    pub text: Vec<TextHit>,
    /// `text` is about a symbol.
    pub symbol: bool,
    pub rows: Vec<SearchRow>,
    /// Index into `rows` of the row that Enter opens.
    pub selected: Option<usize>,
}

impl SearchResults {
    pub fn searching() -> Self {
        SearchResults { rows: vec![SearchRow::Searching], ..Default::default() }
    }

    /// A one-line note instead of results (e.g. "Keep typing…").
    pub fn note(text: impl Into<SharedString>) -> Self {
        SearchResults { rows: vec![SearchRow::Info(text.into())], ..Default::default() }
    }

    /// Only files, without a header above them; `none` when there are none.
    pub fn of_files(files: Vec<FileHit>, none: &'static str) -> Self {
        if files.is_empty() {
            return SearchResults::note(none);
        }
        SearchResults { rows: (0..files.len()).map(SearchRow::File).collect(), selected: Some(0), files, ..Default::default() }
    }

    pub fn new(files: Vec<FileHit>, classes: Vec<ClassHit>, text: Vec<TextHit>) -> Self {
        let mut rows = Vec::new();
        if !files.is_empty() {
            rows.push(SearchRow::Header("Files".into()));
            rows.extend((0..files.len()).map(SearchRow::File));
        }
        if !classes.is_empty() {
            rows.push(SearchRow::Header("Classes".into()));
            rows.extend((0..classes.len()).map(SearchRow::Class));
        }
        if !text.is_empty() {
            rows.push(SearchRow::Header("Text".into()));
            Self::push_lines(&mut rows, &text, 0..text.len());
        }
        if rows.is_empty() {
            rows.push(SearchRow::Info("No results".into()));
        }
        let selected = rows.iter().position(Self::selectable);
        SearchResults { files, classes, text, symbol: false, rows, selected }
    }

    /// Where a name is defined and used. A line that defines it is not listed again as a usage.
    pub fn symbol(definitions: Vec<TextHit>, usages: Vec<TextHit>) -> Self {
        let mut rows = Vec::new();
        let defined = definitions.len();
        let mut text = definitions;
        let more: Vec<TextHit> = usages.into_iter().filter(|hit| !text.iter().any(|d| d.path == hit.path && d.line == hit.line)).collect();
        text.extend(more);
        for (label, range) in [("Definitions", 0..defined), ("Usages", defined..text.len())] {
            if !range.is_empty() {
                rows.push(SearchRow::Header(label.into()));
                Self::push_lines(&mut rows, &text, range);
            }
        }
        if rows.is_empty() {
            rows.push(SearchRow::Info("No results".into()));
        }
        let selected = rows.iter().position(Self::selectable);
        SearchResults { text, symbol: true, rows, selected, ..Default::default() }
    }

    /// The lines in `range` of `text`, those of one file under its name.
    fn push_lines(rows: &mut Vec<SearchRow>, text: &[TextHit], range: std::ops::Range<usize>) {
        for ix in range.clone() {
            if ix == range.start || text[ix - 1].path != text[ix].path {
                rows.push(SearchRow::TextFile(ix));
            }
            rows.push(SearchRow::Text(ix));
        }
    }

    fn selectable(row: &SearchRow) -> bool {
        matches!(row, SearchRow::File(_) | SearchRow::Class(_) | SearchRow::Text(_))
    }

    /// Moves the selection to the next (`down`) or previous row that can be opened.
    pub fn move_selection(&mut self, down: bool) {
        let Some(current) = self.selected else {
            return;
        };
        let next = if down {
            (current + 1..self.rows.len()).find(|ix| Self::selectable(&self.rows[*ix]))
        } else {
            (0..current).rev().find(|ix| Self::selectable(&self.rows[*ix]))
        };
        if let Some(next) = next {
            self.selected = Some(next);
        }
    }

    pub fn target(&self, row: usize) -> Option<Target> {
        match self.rows.get(row)? {
            SearchRow::File(ix) => self.files.get(*ix).map(|hit| (hit.path.clone(), None)),
            SearchRow::Class(ix) => self.classes.get(*ix).map(|hit| (hit.path.clone(), Some((hit.line, hit.column)))),
            SearchRow::Text(ix) => self.text.get(*ix).map(|hit| (hit.path.clone(), Some((hit.line, hit.column)))),
            SearchRow::TextFile(ix) => self.text.get(*ix).map(|hit| (hit.path.clone(), None)),
            SearchRow::Header(_) | SearchRow::Info(_) | SearchRow::Searching => None,
        }
    }
}

fn split_rel(rel: &str) -> (&str, &str) {
    match rel.rsplit_once('/') {
        Some((dir, name)) => (dir, name),
        None => ("", rel),
    }
}

/// "backend / app / Http": where a file is, for the muted text after its name.
fn location(repo: &str, dir: &str) -> String {
    if dir.is_empty() {
        repo.to_string()
    } else {
        format!("{repo} / {}", dir.replace('/', " / "))
    }
}

/// A file with its place. `matched` are character indexes into `rel` to mark (fuzzy hits).
fn file_row(path: &Path, rel: &str, repo: &str, matched: &[usize]) -> Div {
    let (dir, name) = split_rel(rel);
    let name = if name.is_empty() { path.to_string_lossy().into_owned() } else { name.to_string() };
    // The marks that fall in the file name, as byte ranges of the name.
    let name_start = rel.chars().count().saturating_sub(name.chars().count());
    let mark = HighlightStyle { color: Some(theme::text()), font_weight: Some(FontWeight::SEMIBOLD), ..Default::default() };
    let marks: Vec<_> = name
        .char_indices()
        .enumerate()
        .filter(|(ix, _)| matched.contains(&(name_start + ix)))
        .map(|(_, (at, c))| (at..at + c.len_utf8(), mark))
        .collect();
    let icon = file_icons::for_file(&name);
    div()
        .flex()
        .items_center()
        .gap(px(9.))
        .min_w_0()
        .child(ui::file_icon(icon))
        .child(div().flex_none().child(StyledText::new(SharedString::from(name)).with_highlights(marks)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(theme::font_small())
                .text_color(theme::muted())
                .child(location(repo, dir)),
        )
}

/// A class/type result: its icon, its name (with the matched characters marked) and the file it
/// lives in.
fn class_row(name: &str, rel: &str, repo: &str, matched: &[usize]) -> Div {
    let mark = HighlightStyle { color: Some(theme::text()), font_weight: Some(FontWeight::SEMIBOLD), ..Default::default() };
    let marks: Vec<_> = name
        .char_indices()
        .enumerate()
        .filter(|(ix, _)| matched.contains(ix))
        .map(|(_, (at, c))| (at..at + c.len_utf8(), mark))
        .collect();
    div()
        .flex()
        .items_center()
        .gap(px(9.))
        .min_w_0()
        .child(ui::glyph(assets::ICON_CLASS, theme::icon_size(), theme::muted()))
        .child(div().flex_none().child(StyledText::new(SharedString::from(name.to_string())).with_highlights(marks)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(theme::font_small())
                .text_color(theme::muted())
                .child(location(repo, rel)),
        )
}

impl SearchResults {
    /// How many hits each kind has, once a search ran: classes, files, text ("300+" when it
    /// stopped looking).
    pub fn counts(&self) -> [Option<String>; 4] {
        let count = |n: usize, limit: usize| (n > 0).then(|| if n >= limit { format!("{n}+") } else { n.to_string() });
        let lines = count(self.text.len(), TEXT_LIMIT);
        let (text, usages) = if self.symbol { (None, lines) } else { (lines, None) };
        [count(self.classes.len(), CLASS_LIMIT), count(self.files.len(), FILE_LIMIT), text, usages]
    }
}

/// At most this many result rows are shown before the list scrolls.
const VISIBLE_ROWS: usize = 14;

/// How high a result is.
fn row_height() -> Pixels {
    px(30.)
}

/// The rows of a popup, as high as they are up to [`VISIBLE_ROWS`]. `open` gets the index of the row
/// that was clicked.
pub fn list(
    id: &'static str,
    results: &Rc<SearchResults>,
    repo_names: &Rc<Vec<String>>,
    scroll: &UniformListScrollHandle,
    cx: &App,
    open: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> Div {
    let (results, repo_names, open) = (results.clone(), repo_names.clone(), Rc::new(open));
    let mono = cx.theme().mono_font_family.clone();
    let count = results.rows.len();
    let height = row_height() * count.clamp(1, VISIBLE_ROWS) as f32;
    let draw = move |ix: usize| {
        let row = &results.rows[ix];
        let selected = results.selected == Some(ix);
        let openable = !matches!(row, SearchRow::Header(_) | SearchRow::Info(_) | SearchRow::Searching);
        let line = ui::clickable(ui::eid("result", ix))
            .list_row(Role::ListBoxOption, said(row, &results, &repo_names), selected, false)
            .h(row_height())
            .w_full()
            .rounded(px(7.))
            .flex()
            .flex_col()
            .justify_center()
            .map(|line| {
                if selected {
                    line.bg(theme::selected_raised())
                } else if openable {
                    line.hover(|s| s.bg(theme::hover()))
                } else {
                    line
                }
            })
            .child(render_row(row, &results, &repo_names, &mono))
            .when(openable, |line| {
                let open = open.clone();
                line.cursor_pointer().on_click(move |_, window, cx| open(ix, window, cx))
            });
        div().w_full().h(row_height()).child(line)
    };
    div()
        .relative()
        .mx(px(6.))
        .mt(px(2.))
        .mb(px(8.))
        .h(height)
        .child(uniform_list(id, count, move |range, _, _| range.map(&draw).collect::<Vec<_>>()).track_scroll(scroll).size_full())
        .child(ui::scrollbar(scroll, true))
}

/// Draws one result row (without the click handling, which the panel adds).
pub fn render_row(row: &SearchRow, results: &SearchResults, repo_names: &[String], mono: &SharedString) -> Div {
    let repo = |root: usize| repo_names.get(root).map(String::as_str).unwrap_or("");
    match row {
        SearchRow::Header(label) => div()
            .flex()
            .items_center()
            .px(px(10.))
            .text_size(theme::font_tiny())
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::muted())
            .child(label.clone()),
        SearchRow::Info(label) => div().flex().items_center().px(px(10.)).text_color(theme::muted()).child(label.clone()),
        SearchRow::Searching => div().flex().items_center().px(px(10.)).child(ui::loading("Searching…")),
        SearchRow::File(ix) => match results.files.get(*ix) {
            Some(hit) => file_row(&hit.path, &hit.rel, repo(hit.root), &hit.positions).px(px(12.)),
            None => div(),
        },
        SearchRow::Class(ix) => match results.classes.get(*ix) {
            Some(hit) => class_row(&hit.name, &hit.rel, repo(hit.root), &hit.positions).px(px(12.)),
            None => div(),
        },
        SearchRow::TextFile(ix) => match results.text.get(*ix) {
            Some(hit) => file_row(&hit.path, &hit.rel, repo(hit.root), &[]).px(px(12.)),
            None => div(),
        },
        SearchRow::Text(ix) => match results.text.get(*ix) {
            Some(hit) => {
                let highlight = HighlightStyle {
                    color: Some(theme::match_text()),
                    background_color: Some(theme::match_bg()),
                    ..Default::default()
                };
                let range = hit.preview_match.clone();
                let valid = range.start < range.end
                    && range.end <= hit.preview.len()
                    && hit.preview.is_char_boundary(range.start)
                    && hit.preview.is_char_boundary(range.end);
                let preview = StyledText::new(SharedString::from(hit.preview.clone()))
                    .when(valid, |text| text.with_highlights([(range, highlight)]));
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .pl(px(24.))
                    .pr(px(12.))
                    .min_w_0()
                    .font_family(mono.clone())
                    .font_features(FontFeatures::disable_ligatures())
                    .text_size(theme::font_small())
                    .child(
                        div()
                            .w(px(30.))
                            .flex_none()
                            .flex()
                            .justify_end()
                            .text_size(theme::font_tiny())
                            .text_color(theme::muted())
                            .child(hit.line.to_string()),
                    )
                    .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_color(theme::text_soft()).child(preview))
            }
            None => div(),
        },
    }
}

/// A result in words, for a screen reader.
pub fn said(row: &SearchRow, results: &SearchResults, repo_names: &[String]) -> String {
    let place = |rel: &str, root: usize| match repo_names.get(root).filter(|_| repo_names.len() > 1) {
        Some(repo) => format!("{rel}, {repo}"),
        None => rel.to_string(),
    };
    let said = match row {
        SearchRow::Header(label) | SearchRow::Info(label) => Some(label.to_string()),
        SearchRow::Searching => Some("Searching…".to_string()),
        SearchRow::File(ix) => results.files.get(*ix).map(|hit| place(&hit.rel, hit.root)),
        SearchRow::Class(ix) => results.classes.get(*ix).map(|hit| format!("{}, {}", hit.name, place(&hit.rel, hit.root))),
        SearchRow::TextFile(ix) => results.text.get(*ix).map(|hit| place(&hit.rel, hit.root)),
        SearchRow::Text(ix) => results.text.get(*ix).map(|hit| format!("{}, line {}, {}", hit.preview, hit.line, place(&hit.rel, hit.root))),
    };
    said.unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::{said, SearchResults, SearchRow};
    use std::path::PathBuf;
    use tandom_core::search::{ClassHit, ClassKind, FileHit, TextHit};

    fn file(rel: &str) -> FileHit {
        FileHit { path: PathBuf::from("/r").join(rel), root: 0, rel: rel.into(), is_dir: false, score: 1, positions: vec![] }
    }

    fn class(rel: &str, name: &str, line: usize) -> ClassHit {
        ClassHit {
            path: PathBuf::from("/r").join(rel),
            root: 0,
            rel: rel.into(),
            name: name.into(),
            kind: ClassKind::Class,
            line,
            column: 7,
            score: 1,
            positions: vec![],
        }
    }

    fn text(rel: &str, line: usize) -> TextHit {
        TextHit {
            path: PathBuf::from("/r").join(rel),
            root: 0,
            rel: rel.into(),
            line,
            column: 3,
            preview: "x".into(),
            preview_match: 0..1,
        }
    }

    #[test]
    fn results_in_words() {
        let results = SearchResults { files: vec![file("src/a.rs")], text: vec![text("src/b.rs", 7)], ..Default::default() };
        let repos = ["api".to_string(), "web".to_string()];
        assert_eq!(said(&SearchRow::File(0), &results, &repos[..1]), "src/a.rs");
        assert_eq!(said(&SearchRow::File(0), &results, &repos), "src/a.rs, api");
        assert_eq!(said(&SearchRow::Text(0), &results, &repos), "x, line 7, src/b.rs, api");
        assert_eq!(said(&SearchRow::File(9), &results, &repos), "");
    }

    #[test]
    fn rows_group_text_hits_by_file_and_selection_skips_headers() {
        let mut results =
            SearchResults::new(vec![file("a.php")], vec![], vec![text("b.php", 2), text("b.php", 9), text("c.php", 1)]);
        assert_eq!(
            results.rows,
            vec![
                SearchRow::Header("Files".into()),
                SearchRow::File(0),
                SearchRow::Header("Text".into()),
                SearchRow::TextFile(0),
                SearchRow::Text(0),
                SearchRow::Text(1),
                SearchRow::TextFile(2),
                SearchRow::Text(2),
            ]
        );
        assert_eq!(results.selected, Some(1));
        results.move_selection(false);
        assert_eq!(results.selected, Some(1));
        results.move_selection(true);
        assert_eq!(results.selected, Some(4));
        assert_eq!(results.target(4), Some((PathBuf::from("/r/b.php"), Some((2, 3)))));
        results.move_selection(true);
        results.move_selection(true);
        assert_eq!(results.selected, Some(7));
        results.move_selection(true);
        assert_eq!(results.selected, Some(7));
        results.move_selection(false);
        assert_eq!(results.selected, Some(5));
        assert_eq!(results.target(1), Some((PathBuf::from("/r/a.php"), None)));
        assert_eq!(results.target(0), None);
    }

    #[test]
    fn classes_get_their_own_section_and_jump_to_the_definition() {
        let results = SearchResults::new(vec![file("a.php")], vec![class("app/Models/User.php", "User", 2)], vec![]);
        assert_eq!(
            results.rows,
            vec![
                SearchRow::Header("Files".into()),
                SearchRow::File(0),
                SearchRow::Header("Classes".into()),
                SearchRow::Class(0),
            ]
        );
        // The class row opens its file at the definition's line and column.
        assert_eq!(results.target(3), Some((PathBuf::from("/r/app/Models/User.php"), Some((2, 7)))));
    }

    #[test]
    fn a_symbol_lists_its_definitions_first_and_once() {
        let results = SearchResults::symbol(vec![text("b.rs", 4)], vec![text("a.rs", 1), text("b.rs", 4), text("b.rs", 9)]);
        let lines: Vec<_> = results.text.iter().map(|hit| (hit.rel.as_str(), hit.line)).collect();
        assert_eq!(lines, [("b.rs", 4), ("a.rs", 1), ("b.rs", 9)]);
        assert_eq!(results.rows[0], SearchRow::Header("Definitions".into()));
        assert_eq!(results.rows[3], SearchRow::Header("Usages".into()));
        assert_eq!(results.counts(), [None, None, None, Some("3".into())]);
    }

    #[test]
    fn no_hits_gives_one_info_row() {
        let results = SearchResults::new(vec![], vec![], vec![]);
        assert_eq!(results.rows, vec![SearchRow::Info("No results".into())]);
        assert_eq!(results.selected, None);
    }
}
