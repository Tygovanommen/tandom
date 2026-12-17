//! The Commit dialog of one repo: the changed files with a check box each (all ticked), a
//! message, and "Commit" / "Commit and push". Exactly the ticked files are committed, as they
//! are on disk (`ws_core::gitops::commit`).

use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ws_core::api::{self, FileChange};

use crate::file_tree::RepoRoot;
use crate::shell::change_word;
use crate::{file_icons, theme, ui};

pub enum CommitEvent {
    /// The commit was made. `summary` is one line for the user; `push` when "Commit and push"
    /// was chosen.
    Done { summary: String, push: bool },
}

pub struct CommitDialog {
    repo: RepoRoot,
    branch: String,
    files: Vec<(FileChange, bool)>,
    message: Entity<TextareaState>,
    /// Open editor tabs of this repo with unsaved changes.
    unsaved: usize,
    busy: bool,
    error: Option<SharedString>,
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<CommitEvent> for CommitDialog {}

impl CommitDialog {
    pub fn new(repo: RepoRoot, branch: String, files: Vec<FileChange>, unsaved: usize, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let message = cx.new(|cx| TextareaState::new(window, cx).placeholder("Commit message").auto_grow(3, 8));
        let subscriptions = vec![cx.subscribe(&message, |this: &mut Self, _, event: &InputEvent, cx| {
            // Typing clears an old error and enables the buttons.
            if matches!(event, InputEvent::Change) {
                this.error = None;
                cx.notify();
            }
        })];
        CommitDialog {
            repo,
            branch,
            files: files.into_iter().map(|file| (file, true)).collect(),
            message,
            unsaved,
            busy: false,
            error: None,
            scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    pub fn focus_message(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.message.update(cx, |message, cx| message.focus(window, cx));
    }

    fn ticked(&self) -> Vec<String> {
        self.files.iter().filter(|(_, ticked)| *ticked).map(|(file, _)| file.path.clone()).collect()
    }

    fn commit(&mut self, push: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let paths = self.ticked();
        let message = self.message.read(cx).value().to_string();
        let dir = self.repo.dir.clone();
        self.busy = true;
        self.error = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { api::git_commit(&dir, &paths, &message) }).await;
            this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(summary) => cx.emit(CommitEvent::Done { summary, push }),
                    Err(error) => this.error = Some(error.message.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for CommitDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let mono = cx.theme().mono_font_family.clone();
        let busy = self.busy;
        let ticked = self.files.iter().filter(|(_, t)| *t).count();
        let total = self.files.len();
        let has_message = !self.message.read(cx).value().trim().is_empty();
        let disabled = busy || ticked == 0 || !has_message;

        let rows = self.files.iter().enumerate().map(|(ix, (file, on))| {
            let (word, colour) = change_word(&file.kind);
            let name = file.path.trim_end_matches('/').rsplit('/').next().unwrap_or_default().to_string();
            let icon = if file.path.ends_with('/') {
                ui::glyph(file_icons::for_folder(false), theme::ICON_SIZE, theme::muted()).into_any_element()
            } else {
                ui::file_icon(file_icons::for_file(&name)).into_any_element()
            };
            ui::checkbox(
                ui::eid("commit-file", ix),
                *on,
                accent,
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.))
                    .child(icon)
                    .child(div().flex_1().min_w_0().truncate().child(file.path.clone()))
                    .child(div().flex_none().text_size(theme::FONT_SMALL).text_color(colour).child(word)),
            )
            .h(theme::TREE_ROW_HEIGHT)
            .px(px(8.))
            .rounded(theme::RADIUS_ROW)
            .hover(|s| s.bg(theme::hover()))
            .when(!busy, |row| {
                row.on_click(cx.listener(move |this, _, _, cx| {
                    if let Some((_, ticked)) = this.files.get_mut(ix) {
                        *ticked = !*ticked;
                    }
                    this.error = None;
                    cx.notify();
                }))
            })
        });
        let all = ticked == total;

        let content = div()
            .flex()
            .flex_col()
            .pt(px(6.))
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_size(theme::FONT_SMALL)
                    .text_color(theme::muted())
                    .child(div().flex_none().child("Branch"))
                    .child(div().flex_1().min_w_0().truncate().font_family(mono).text_color(theme::text_soft()).child(self.branch.clone()))
                    .child(div().flex_none().child(format!("{ticked} of {total} files")))
                    .child(
                        ui::small_button("commit-toggle-all", if all { "Untick all" } else { "Tick all" }).when(!busy, |b| {
                            b.on_click(cx.listener(move |this, _, _, cx| {
                                for (_, ticked) in &mut this.files {
                                    *ticked = !all;
                                }
                                cx.notify();
                            }))
                        }),
                    ),
            )
            .child(
                div()
                    .relative()
                    .rounded(theme::RADIUS)
                    .bg(theme::input_bg())
                    .border_1()
                    .border_color(theme::border_input())
                    .child(
                        div()
                            .id("commit-files")
                            .flex()
                            .flex_col()
                            .max_h(px(220.))
                            .p(px(4.))
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .children(rows),
                    )
                    .child(ui::scrollbar(&self.scroll, true)),
            )
            .child(Textarea::new(&self.message).disabled(busy))
            .when(self.unsaved > 0, |col| {
                col.child(div().text_size(theme::FONT_SMALL).text_color(theme::amber_text()).child(format!(
                    "{} open file(s) of this repo have unsaved changes. The commit takes the files as they are on disk.",
                    self.unsaved
                )))
            })
            .when_some(self.error.clone(), |col, error| {
                col.child(div().id("commit-error").test_support().text_size(theme::FONT_SMALL).text_color(theme::red_text()).child(error))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(theme::FONT_SMALL)
                            .text_color(theme::muted())
                            .child(if busy { "Committing…" } else { "Files that are not ticked stay as they are." }),
                    )
                    .child(
                        ui::button("commit-cancel", "Cancel", ui::ButtonKind::Secondary, busy)
                            .when(!busy, |b| b.on_click(|_, window, cx| window.close_dialog(cx))),
                    )
                    .child(
                        ui::button("commit-push", "Commit and push", ui::ButtonKind::Secondary, disabled)
                            .when(!disabled, |b| b.on_click(cx.listener(|this, _, window, cx| this.commit(true, window, cx)))),
                    )
                    .child(
                        ui::button("commit-confirm", "Commit", ui::ButtonKind::Primary(accent), disabled)
                            .when(!disabled, |b| b.on_click(cx.listener(|this, _, window, cx| this.commit(false, window, cx)))),
                    ),
            );
        ui::fade_in("commit-dialog", content)
    }
}
