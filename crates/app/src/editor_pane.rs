//! The editor panel of one ticket: a row of tabs and one code editor per open file, so unsaved
//! edits, the cursor and undo history survive switching tabs, tickets and workspaces.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::base::motion::{transition, Transition};
use gpui_kit::component::input::{Editor, EditorState, InputEvent, Position};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ws_core::api;

use crate::file_tree::RepoRoot;
#[cfg(target_os = "macos")]
use crate::browser_panel::BrowserPanel;
use crate::{assets, file_icons, theme, ui};

/// Which tab is shown: an open file, or the in-app browser (macOS only), appended after the
/// files like a pinned tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    File(usize),
    #[cfg(target_os = "macos")]
    Browser,
}

pub enum EditorEvent {
    /// The set of tabs, the active tab or a modified mark changed.
    Changed,
    /// A file was written to disk.
    Saved,
}

/// What the status bar and title bar show about the active tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveFile {
    pub path: PathBuf,
    pub name: String,
    pub repo: String,
    /// Path inside the repo, with `/`.
    pub rel: String,
    pub language: &'static str,
    pub modified: bool,
}

struct OpenFile {
    path: PathBuf,
    name: SharedString,
    repo: SharedString,
    rel: String,
    editor: Entity<EditorState>,
    modified: bool,
    /// The text as last read from or written to disk. Saving first checks that the file still
    /// holds it, so changes another program made meanwhile are not replaced unseen.
    on_disk: String,
    /// The text is still being read from disk.
    loading: bool,
    /// Why the file could not be read.
    error: Option<SharedString>,
    /// Where to put the cursor once the text is there (0-based line and column).
    jump: Option<(u32, u32)>,
    _subscription: Subscription,
}

pub struct EditorPane {
    repos: Vec<RepoRoot>,
    tabs: Vec<OpenFile>,
    active: Option<Tab>,
    tab_scroll: ScrollHandle,
    /// Where each tab was drawn in the last frame (window coordinates), for the underline that
    /// slides to the active tab.
    tab_bounds: Rc<RefCell<Vec<Bounds<Pixels>>>>,
    /// Created the first time the browser tab is shown; kept alive while its tab stays open, so
    /// navigation history survives switching away and back.
    #[cfg(target_os = "macos")]
    browser: Option<Entity<BrowserPanel>>,
}

/// How long the active tab's underline takes to slide to another tab.
const UNDERLINE_SLIDE: Duration = Duration::from_millis(180);

impl EventEmitter<EditorEvent> for EditorPane {}

impl EditorPane {
    pub fn new(repos: Vec<RepoRoot>) -> Self {
        EditorPane {
            repos,
            tabs: Vec::new(),
            active: None,
            tab_scroll: ScrollHandle::new(),
            tab_bounds: Rc::default(),
            #[cfg(target_os = "macos")]
            browser: None,
        }
    }

    pub fn active_file(&self) -> Option<ActiveFile> {
        let Some(Tab::File(ix)) = self.active else { return None };
        let tab = self.tabs.get(ix)?;
        Some(ActiveFile {
            path: tab.path.clone(),
            name: tab.name.to_string(),
            repo: tab.repo.to_string(),
            rel: tab.rel.clone(),
            language: api::language_for(&tab.path),
            modified: tab.modified,
        })
    }

    pub fn open_paths(&self) -> Vec<PathBuf> {
        self.tabs.iter().map(|t| t.path.clone()).collect()
    }

    pub fn has_modified(&self) -> bool {
        self.tabs.iter().any(|t| t.modified)
    }

    /// Path and text of every tab with unsaved changes.
    pub fn unsaved(&self, cx: &App) -> Vec<(PathBuf, String)> {
        self.tabs.iter().filter(|t| t.modified).map(|t| (t.path.clone(), t.editor.read(cx).value().to_string())).collect()
    }

    /// Repo name and path inside it, for a file of this ticket.
    fn place(&self, path: &Path) -> (String, String) {
        for repo in &self.repos {
            if let Ok(rel) = path.strip_prefix(&repo.dir) {
                return (repo.name.clone(), rel.to_string_lossy().replace('\\', "/"));
            }
        }
        (String::new(), path.to_string_lossy().into_owned())
    }

    /// Shows `path` in a tab (opening it when needed) and, with `at`, puts the cursor on that
    /// 1-based line and column. `focus` moves keyboard focus into the editor.
    pub fn open(&mut self, path: PathBuf, at: Option<(usize, usize)>, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let jump = at.map(|(line, column)| (line.saturating_sub(1) as u32, column.saturating_sub(1) as u32));
        if let Some(ix) = self.tabs.iter().position(|t| t.path == path) {
            self.activate(ix, focus, window, cx);
            if let Some(jump) = jump {
                if self.tabs[ix].loading {
                    self.tabs[ix].jump = Some(jump);
                } else {
                    Self::jump_to(&self.tabs[ix].editor, jump, window, cx);
                }
            }
            return;
        }

        let language = api::language_for(&path);
        let editor = cx.new(|cx| {
            EditorState::new(window, cx).language(language).line_number(true).soft_wrap(false).indent_guides(true)
        });
        editor.update(cx, |editor, _| editor.set_scrollbar_renderer(Some(ui::editor_scrollbars())));
        let subscription = cx.subscribe(&editor, |this, editor, event: &InputEvent, cx| {
            if !matches!(event, InputEvent::Change) {
                return;
            }
            if let Some(tab) = this.tabs.iter_mut().find(|t| t.editor == editor) {
                if !tab.modified && !tab.loading {
                    tab.modified = true;
                    cx.emit(EditorEvent::Changed);
                    cx.notify();
                }
            }
        });
        let (repo, rel) = self.place(&path);
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| rel.clone());
        self.tabs.push(OpenFile {
            path: path.clone(),
            name: name.into(),
            repo: repo.into(),
            rel,
            editor,
            modified: false,
            on_disk: String::new(),
            loading: true,
            error: None,
            jump,
            _subscription: subscription,
        });
        let ix = self.tabs.len() - 1;
        self.activate(ix, focus, window, cx);

        cx.spawn_in(window, async move |this, cx| {
            let read_path = path.clone();
            let result = cx.background_spawn(async move { api::read_text(&read_path) }).await;
            this.update_in(cx, |this, window, cx| {
                let Some(tab) = this.tabs.iter_mut().find(|t| t.path == path) else {
                    return;
                };
                match result {
                    Ok(text) => {
                        tab.on_disk = text.clone();
                        tab.editor.update(cx, |editor, cx| editor.set_value(text, window, cx));
                        if let Some(jump) = tab.jump.take() {
                            Self::jump_to(&tab.editor, jump, window, cx);
                        }
                    }
                    Err(message) => tab.error = Some(message.into()),
                }
                tab.loading = false;
                tab.modified = false;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn jump_to(editor: &Entity<EditorState>, (line, character): (u32, u32), window: &mut Window, cx: &mut App) {
        editor.update(cx, |editor, cx| editor.set_cursor_position(Position { line, character }, window, cx));
    }

    fn activate(&mut self, ix: usize, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        self.active = Some(Tab::File(ix));
        self.tab_scroll.scroll_to_item(ix);
        if focus {
            self.tabs[ix].editor.update(cx, |editor, cx| editor.focus(window, cx));
        }
        cx.emit(EditorEvent::Changed);
        cx.notify();
    }

    /// Makes `path` the active tab if it is open (used when restoring a session).
    pub fn activate_path(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.tabs.iter().position(|t| t.path == path) {
            self.activate(ix, false, window, cx);
        }
    }

    pub fn focus_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Tab::File(ix)) = self.active {
            if let Some(tab) = self.tabs.get(ix) {
                tab.editor.update(cx, |editor, cx| editor.focus(window, cx));
            }
        }
    }

    pub fn next_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Tab::File(ix)) = self.active {
            if self.tabs.len() > 1 {
                self.activate((ix + 1) % self.tabs.len(), true, window, cx);
            }
        }
    }

    /// Writes the active tab to disk.
    pub fn save_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Tab::File(ix)) = self.active {
            self.save(ix, false, false, window, cx);
        }
    }

    /// Writes a tab to disk. When another program changed the file since it was read or saved
    /// here, nothing is written and the user is asked; `overwrite` is their yes.
    fn save(&mut self, ix: usize, close_after: bool, overwrite: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(ix) else {
            return;
        };
        if tab.loading || tab.error.is_some() {
            return;
        }
        let path = tab.path.clone();
        let text = tab.editor.read(cx).value().to_string();
        let expected = tab.on_disk.clone();
        cx.spawn_in(window, async move |this, cx| {
            let write_path = path.clone();
            let written = text.clone();
            // None: the file was changed on disk and nothing was written.
            let result = cx
                .background_spawn(async move {
                    if !overwrite && api::changed_on_disk(&write_path, &expected) {
                        return None;
                    }
                    Some(api::write_text(&write_path, &text))
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    None => this.ask_overwrite(&path, close_after, window, cx),
                    Some(Ok(())) => {
                        if let Some(ix) = this.tabs.iter().position(|t| t.path == path) {
                            // Typed while the file was being written: that is not on disk yet.
                            let still_modified = this.tabs[ix].editor.read(cx).value().as_ref() != written.as_str();
                            this.tabs[ix].modified = still_modified;
                            this.tabs[ix].on_disk = written;
                            if close_after && !still_modified {
                                this.remove(ix, window, cx);
                            }
                        }
                        cx.emit(EditorEvent::Saved);
                        cx.emit(EditorEvent::Changed);
                    }
                    Some(Err(message)) => window.push_notification(Notification::error(message), cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The file of a tab was changed by another program (Claude, git, an IDE) and the tab has
    /// its own text: saving is the user's decision.
    fn ask_overwrite(&mut self, path: &Path, close_after: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.iter().find(|t| t.path == path) else {
            return;
        };
        let name = tab.name.clone();
        let path = path.to_path_buf();
        let pane = cx.entity();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let (pane, path) = (pane.clone(), path.clone());
            dialog.title("File changed on disk").w(px(460.)).overlay_closable(false).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(16.))
                    .child(div().text_color(theme::text_soft()).child(format!(
                        "{name} was changed by another program after it was opened here. Nothing was saved. \
                         Overwriting replaces those changes with the text in this tab."
                    )))
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                ui::button("save-conflict-cancel", "Cancel", ui::ButtonKind::Secondary, false)
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                            .child(ui::button("save-conflict-overwrite", "Overwrite", ui::ButtonKind::Danger, false).on_click(
                                move |_, window, cx| {
                                    window.close_dialog(cx);
                                    pane.update(cx, |pane, cx| {
                                        if let Some(ix) = pane.tabs.iter().position(|t| t.path == path) {
                                            pane.save(ix, close_after, true, window, cx);
                                        }
                                    });
                                },
                            )),
                    ),
            )
        });
    }

    pub fn close_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.active {
            Some(Tab::File(ix)) => self.close(ix, window, cx),
            #[cfg(target_os = "macos")]
            Some(Tab::Browser) => self.close_browser_tab(window, cx),
            None => {}
        }
    }

    /// Closes a tab; asks first when it has unsaved changes.
    fn close(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(ix) else {
            return;
        };
        if !tab.modified {
            self.remove(ix, window, cx);
            return;
        }
        let name = tab.name.clone();
        let path = tab.path.clone();
        let pane = cx.entity();
        let accent = theme::active_accent(cx).color();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let find = {
                let path = path.clone();
                move |pane: &EditorPane| pane.tabs.iter().position(|t| t.path == path)
            };
            let (discard_pane, save_pane) = (pane.clone(), pane.clone());
            let (discard_find, save_find) = (find.clone(), find);
            dialog.title("Unsaved changes").w(px(420.)).overlay_closable(false).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(16.))
                    .child(div().text_color(theme::text_soft()).child(format!("{name} has changes that are not saved.")))
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                ui::button("close-cancel", "Cancel", ui::ButtonKind::Secondary, false)
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                            .child(ui::button("close-discard", "Discard changes", ui::ButtonKind::Danger, false).on_click(
                                move |_, window, cx| {
                                    window.close_dialog(cx);
                                    discard_pane.update(cx, |pane, cx| {
                                        if let Some(ix) = discard_find(pane) {
                                            pane.remove(ix, window, cx);
                                        }
                                    });
                                },
                            ))
                            .child(ui::button("close-save", "Save and close", ui::ButtonKind::Primary(accent), false).on_click(
                                move |_, window, cx| {
                                    window.close_dialog(cx);
                                    save_pane.update(cx, |pane, cx| {
                                        if let Some(ix) = save_find(pane) {
                                            pane.save(ix, true, false, window, cx);
                                        }
                                    });
                                },
                            )),
                    ),
            )
        });
    }

    fn remove(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        self.tabs.remove(ix);
        self.active = match self.active {
            Some(Tab::File(_)) if self.tabs.is_empty() => None,
            Some(Tab::File(active)) if active > ix => Some(Tab::File(active - 1)),
            Some(Tab::File(active)) => Some(Tab::File(active.min(self.tabs.len() - 1))),
            other => other,
        };
        if let Some(Tab::File(active)) = self.active {
            self.tabs[active].editor.update(cx, |editor, cx| editor.focus(window, cx));
        }
        cx.emit(EditorEvent::Changed);
        cx.notify();
    }

    /// Shows the browser tab, creating it (and its `WKWebView`) the first time.
    #[cfg(target_os = "macos")]
    pub fn show_browser_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.browser.is_none() {
            self.browser = Some(cx.new(|cx| BrowserPanel::new(window, cx)));
        }
        self.active = Some(Tab::Browser);
        cx.emit(EditorEvent::Changed);
        cx.notify();
    }

    /// Whether the browser tab is currently in the tab row.
    #[cfg(target_os = "macos")]
    pub fn browser_tab_open(&self) -> bool {
        self.browser.is_some()
    }

    /// Closes the browser tab, dropping its webview and navigation history.
    #[cfg(target_os = "macos")]
    fn close_browser_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.browser = None;
        if self.active == Some(Tab::Browser) {
            self.active = if self.tabs.is_empty() { None } else { Some(Tab::File(self.tabs.len() - 1)) };
            if let Some(Tab::File(active)) = self.active {
                self.tabs[active].editor.update(cx, |editor, cx| editor.focus(window, cx));
            }
        }
        cx.emit(EditorEvent::Changed);
        cx.notify();
    }

    /// Reads the open files that have no unsaved edits again and shows the new text when it
    /// changed on disk (after Claude edited files, or another program did).
    pub fn reload_unmodified(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let clean: Vec<(PathBuf, SharedString)> = self
            .tabs
            .iter()
            .filter(|t| !t.modified && !t.loading && t.error.is_none())
            .map(|t| (t.path.clone(), t.editor.read(cx).value()))
            .collect();
        if clean.is_empty() {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let changed = cx
                .background_spawn(async move {
                    clean
                        .into_iter()
                        .filter_map(|(path, shown)| {
                            let on_disk = api::read_text(&path).ok()?;
                            (on_disk != shown.as_ref()).then_some((path, on_disk))
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                for (path, text) in changed {
                    let Some(tab) = this.tabs.iter_mut().find(|t| t.path == path) else {
                        continue;
                    };
                    // Edited while the file was being read: the user's text wins.
                    if tab.modified {
                        continue;
                    }
                    let editor = tab.editor.clone();
                    let position = editor.read(cx).cursor_position();
                    let focused = editor.read(cx).focus_handle(cx).is_focused(window);
                    tab.loading = true; // set_value must not count as an edit
                    tab.on_disk = text.clone();
                    editor.update(cx, |editor, cx| {
                        editor.set_value(text, window, cx);
                        if focused {
                            editor.set_cursor_position(position, window, cx);
                        }
                    });
                    if let Some(tab) = this.tabs.iter_mut().find(|t| t.path == path) {
                        tab.loading = false;
                        tab.modified = false;
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ----- rendering -----------------------------------------------------------------------

    fn render_tabs(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        // The underline is one element that slides between the tabs. It needs to know where
        // the tabs are, which is only known after a frame was laid out: until then (and for a
        // tab that was just opened) the active tab draws a fixed underline itself.
        let count = self.tabs.len();
        let slide = {
            let bounds = self.tab_bounds.borrow();
            let active_file = match self.active {
                Some(Tab::File(ix)) => Some(ix),
                _ => None,
            };
            match (active_file.and_then(|ix| bounds.get(ix)), bounds.first()) {
                (Some(tab), Some(first)) if bounds.len() == count => {
                    let strip = self.tab_scroll.bounds();
                    Some((px(6.) + (tab.left() - first.left()) + px(2.), tab.size.width - px(4.), tab.bottom() - strip.top() - px(2.)))
                }
                _ => None,
            }
        };
        let underline = slide.map(|(left, width, top)| {
            let policy = || Transition::new(UNDERLINE_SLIDE);
            let left = transition("editor-tab-underline-left", left, policy(), window, cx);
            let width = transition("editor-tab-underline-width", width, policy(), window, cx);
            div().absolute().left(left).top(top).w(width).h(px(2.)).rounded(px(1.)).bg(accent)
        });
        let has_slide = underline.is_some();
        let tabs = self.tabs.iter().enumerate().map(|(ix, tab)| {
            let active = self.active == Some(Tab::File(ix));
            if active { ui::fade(ui::eid("editor-tab", ix), theme::raised(), theme::raised()) } else { ui::fade_row(ui::eid("editor-tab", ix), theme::hover()) }
                .group("editor-tab")
                .relative()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .h(theme::TAB_HEIGHT)
                .pl(px(10.))
                .pr(px(6.))
                .rounded(theme::RADIUS)
                .whitespace_nowrap()
                .cursor_pointer()
                .text_color(if active { theme::text() } else { theme::text_soft() })
                .child(ui::file_icon(file_icons::for_file(&tab.name)))
                .child(tab.name.clone())
                .when(!tab.repo.is_empty(), |el| {
                    el.child(div().text_size(theme::FONT_TINY).text_color(theme::muted()).child(tab.repo.clone()))
                })
                .child(
                    // One 16 px slot: the modified dot, replaced by the close button on hover.
                    ui::clickable(ui::eid("close-tab", ix))
                        .relative()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(16.))
                        .rounded(px(4.))
                        .hover(|s| s.bg(theme::border_input()))
                        .when(tab.modified, |slot| {
                            slot.child(
                                div()
                                    .absolute()
                                    .size(px(7.))
                                    .rounded_full()
                                    .bg(theme::amber_text())
                                    .group_hover("editor-tab", |s| s.invisible()),
                            )
                        })
                        .child(
                            ui::glyph(assets::ICON_CLOSE, px(10.), theme::muted())
                                .when(!active || tab.modified, |x| x.invisible())
                                .group_hover("editor-tab", |s| s.visible()),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.close(ix, window, cx);
                        })),
                )
                .when(active && !has_slide, |el| {
                    el.child(div().absolute().left(px(2.)).right(px(2.)).bottom_0().h(px(2.)).rounded(px(1.)).bg(accent))
                })
                .on_click(cx.listener(move |this, _, window, cx| this.activate(ix, true, window, cx)))
        });

        #[cfg(target_os = "macos")]
        let browser_tab = self.browser.is_some().then(|| {
            let active = self.active == Some(Tab::Browser);
            ui::clickable("editor-tab-browser")
                .group("editor-tab")
                .relative()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .h(theme::TAB_HEIGHT)
                .pl(px(10.))
                .pr(px(6.))
                .rounded(theme::RADIUS)
                .whitespace_nowrap()
                .cursor_pointer()
                .map(|el| {
                    if active {
                        el.bg(theme::raised()).text_color(theme::text())
                    } else {
                        el.text_color(theme::text_soft()).hover(|s| s.bg(theme::hover()))
                    }
                })
                .child(ui::glyph(assets::ICON_GLOBE, theme::ICON_SIZE, theme::muted()))
                .child("Browser")
                .child(
                    ui::clickable("close-browser-tab")
                        .relative()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(16.))
                        .rounded(px(4.))
                        .hover(|s| s.bg(theme::border_input()))
                        .child(
                            ui::glyph(assets::ICON_CLOSE, px(10.), theme::muted())
                                .when(!active, |x| x.invisible())
                                .group_hover("editor-tab", |s| s.visible()),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            cx.stop_propagation();
                            this.close_browser_tab(window, cx);
                        })),
                )
                .when(active, |el| {
                    el.child(div().absolute().left(px(2.)).right(px(2.)).bottom_0().h(px(2.)).rounded(px(1.)).bg(accent))
                })
                .on_click(cx.listener(|this, _, window, cx| this.show_browser_tab(window, cx)))
        });

        let row = div()
            .on_children_prepainted({
                let store = self.tab_bounds.clone();
                let pane = cx.entity_id();
                move |mut bounds, _, cx| {
                    // The tabs come first; the underline itself is the last child.
                    bounds.truncate(count);
                    if *store.borrow() != bounds {
                        *store.borrow_mut() = bounds;
                        cx.notify(pane);
                    }
                }
            })
            .id("editor-tabs")
            .relative()
            .flex()
            .items_center()
            .gap(px(2.))
            .size_full()
            .px(px(6.))
            .overflow_x_scroll()
            .track_scroll(&self.tab_scroll)
            .children(tabs);
        // After the file tabs, so the bounds stored above (the first `count` children) stay
        // those of the files; the sliding underline is the last child.
        #[cfg(target_os = "macos")]
        let row = row.children(browser_tab);
        let row = row.children(underline);

        div().h(theme::TAB_BAR_HEIGHT).flex_none().border_b_1().border_color(theme::border()).child(row)
    }
}

impl Render for EditorPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let message = |text: SharedString| {
            div().flex_1().flex().items_center().justify_center().px(px(24.)).text_color(theme::muted()).child(text)
        };
        let empty = || {
            message("Open a file from the Files panel, or search with ".to_string().into())
                .child(div().ml(px(4.)).text_color(theme::text_soft()).child(ui::shortcut("P")))
                .into_any_element()
        };
        let file = match self.active {
            Some(Tab::File(ix)) => self.tabs.get(ix),
            _ => None,
        };
        let body = match file {
            None => empty(),
            Some(tab) => match &tab.error {
                Some(error) => message(error.clone()).into_any_element(),
                None => div()
                    .flex_1()
                    .min_h_0()
                    .pt(px(6.))
                    .child(
                        Editor::new(&tab.editor)
                            .appearance(false)
                            .bordered(false)
                            .h_full()
                            .font_family(cx.theme().mono_font_family.clone())
                            .font_features(FontFeatures::disable_ligatures())
                            .text_size(cx.theme().mono_font_size),
                    )
                    .into_any_element(),
            },
        };
        #[cfg(target_os = "macos")]
        let body = match &self.browser {
            Some(browser) if self.active == Some(Tab::Browser) => {
                div().flex_1().min_h_0().child(browser.clone()).into_any_element()
            }
            _ => body,
        };

        #[cfg(target_os = "macos")]
        let show_tabs = !self.tabs.is_empty() || self.browser.is_some();
        #[cfg(not(target_os = "macos"))]
        let show_tabs = !self.tabs.is_empty();

        div().size_full().flex().flex_col().when(show_tabs, |pane| pane.child(self.render_tabs(window, cx))).child(body)
    }
}
