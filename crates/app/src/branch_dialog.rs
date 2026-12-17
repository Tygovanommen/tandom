//! "New branch…" and "Switch branch…" of the git menu. Switching lists the local branches and
//! the ones that only exist on the remote; git decides whether local changes allow the switch,
//! and its refusal is shown as it is. Nothing is discarded.

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ws_core::api::{self, BranchList};

use crate::file_tree::RepoRoot;
use crate::{theme, ui};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchMode {
    New,
    Switch,
}

pub enum BranchEvent {
    /// The branch was created or switched to; one line for the user.
    Done(String),
}

pub struct BranchDialog {
    repo: RepoRoot,
    mode: BranchMode,
    current: Option<String>,
    input: Entity<InputState>,
    /// `None` until the branches were read.
    list: Option<BranchList>,
    busy: bool,
    error: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<BranchEvent> for BranchDialog {}

impl BranchDialog {
    pub fn new(repo: RepoRoot, mode: BranchMode, current: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let placeholder = match mode {
            BranchMode::New => "feature/my-branch",
            BranchMode::Switch => "Filter branches",
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let subscriptions = vec![cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                this.error = None;
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.confirm(window, cx),
            _ => {}
        })];
        let this = BranchDialog { repo, mode, current, input, list: None, busy: false, error: None, _subscriptions: subscriptions };
        this.load(window, cx);
        this
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    fn load(&self, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.repo.dir.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { api::git_branches(&dir) }).await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(list) => {
                        if list.current.is_some() {
                            this.current = list.current.clone();
                        }
                        this.list = Some(list);
                    }
                    Err(error) => this.error = Some(error.message.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The branches the filter leaves, as (name, only on the remote).
    fn shown(&self, cx: &App) -> Vec<(String, bool)> {
        let filter = self.input.read(cx).value().trim().to_lowercase();
        let Some(list) = &self.list else {
            return Vec::new();
        };
        list.local
            .iter()
            .map(|name| (name.clone(), false))
            .chain(list.remote_only.iter().map(|name| (name.clone(), true)))
            .filter(|(name, _)| filter.is_empty() || name.to_lowercase().contains(&filter))
            .collect()
    }

    /// Enter: create the typed branch, or switch to the first branch of the filtered list.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.mode {
            BranchMode::New => {
                let name = self.input.read(cx).value().trim().to_string();
                self.run(name, window, cx);
            }
            BranchMode::Switch => {
                let first = self.shown(cx).into_iter().map(|(name, _)| name).find(|name| Some(name) != self.current.as_ref());
                if let Some(name) = first {
                    self.run(name, window, cx);
                }
            }
        }
    }

    fn run(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || name.is_empty() {
            return;
        }
        let dir = self.repo.dir.clone();
        let mode = self.mode;
        self.busy = true;
        self.error = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    match mode {
                        BranchMode::New => api::git_create_branch(&dir, &name),
                        BranchMode::Switch => api::git_switch_branch(&dir, &name),
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(summary) => cx.emit(BranchEvent::Done(summary)),
                    Err(error) => this.error = Some(error.message.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for BranchDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let mono = cx.theme().mono_font_family.clone();
        let busy = self.busy;
        let typed = !self.input.read(cx).value().trim().is_empty();
        let current = self.current.clone();

        let list = (self.mode == BranchMode::Switch).then(|| {
            let shown = self.shown(cx);
            let loading = self.list.is_none() && self.error.is_none();
            let rows = shown.into_iter().enumerate().map(|(ix, (name, remote))| {
                let is_current = current.as_deref() == Some(name.as_str());
                let hint = if is_current {
                    "current"
                } else if remote {
                    "on the remote"
                } else {
                    ""
                };
                let row = if is_current || busy {
                    ui::menu_row_disabled(ui::eid("branch-item", ix)).when(is_current, |row| row.opacity(0.8))
                } else {
                    ui::menu_row(ui::eid("branch-item", ix), false)
                };
                let switch_to = name.clone();
                row.child(div().flex_1().min_w_0().truncate().font_family(mono.clone()).text_size(theme::FONT_SMALL).child(name))
                    .child(ui::menu_hint(hint))
                    .when(!is_current && !busy, |row| {
                        row.on_click(cx.listener(move |this, _, window, cx| this.run(switch_to.clone(), window, cx)))
                    })
            });
            div()
                .id("branch-list")
                .flex()
                .flex_col()
                .max_h(px(260.))
                .p(px(4.))
                .rounded(theme::RADIUS)
                .bg(theme::input_bg())
                .border_1()
                .border_color(theme::border_input())
                .overflow_y_scroll()
                .when(loading, |list| list.child(div().px(px(8.)).py(px(5.)).text_color(theme::muted()).child("Reading branches…")))
                .children(rows)
        });

        let note = match self.mode {
            BranchMode::New => match &current {
                Some(branch) => format!("Starts at the current commit of {branch}. Your local changes come along."),
                None => "Starts at the current commit. Your local changes come along.".to_string(),
            },
            BranchMode::Switch => "If local changes are in the way git refuses; nothing is discarded.".to_string(),
        };

        let content = div()
            .flex()
            .flex_col()
            .pt(px(6.))
            .gap(px(12.))
            .child(Input::new(&self.input).id("branch-input").disabled(busy))
            .children(list)
            .child(div().text_size(theme::FONT_SMALL).text_color(theme::muted()).child(note))
            .when_some(self.error.clone(), |col, error| {
                col.child(div().id("branch-error").test_support().text_size(theme::FONT_SMALL).text_color(theme::red_text()).child(error))
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        ui::button("branch-cancel", if self.mode == BranchMode::Switch { "Close" } else { "Cancel" }, ui::ButtonKind::Secondary, busy)
                            .when(!busy, |b| b.on_click(|_, window, cx| window.close_dialog(cx))),
                    )
                    .when(self.mode == BranchMode::New, |row| {
                        let disabled = busy || !typed;
                        row.child(
                            ui::button("branch-create", if busy { "Creating…" } else { "Create branch" }, ui::ButtonKind::Primary(accent), disabled)
                                .when(!disabled, |b| b.on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx)))),
                        )
                    }),
            );
        ui::fade_in("branch-dialog", content)
    }
}
