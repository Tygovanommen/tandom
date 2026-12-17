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
use crate::{assets, file_icons, theme, ui};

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
    active: Option<usize>,
    tab_scroll: ScrollHandle,
    /// Where each tab was drawn in the last frame (window coordinates), for the underline that
    /// slides to the active tab.
    tab_bounds: Rc<RefCell<Vec<Bounds<Pixels>>>>,
}

/// How long the active tab's underline takes to slide to another tab.
const UNDERLINE_SLIDE: Duration = Duration::from_millis(180);

impl EventEmitter<EditorEvent> for EditorPane {}

impl EditorPane {
    pub fn new(repos: Vec<RepoRoot>) -> Self {
        EditorPane { repos, tabs: Vec::new(), active: None, tab_scroll: ScrollHandle::new(), tab_bounds: Rc::default() }
    }

    pub fn active_file(&self) -> Option<ActiveFile> {
        let tab = self.tabs.get(self.active?)?;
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
        self.active = Some(ix);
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
        if let Some(tab) = self.active.and_then(|ix| self.tabs.get(ix)) {
            tab.editor.update(cx, |editor, cx| editor.focus(window, cx));
        }
    }

    pub fn next_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.active {
            if self.tabs.len() > 1 {
                self.activate((ix + 1) % self.tabs.len(), true, window, cx);
            }
        }
    }

    /// Writes the active tab to disk.
    pub fn save_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.active {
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
        if let Some(ix) = self.active {
            self.close(ix, window, cx);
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
            _ if self.tabs.is_empty() => None,
            Some(active) if active > ix => Some(active - 1),
            Some(active) => Some(active.min(self.tabs.len() - 1)),
            None => None,
        };
        if let Some(active) = self.active {
            self.tabs[active].editor.update(cx, |editor, cx| editor.focus(window, cx));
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
            match (self.active.and_then(|ix| bounds.get(ix)), bounds.first()) {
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
            let active = self.active == Some(ix);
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
        div()
            .h(theme::TAB_BAR_HEIGHT)
            .flex_none()
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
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
                    .children(tabs)
                    .children(underline),
            )
    }
}

impl Render for EditorPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let message = |text: SharedString| {
            div().flex_1().flex().items_center().justify_center().px(px(24.)).text_color(theme::muted()).child(text)
        };
        let body = match self.active.and_then(|ix| self.tabs.get(ix)) {
            None => message("Open a file from the Files panel, or search with ".to_string().into())
                .child(div().ml(px(4.)).text_color(theme::text_soft()).child(ui::shortcut("P")))
                .into_any_element(),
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
        div().size_full().flex().flex_col().when(!self.tabs.is_empty(), |pane| pane.child(self.render_tabs(window, cx))).child(body)
    }
}
