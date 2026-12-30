//! The popup with the files looked at last in this worktree, over all its repos (PhpStorm's Recent
//! Files): the last one first, without the file that is on screen, so its key and Enter go back and
//! forth between two files. Typing filters. The shell opens it
//! ([`crate::shell::Shell::show_recent_files`]) and opens the chosen file.

use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::component::input::{Escape, Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;
use tandom_core::search::{self, FileHit};

use crate::file_tree::RepoRoot;
use crate::search_view::{self, SearchResults};
use crate::theme::px;
use crate::{access, assets, theme, ui};

pub enum RecentFilesEvent {
    Open(PathBuf),
    Close,
}

pub struct RecentFilesPopup {
    files: Vec<FileHit>,
    repo_names: Rc<Vec<String>>,
    input: Entity<InputState>,
    results: Rc<SearchResults>,
    scroll: UniformListScrollHandle,
    _subscription: Subscription,
}

impl EventEmitter<RecentFilesEvent> for RecentFilesPopup {}

/// The files with the repo they are in. One outside the repos (a file of a folder that was taken
/// out of the workspace) is left out.
fn placed(files: Vec<PathBuf>, repos: &[RepoRoot]) -> Vec<FileHit> {
    let place = |path: PathBuf| {
        let roots = repos.iter().enumerate().filter(|(_, repo)| path.starts_with(&repo.dir));
        // the deepest, as a repo can sit inside the folder of another
        let (root, repo) = roots.max_by_key(|(_, repo)| repo.dir.components().count())?;
        let rel = path.strip_prefix(&repo.dir).ok()?.to_string_lossy().replace('\\', "/");
        Some(FileHit { path, root, rel, is_dir: false, score: 0, positions: Vec::new() })
    };
    files.into_iter().filter_map(place).collect()
}

impl RecentFilesPopup {
    pub fn new(files: Vec<PathBuf>, repos: &[RepoRoot], window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Recent files"));
        let subscription = cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => this.filter(cx),
            InputEvent::PressEnter { .. } => {
                if let Some(ix) = this.results.selected {
                    this.open(ix, cx);
                }
            }
            _ => {}
        });
        let files = placed(files, repos);
        RecentFilesPopup {
            results: Rc::new(SearchResults::of_files(files.clone(), "No other files were open yet")),
            files,
            repo_names: Rc::new(repos.iter().map(|repo| repo.name.clone()).collect()),
            input,
            scroll: UniformListScrollHandle::new(),
            _subscription: subscription,
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    fn filter(&mut self, cx: &mut Context<Self>) {
        let query = self.input.read(cx).value().to_string();
        self.results = Rc::new(SearchResults::of_files(search::filter_files(&self.files, &query), "No recent file has this name"));
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn open(&mut self, row: usize, cx: &mut Context<Self>) {
        if let Some((path, _)) = self.results.target(row) {
            cx.emit(RecentFilesEvent::Open(path));
        }
    }

    fn move_selection(&mut self, down: bool, cx: &mut Context<Self>) {
        let results = Rc::make_mut(&mut self.results);
        results.move_selection(down);
        if let Some(ix) = results.selected {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Center);
        }
        cx.notify();
    }

    /// Its key again while it is open: the next file, and after the last one the first.
    pub fn next(&mut self, cx: &mut Context<Self>) {
        if self.results.selected.is_some_and(|ix| ix + 1 == self.results.rows.len()) {
            Rc::make_mut(&mut self.results).selected = Some(0);
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
            cx.notify();
        } else {
            self.move_selection(true, cx);
        }
    }
}

impl Render for RecentFilesPopup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let said = self.results.selected.and_then(|ix| self.results.rows.get(ix)).map(|row| search_view::said(row, &self.results, &self.repo_names));
        div()
            .id("recent-files")
            .flex()
            .flex_col()
            // the dialog host does not sit under the shell, see `search_modal.rs`
            .text_color(theme::text())
            .font_family(cx.theme().font_family.clone())
            .text_size(theme::font_size())
            .line_height(px(18.))
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                this.move_selection(false, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                this.move_selection(true, cx);
                cx.stop_propagation();
            }))
            .capture_action(cx.listener(|_, _: &Escape, _, cx| {
                cx.emit(RecentFilesEvent::Close);
                cx.stop_propagation();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .h(px(52.))
                    .px(px(18.))
                    .border_b_1()
                    .border_color(theme::border())
                    .child(ui::glyph(assets::ICON_SEARCH, px(16.), theme::muted()))
                    .child(div().flex_1().min_w_0().child(
                        Input::new(&self.input).px_0().text_size(px(16.)).id("recent-files-filter").aria_label("Recent files").appearance(false).bordered(false).focus_bordered(false),
                    ))
                    .child(div().flex_none().text_size(theme::font_tiny()).text_color(theme::muted()).child("esc")),
            )
            .child(access::announce("recent-files-said", said.unwrap_or_default()))
            .child(
                search_view::list("recent-files-list", &self.results, &self.repo_names, &self.scroll, cx, move |ix, _, cx| {
                    view.update(cx, |this, cx| this.open(ix, cx));
                })
                .mt(px(8.)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::placed;
    use crate::file_tree::RepoRoot;

    #[test]
    fn files_are_placed_in_the_deepest_repo() {
        let repo = |name: &str, dir: &str| RepoRoot { name: name.into(), dir: dir.into() };
        let repos = [repo("all", "/w"), repo("api", "/w/api")];
        let files = placed(vec!["/w/api/src/a.rs".into(), "/w/b.md".into(), "/gone/c.md".into()], &repos);
        let places: Vec<_> = files.iter().map(|file| (file.root, file.rel.as_str())).collect();
        assert_eq!(places, [(1, "src/a.rs"), (0, "b.md")]);
    }
}
