//! The New workspace dialog: a name, and the repos it starts with. Each repo is a git URL to
//! clone or a folder with a clone that is already on disk (moved into the workspace). Names
//! are filled in from the URL or folder until the user types their own.

use std::path::PathBuf;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ws_core::api::{self, NewRepo, RepoSource, Workspace};
use ws_core::model;

use crate::{assets, theme, ui};

/// Lucide "plus", bundled with gpui-kit (served by the fallback in `assets.rs`).
const ICON_PLUS: &str = "icons/plus.svg";

pub enum NewWorkspaceEvent {
    /// The workspace exists on disk now (possibly with warnings, which the dialog keeps showing).
    Created(Workspace),
}

struct RepoRow {
    /// Stable while rows are added and removed (the folder picker answers later).
    id: u64,
    name: Entity<InputState>,
    source: Entity<InputState>,
    /// The user typed the name: it is no longer filled in from the source.
    name_touched: bool,
    /// What the source field holds, read when it changed.
    parsed: Option<RepoSource>,
    /// Why that folder can not be moved into the workspace (a worktree, a link, ...).
    refused: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

enum Phase {
    Editing,
    /// Running; the step the core reported last.
    Creating(SharedString),
    Failed(SharedString),
    /// Created, with things the user should know about.
    Warnings(Vec<SharedString>),
}

pub struct NewWorkspaceDialog {
    projects_dir: PathBuf,
    /// Names of the workspaces that exist, to say so before trying.
    taken: Vec<String>,
    name: Entity<InputState>,
    name_touched: bool,
    rows: Vec<RepoRow>,
    next_row: u64,
    phase: Phase,
    _progress: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<NewWorkspaceEvent> for NewWorkspaceDialog {}

impl NewWorkspaceDialog {
    pub fn new(projects_dir: PathBuf, taken: Vec<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("klant-x"));
        let subscriptions = vec![cx.subscribe_in(&name, window, |this, input, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                // set_value (filling it in) does not emit Change: this is the user typing
                this.name_touched = !input.read(cx).value().trim().is_empty();
                this.edited(cx);
            }
            InputEvent::PressEnter { .. } => this.create(window, cx),
            _ => {}
        })];
        let mut this = NewWorkspaceDialog {
            projects_dir,
            taken,
            name,
            name_touched: false,
            rows: Vec::new(),
            next_row: 0,
            phase: Phase::Editing,
            _progress: None,
            _subscriptions: subscriptions,
        };
        this.add_row(window, cx);
        this
    }

    pub fn focus_name(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.name.update(cx, |name, cx| name.focus(window, cx));
    }

    /// True while cloning: the dialog must not be closed then.
    pub fn is_busy(&self) -> bool {
        matches!(self.phase, Phase::Creating(_))
    }

    fn add_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.next_row;
        self.next_row += 1;
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("repo name"));
        let source = cx.new(|cx| InputState::new(window, cx).placeholder("git@github.com:org/backend.git or a folder"));
        let subscriptions = vec![
            cx.subscribe_in(&name, window, move |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let touched = !input.read(cx).value().trim().is_empty();
                    if let Some(row) = this.rows.iter_mut().find(|r| r.id == id) {
                        row.name_touched = touched;
                    }
                    this.edited(cx);
                }
                InputEvent::PressEnter { .. } => this.create(window, cx),
                _ => {}
            }),
            cx.subscribe_in(&source, window, move |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.source_changed(id, window, cx),
                InputEvent::PressEnter { .. } => this.create(window, cx),
                _ => {}
            }),
        ];
        self.rows.push(RepoRow { id, name, source, name_touched: false, parsed: None, refused: None, _subscriptions: subscriptions });
        cx.notify();
    }

    fn remove_row(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.rows.len() > 1 {
            self.rows.retain(|r| r.id != id);
            self.edited(cx);
        }
    }

    /// Any edit clears an error from the last try.
    fn edited(&mut self, cx: &mut Context<Self>) {
        if matches!(self.phase, Phase::Failed(_)) {
            self.phase = Phase::Editing;
        }
        cx.notify();
    }

    /// Reads the source again and fills in the names the user did not type.
    fn source_changed(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let first = self.rows.iter().position(|r| r.id == id) == Some(0);
        let Some(row) = self.rows.iter_mut().find(|r| r.id == id) else {
            return;
        };
        let text = row.source.read(cx).value().trim().to_string();
        // a few stats; cheap enough to do on each key
        row.parsed = api::parse_repo_source(&text);
        row.refused = match &row.parsed {
            Some(RepoSource::Folder(path)) => api::check_adoptable(path).err().map(Into::into),
            _ => None,
        };
        let names = api::suggest_names(&text);
        if !row.name_touched {
            row.name.update(cx, |input, cx| input.set_value(names.repo.clone(), window, cx));
        }
        if first && !self.name_touched {
            self.name.update(cx, |input, cx| input.set_value(names.workspace, window, cx));
        }
        self.edited(cx);
    }

    /// The system's folder picker for a repo's source.
    fn browse(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose a folder with a git clone".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let answer = picked.await;
            this.update_in(cx, |this, window, cx| match answer {
                Ok(Ok(Some(paths))) => {
                    let Some(dir) = paths.into_iter().next() else {
                        return;
                    };
                    if let Some(row) = this.rows.iter().find(|r| r.id == id) {
                        row.source.update(cx, |input, cx| input.set_value(dir.to_string_lossy().into_owned(), window, cx));
                        this.source_changed(id, window, cx);
                    }
                }
                Ok(Ok(None)) => {}
                Ok(Err(error)) => {
                    this.phase = Phase::Failed(format!("The folder picker could not be opened ({error}). Type the path instead.").into());
                    cx.notify();
                }
                Err(_) => {}
            })
            .ok();
        })
        .detach();
    }

    fn name_text(&self, cx: &App) -> String {
        self.name.read(cx).value().trim().to_string()
    }

    /// The rows that have a source: name and source as typed, and what the source is.
    fn filled(&self, cx: &App) -> Vec<(String, String, Option<RepoSource>, Option<SharedString>)> {
        self.rows
            .iter()
            .map(|row| {
                let name = row.name.read(cx).value().trim().to_string();
                let source = row.source.read(cx).value().trim().to_string();
                (name, source, row.parsed.clone(), row.refused.clone())
            })
            .filter(|(_, source, _, _)| !source.is_empty())
            .collect()
    }

    /// Why the form can not be sent as it is; `None` when it can. An empty string: nothing to say yet.
    fn problem(&self, cx: &App) -> Option<SharedString> {
        let name = self.name_text(cx);
        if name.is_empty() {
            return Some("".into());
        }
        if !model::is_valid_name(&name) {
            return Some("Name: use letters, digits, '-', '_' and '.', for example acme.".into());
        }
        if self.taken.iter().any(|t| t.eq_ignore_ascii_case(&name)) {
            return Some(format!("A workspace called {name} already exists.").into());
        }
        let filled = self.filled(cx);
        if filled.is_empty() {
            return Some("Add a repo: a git URL to clone, or a folder with a clone.".into());
        }
        for (n, (repo, source, parsed, refused)) in filled.iter().enumerate() {
            if repo.is_empty() {
                return Some(format!("Give {source} a name.").into());
            }
            if !model::is_valid_name(repo) {
                return Some(format!("Repo name {repo}: use letters, digits, '-', '_' and '.'.").into());
            }
            if filled[..n].iter().any(|(other, _, _, _)| other.eq_ignore_ascii_case(repo)) {
                return Some(format!("Two repos are called {repo}.").into());
            }
            if parsed.is_none() {
                return Some(format!("{source} is not a folder, and does not look like a git URL.").into());
            }
            if let Some(refused) = refused {
                return Some(refused.clone());
            }
        }
        None
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.phase, Phase::Editing | Phase::Failed(_)) || self.problem(cx).is_some() {
            return;
        }
        let name = self.name_text(cx);
        let repos: Vec<NewRepo> = self
            .filled(cx)
            .into_iter()
            .filter_map(|(repo, _, parsed, _)| match parsed? {
                RepoSource::Url(url) => Some(NewRepo::Clone { name: repo, url }),
                RepoSource::Folder(path) => Some(NewRepo::Adopt { name: repo, path }),
            })
            .collect();
        let projects_dir = self.projects_dir.clone();
        self.phase = Phase::Creating("Creating the workspace…".into());
        cx.notify();

        // Progress lines come from the background thread over a channel.
        let (tx, rx) = async_channel::unbounded::<String>();
        self._progress = Some(cx.spawn(async move |this, cx| {
            while let Ok(step) = rx.recv().await {
                let alive = this.update(cx, |this, cx| {
                    if this.is_busy() {
                        this.phase = Phase::Creating(format!("{step}…").into());
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    api::create_workspace_with_progress(&projects_dir, &name, &repos, &mut |step| {
                        let _ = tx.send_blocking(step.to_string());
                    })
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(created) => {
                        let warnings = created.warnings.clone();
                        this.phase = Phase::Warnings(warnings.into_iter().map(Into::into).collect());
                        cx.emit(NewWorkspaceEvent::Created(created.workspace));
                        if created.warnings.is_empty() {
                            window.close_dialog(cx);
                        }
                    }
                    Err(message) => this.phase = Phase::Failed(message.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn label(text: &'static str) -> Div {
        div().text_size(theme::FONT_SMALL).text_color(theme::muted()).child(text)
    }

    /// A square icon button for inside a repo row.
    fn icon_button(id: ElementId, icon: &'static str, disabled: bool) -> ui::Fade {
        ui::fade(id, theme::border_input(), if disabled { theme::border_input() } else { theme::border_popover() })
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(28.))
            .rounded(theme::RADIUS)
            .map(|b| if disabled { b.opacity(0.45) } else { b.cursor_pointer().active(|s| s.opacity(0.82)) })
            .child(ui::glyph(icon, px(14.), theme::text_soft()))
    }
}

impl Render for NewWorkspaceDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let mono = cx.theme().mono_font_family.clone();
        let name = self.name_text(cx);
        let busy = self.is_busy();

        if let Phase::Warnings(warnings) = &self.phase {
            return div()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(format!("{name} was created, with warnings:"))
                .child(
                    div()
                        .id("new-ws-warnings")
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .max_h(px(220.))
                        .overflow_y_scroll()
                        .text_color(theme::amber_text())
                        .children(warnings.iter().map(|w| div().child(w.clone()))),
                )
                .child(div().flex().justify_end().child(
                    ui::button("new-ws-close", "Close", ui::ButtonKind::Primary(accent), false)
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ))
                .into_any_element();
        }

        let problem = self.problem(cx);
        let where_to = self.projects_dir.join(if name.is_empty() { "<name>" } else { name.as_str() });
        let filled = self.filled(cx);
        let single = filled.len() == 1;
        let many_rows = self.rows.len() > 1;

        let repo_rows = self.rows.iter().enumerate().map(|(ix, row)| {
            let id = row.id;
            let repo = row.name.read(cx).value().trim().to_string();
            let source = row.source.read(cx).value().trim().to_string();
            let target = if single { "main/".to_string() } else { format!("main/{}", if repo.is_empty() { "<name>" } else { repo.as_str() }) };
            let note: Option<(String, Hsla)> = match (&row.parsed, &row.refused) {
                _ if source.is_empty() => None,
                (Some(RepoSource::Url(_)), _) => Some((format!("Clones into {target}"), theme::muted())),
                (Some(RepoSource::Folder(_)), Some(refused)) => Some((refused.to_string(), theme::amber_text())),
                (Some(RepoSource::Folder(path)), None) => {
                    Some((format!("Moves {} into {target}; its worktrees keep working", path.display()), theme::muted()))
                }
                (None, _) => Some(("Not a folder, and not a git URL".to_string(), theme::amber_text())),
            };
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(div().w(px(130.)).flex_none().child(Input::new(&row.name).id(ui::eid("new-ws-repo-name", ix)).disabled(busy)))
                        .child(div().flex_1().min_w_0().child(Input::new(&row.source).id(ui::eid("new-ws-source", ix)).disabled(busy)))
                        .child(
                            Self::icon_button(ui::eid("new-ws-browse", ix), assets::ICON_FOLDER, busy)
                                .when(!busy, |b| b.on_click(cx.listener(move |this, _, window, cx| this.browse(id, window, cx)))),
                        )
                        .when(many_rows, |line| {
                            line.child(
                                Self::icon_button(ui::eid("new-ws-remove", ix), assets::ICON_CLOSE, busy)
                                    .when(!busy, |b| b.on_click(cx.listener(move |this, _, _, cx| this.remove_row(id, cx)))),
                            )
                        }),
                )
                .when_some(note, |col, (text, colour)| {
                    col.child(div().pl(px(136.)).text_size(theme::FONT_TINY).text_color(colour).truncate().child(text))
                })
        });

        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(Self::label("Name"))
                    .child(Input::new(&self.name).id("new-ws-name").disabled(busy))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(Self::label("Creates"))
                            .child(
                                div()
                                    .id("new-ws-where")
                                    .min_w_0()
                                    .truncate()
                                    .font_family(mono)
                                    .text_size(theme::FONT_SMALL)
                                    .text_color(theme::text_soft())
                                    .child(where_to.display().to_string()),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(Self::label("Repos: a git URL to clone, or a folder with a clone on this computer"))
                    .children(repo_rows)
                    .child(
                        div().flex().items_center().gap(px(10.)).child(
                            ui::fade_row("new-ws-add-repo", theme::border_input())
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap(px(6.))
                                .h(px(26.))
                                .px(px(8.))
                                .rounded(theme::RADIUS_ROW)
                                .text_size(theme::FONT_SMALL)
                                .text_color(theme::text_soft())
                                .map(|b| if busy { b.opacity(0.45) } else { b.cursor_pointer() })
                                .child(ui::glyph(ICON_PLUS, px(13.), theme::text_soft()))
                                .child("Add repo")
                                .when(!busy, |b| b.on_click(cx.listener(|this, _, window, cx| this.add_row(window, cx)))),
                        ),
                    )
                    .child(
                        div()
                            .text_size(theme::FONT_SMALL)
                            .text_color(theme::muted())
                            .child("One repo goes in main/ itself. With more, each gets its own folder in main/."),
                    ),
            )
            .child(match (&self.phase, &problem) {
                (Phase::Creating(step), _) => {
                    div().id("new-ws-progress").text_size(theme::FONT_SMALL).text_color(theme::text_soft()).child(step.clone())
                }
                (Phase::Failed(message), _) => {
                    div().id("new-ws-error").text_size(theme::FONT_SMALL).text_color(theme::red_text()).child(message.clone())
                }
                (_, Some(problem)) => div().id("new-ws-problem").text_size(theme::FONT_SMALL).text_color(theme::amber_text()).child(problem.clone()),
                _ => div().id("new-ws-status"),
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        ui::button("new-ws-cancel", "Cancel", ui::ButtonKind::Secondary, busy)
                            .when(!busy, |b| b.on_click(|_, window, cx| window.close_dialog(cx))),
                    )
                    .child({
                        let disabled = busy || problem.is_some();
                        ui::button(
                            "new-ws-create",
                            if busy { "Creating…" } else { "Create workspace" },
                            ui::ButtonKind::Primary(accent),
                            disabled,
                        )
                        .when(!disabled, |b| b.on_click(cx.listener(|this, _, window, cx| this.create(window, cx))))
                    }),
            )
            .into_any_element()
    }
}
