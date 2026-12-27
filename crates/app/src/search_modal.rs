//! The search popup: a centered dialog (as the app's other modals) with a search field, the
//! All · Classes · Files · Text filter tabs, and the results below. The searching itself is
//! `tandom_core::search`; the rows are drawn by `search_view`. The shell opens it
//! ([`crate::shell::Shell::focus_search`]) and opens the chosen file.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::input::{Escape, IndentInline, Input, InputEvent, InputState, MoveDown, MoveUp, OutdentInline};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::search;

use crate::access;
use crate::search_view::{self, SearchResults, SearchRow, CLASS_LIMIT, FILE_LIMIT, TEXT_LIMIT};
use crate::symbols::Symbol;
use crate::theme::px;
use crate::{assets, theme, ui};

/// How long typing must pause before a search starts.
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(140);

/// At most this many result rows are shown before the list scrolls.
const VISIBLE_ROWS: usize = 14;

/// How high a result is.
fn row_height() -> Pixels {
    px(30.)
}

/// Which kind of result the popup looks for, chosen with the tabs (or Tab / Shift-Tab).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchFilter {
    All,
    Classes,
    Files,
    Text,
    /// Where exactly this name is defined and used.
    Usages,
}

impl SearchFilter {
    const ALL: [SearchFilter; 5] =
        [SearchFilter::All, SearchFilter::Classes, SearchFilter::Files, SearchFilter::Text, SearchFilter::Usages];

    fn label(self) -> &'static str {
        match self {
            SearchFilter::All => "All",
            SearchFilter::Classes => "Classes",
            SearchFilter::Files => "Files",
            SearchFilter::Text => "Text",
            SearchFilter::Usages => "Usages",
        }
    }

    fn wants_files(self) -> bool {
        matches!(self, SearchFilter::All | SearchFilter::Files)
    }

    fn wants_classes(self) -> bool {
        matches!(self, SearchFilter::All | SearchFilter::Classes)
    }

    fn wants_text(self) -> bool {
        matches!(self, SearchFilter::All | SearchFilter::Text)
    }

    /// Whether this filter only reads file contents (so one letter is not worth a search yet).
    fn reads_files_only(self) -> bool {
        matches!(self, SearchFilter::Classes | SearchFilter::Text | SearchFilter::Usages)
    }
}

pub enum SearchModalEvent {
    /// Open this file in the editor; with a 1-based line and column to jump to.
    Open { path: PathBuf, at: Option<(usize, usize)> },
    /// Close the popup (Escape).
    Close,
}

pub struct SearchModal {
    /// The repo roots the search runs over.
    roots: Vec<PathBuf>,
    /// Their names, for the muted location after each file name.
    repo_names: Rc<Vec<String>>,
    search_input: Entity<InputState>,
    /// Which results the popup is scoped to.
    filter: SearchFilter,
    /// The file the name of [`Self::show_usages`] stands in: its language says what a definition
    /// looks like. Without one only usages are listed.
    symbol_from: Option<PathBuf>,
    /// `Some` while the field holds a query.
    results: Option<Rc<SearchResults>>,
    results_scroll: UniformListScrollHandle,
    search_generation: usize,
    search_cancel: Arc<AtomicBool>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SearchModalEvent> for SearchModal {}

impl SearchModal {
    pub fn new(roots: Vec<PathBuf>, repo_names: Vec<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("Search files, classes and text"));
        let subscriptions = vec![cx.subscribe_in(&search_input, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => this.query_changed(cx),
            InputEvent::PressEnter { .. } => this.open_selected(window, cx),
            _ => {}
        })];
        SearchModal {
            roots,
            repo_names: Rc::new(repo_names),
            search_input,
            filter: SearchFilter::All,
            symbol_from: None,
            results: None,
            results_scroll: UniformListScrollHandle::new(),
            search_generation: 0,
            search_cancel: Arc::new(AtomicBool::new(false)),
            _subscriptions: subscriptions,
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
    }

    /// Lists where `symbol` is defined and used.
    pub fn show_usages(&mut self, symbol: &Symbol, window: &mut Window, cx: &mut Context<Self>) {
        self.filter = SearchFilter::Usages;
        self.symbol_from = Some(symbol.path.clone());
        let name = symbol.name.clone();
        self.search_input.update(cx, |input, cx| input.set_value(name, window, cx));
        self.query_changed(cx);
    }

    fn query_changed(&mut self, cx: &mut Context<Self>) {
        let query = self.search_input.read(cx).value().to_string();
        // Whatever is still running is for an older query.
        self.search_cancel.store(true, Ordering::Relaxed);
        self.search_cancel = Arc::new(AtomicBool::new(false));
        self.search_generation += 1;
        if query.trim().is_empty() {
            self.results = None;
            cx.notify();
            return;
        }
        // Reading every file for one letter is wasteful; the Classes and Text filters wait for a
        // second one, and on their own they have nothing else to show meanwhile.
        let filter = self.filter;
        let short = query.trim().chars().count() < 2;
        if short && filter.reads_files_only() {
            self.results = Some(Rc::new(SearchResults::note("Keep typing…")));
            cx.notify();
            return;
        }
        if self.results.is_none() {
            self.results = Some(Rc::new(SearchResults::searching()));
        }
        cx.notify();

        let (want_files, want_classes, want_text) =
            (filter.wants_files(), filter.wants_classes() && !short, filter.wants_text() && !short);
        let generation = self.search_generation;
        let cancel = self.search_cancel.clone();
        let roots = self.roots.clone();
        let usages = (filter == SearchFilter::Usages).then(|| self.symbol_from.clone());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_DEBOUNCE).await;
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let flag = cancel.clone();
            let results = cx
                .background_spawn(async move {
                    if let Some(from) = usages {
                        let name = query.trim();
                        let definitions = from.map(|from| search::find_definitions(&roots, name, &from, &flag)).unwrap_or_default();
                        return SearchResults::symbol(definitions, search::find_usages(&roots, name, TEXT_LIMIT, &flag));
                    }
                    let files = if want_files { search::find_files_cancellable(&roots, &query, FILE_LIMIT, &flag) } else { Vec::new() };
                    let classes = if want_classes { search::find_classes_cancellable(&roots, &query, CLASS_LIMIT, &flag) } else { Vec::new() };
                    let text = if want_text { search::find_text_cancellable(&roots, &query, TEXT_LIMIT, &flag) } else { Vec::new() };
                    SearchResults::new(files, classes, text)
                })
                .await;
            this.update(cx, |this, cx| {
                // A newer query was typed while this one ran: drop the stale results.
                if this.search_generation != generation {
                    return;
                }
                this.results = Some(Rc::new(results));
                this.results_scroll.scroll_to_item(0, ScrollStrategy::Top);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Switches the scope and runs the query again, keeping the cursor in the field.
    fn set_filter(&mut self, filter: SearchFilter, window: &mut Window, cx: &mut Context<Self>) {
        self.search_input.update(cx, |input, cx| input.focus(window, cx));
        if self.filter == filter {
            return;
        }
        self.filter = filter;
        self.query_changed(cx);
        cx.notify();
    }

    /// Tab / Shift-Tab: move to the next or previous filter.
    fn cycle_filter(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let n = SearchFilter::ALL.len();
        let ix = SearchFilter::ALL.iter().position(|f| *f == self.filter).unwrap_or(0);
        let next = if forward { (ix + 1) % n } else { (ix + n - 1) % n };
        self.set_filter(SearchFilter::ALL[next], window, cx);
    }

    fn move_selection(&mut self, down: bool, cx: &mut Context<Self>) {
        let Some(results) = &mut self.results else {
            return;
        };
        let results = Rc::make_mut(results);
        results.move_selection(down);
        if let Some(ix) = results.selected {
            self.results_scroll.scroll_to_item(ix, ScrollStrategy::Center);
        }
        cx.notify();
    }

    fn open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.results.as_ref().and_then(|r| r.selected) else {
            return;
        };
        self.open_result(row, window, cx);
    }

    fn open_result(&mut self, row: usize, _window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, at)) = self.results.as_ref().and_then(|r| r.target(row)) else {
            return;
        };
        if let Some(results) = &mut self.results {
            Rc::make_mut(results).selected = Some(row);
        }
        cx.emit(SearchModalEvent::Open { path, at });
        cx.notify();
    }

    /// The All · Classes · Files · Text tabs, in the style of the Files panel's switch.
    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let counts = self.results.as_ref().map(|results| results.counts()).unwrap_or_default();
        let place = match self.repo_names.len() {
            1 => self.repo_names[0].clone(),
            2 => "Both repos".to_string(),
            n => format!("{n} repos"),
        };
        let tabs = SearchFilter::ALL.iter().fold(div().flex().items_center().gap(px(4.)).pl(px(12.)).pr(px(18.)).pt(px(8.)).pb(px(4.)), |row, &filter| {
            let active = self.filter == filter;
            let count = match filter {
                SearchFilter::All => None,
                SearchFilter::Classes => counts[0].clone(),
                SearchFilter::Files => counts[1].clone(),
                SearchFilter::Text => counts[2].clone(),
                SearchFilter::Usages => counts[3].clone(),
            };
            row.child(
                ui::clickable(ui::eid("search-filter", filter as usize))
                    .tab(filter.label(), active)
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(26.))
                    .px(px(12.))
                    .rounded(theme::radius())
                    .cursor_pointer()
                    .text_size(theme::font_small())
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if active { theme::text() } else { theme::text_soft() })
                    .when(active, |t| t.bg(theme::border_input()))
                    .when(!active, |t| t.hover(|s| s.bg(theme::hover())))
                    .child(filter.label())
                    .children(count.map(|count| div().font_weight(FontWeight::NORMAL).text_color(theme::muted()).child(count)))
                    .on_click(cx.listener(move |this, _, window, cx| this.set_filter(filter, window, cx))),
            )
        });
        tabs.child(div().flex_1()).child(div().text_size(theme::font_small()).text_color(theme::muted()).child(place))
    }

    fn render_results(&self, results: &Rc<SearchResults>, cx: &mut Context<Self>) -> impl IntoElement {
        let results = results.clone();
        let repo_names = self.repo_names.clone();
        let mono = cx.theme().mono_font_family.clone();
        let view = cx.entity();
        let count = results.rows.len();
        let height = row_height() * count.clamp(1, VISIBLE_ROWS) as f32;
        div()
            .relative()
            .mx(px(6.))
            .mt(px(2.))
            .mb(px(8.))
            .h(height)
            .child(
                uniform_list("search-results", count, move |range, _window, _cx| {
                    range
                        .map(|ix| {
                            let row = &results.rows[ix];
                            let selected = results.selected == Some(ix);
                            let openable = !matches!(row, SearchRow::Header(_) | SearchRow::Info(_) | SearchRow::Searching);
                            let view = view.clone();
                            let line = ui::clickable(ui::eid("result", ix))
                                .list_row(Role::ListBoxOption, search_view::said(row, &results, &repo_names), selected, false)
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
                                .child(search_view::render_row(row, &results, &repo_names, &mono))
                                .when(openable, |line| {
                                    line.cursor_pointer().on_click(move |_, window, cx| {
                                        view.update(cx, |this, cx| this.open_result(ix, window, cx));
                                    })
                                });
                            div().w_full().h(row_height()).child(line)
                        })
                        .collect::<Vec<_>>()
                })
                .track_scroll(&self.results_scroll)
                .size_full(),
            )
            .child(ui::scrollbar(&self.results_scroll, true))
    }
}

impl Render for SearchModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("search-modal")
            .flex()
            .flex_col()
            // The dialog host does not sit under the shell, so set the app's font size, colour and
            // family here (as the shell's root and `ui::popup_surface` do) — otherwise the popup
            // ignores the Appearance zoom / font-size settings and renders at the library default.
            .text_color(theme::text())
            .font_family(cx.theme().font_family.clone())
            .text_size(theme::font_size())
            .line_height(px(18.))
            // Up, Down and Escape belong to the result list while the field has focus.
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                if this.results.is_some() {
                    this.move_selection(false, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                if this.results.is_some() {
                    this.move_selection(true, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|_, _: &Escape, _, cx| {
                cx.emit(SearchModalEvent::Close);
                cx.stop_propagation();
            }))
            // Tab / Shift-Tab step through the filter tabs instead of indenting the field.
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                this.cycle_filter(true, window, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &OutdentInline, window, cx| {
                this.cycle_filter(false, window, cx);
                cx.stop_propagation();
            }))
            .child(
                div()
                    .id("search-box")
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .h(px(52.))
                    .px(px(18.))
                    .border_b_1()
                    .border_color(theme::border())
                    .child(ui::glyph(assets::ICON_SEARCH, px(16.), theme::muted()))
                    .child(div().flex_1().min_w_0().child(
                        Input::new(&self.search_input).px_0().text_size(px(16.)).id("search").aria_label("Search").appearance(false).bordered(false).focus_bordered(false),
                    ))
                    .child(div().flex_none().text_size(theme::font_tiny()).text_color(theme::muted()).child("esc")),
            )
            .child(self.render_tabs(cx))
            .children(self.results.as_ref().map(|results| {
                let row = results.selected.or((!results.rows.is_empty()).then_some(0)).and_then(|ix| results.rows.get(ix));
                access::announce("search-said", row.map(|row| search_view::said(row, results, &self.repo_names)).unwrap_or_default())
            }))
            .when_some(self.results.clone(), |panel, results| panel.child(self.render_results(&results, cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(18.))
                    .h(px(34.))
                    .px(px(18.))
                    .border_t_1()
                    .border_color(theme::border())
                    .text_size(theme::font_small())
                    .text_color(theme::muted())
                    .child("↑ ↓ to choose")
                    .child("↩ to open")
                    .child("⇥ for the next tab"),
            )
    }
}
