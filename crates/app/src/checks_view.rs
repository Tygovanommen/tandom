//! The Checks tab of a ticket: proof that its changes work, next to the diff. It runs the tests
//! of each repo, looks at the page in the browser tab (a picture, console errors, failed requests),
//! and hands the results to the agent or to the pull requests.
//!
//! The running and the texts are `tandom_core::checks`. Results are about the files as they were:
//! each keeps a `checkpoint` snapshot, and says so once the files are different.
//!
//! The shell opens the tab, looks at the page (it knows the browser tabs) and posts the comments
//! (`shell/checks.rs`).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use gpui_kit::base::SelectableText;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, Workspace};
use tandom_core::checkpoint::{self, Snapshot};
use tandom_core::checks::{self, CheckRun, Outcome, PageCheck};

use crate::claude_contract::Capture;
use crate::file_tree::RepoRoot;
use crate::theme::px;
use crate::{theme, ui};

/// The editor-tab key: one per ticket.
pub const KEY: &str = "checks";
/// The last lines of the output that show.
const SHOWN_LINES: usize = 300;

pub enum ChecksEvent {
    /// Look at the page in the browser tab, then [`ChecksView::page_checked`].
    CheckPage,
    AddToClaude(Vec<Capture>),
    /// Comment the results on the ticket's pull requests.
    AddToPulls,
}

enum State {
    Idle,
    Running(Arc<AtomicBool>),
    Done { run: CheckRun, files: Snapshot, stale: bool },
}

struct Repo {
    root: RepoRoot,
    command: Entity<InputState>,
    /// The command as it was read: only another one is saved.
    known: String,
    state: State,
    output_open: bool,
    _input: Subscription,
}

/// A look at the page.
pub struct PageShot {
    pub check: PageCheck,
    /// Media type and bytes.
    pub picture: Option<(&'static str, Vec<u8>)>,
}

struct Page {
    shot: PageShot,
    image: Option<Arc<Image>>,
    files: Snapshot,
    stale: bool,
}

pub struct ChecksView {
    workspace: Workspace,
    repos: Vec<Repo>,
    page: Option<Page>,
    page_busy: bool,
    /// Why the page could not be looked at, or a command not saved.
    error: Option<SharedString>,
    /// Counts the looks at the files, so a slow one does not undo a later one.
    looks: usize,
    /// The last look that finished.
    looked: usize,
    focus: FocusHandle,
    scroll: ScrollHandle,
}

impl EventEmitter<ChecksEvent> for ChecksView {}

/// The tab was closed: nobody waits for the tests any more.
impl Drop for ChecksView {
    fn drop(&mut self) {
        for repo in &self.repos {
            if let State::Running(cancel) = &repo.state {
                cancel.store(true, Ordering::Relaxed);
            }
        }
    }
}

impl ChecksView {
    pub fn new(workspace: Workspace, roots: Vec<RepoRoot>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let repos = roots
            .iter()
            .enumerate()
            .map(|(ix, root)| {
                let command = cx.new(|cx| InputState::new(window, cx).placeholder("The command that tests this repo"));
                let _input = cx.subscribe(&command, move |this, _, event: &InputEvent, cx| match event {
                    InputEvent::PressEnter { .. } => this.run(ix, cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                });
                Repo { root: root.clone(), command, known: String::new(), state: State::Idle, output_open: false, _input }
            })
            .collect();
        let read = workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let commands = cx
                .background_spawn(async move { roots.iter().map(|root| api::check_command(&read, &root.name, &root.dir)).collect::<Vec<_>>() })
                .await;
            this.update_in(cx, |this, window, cx| {
                for (repo, command) in this.repos.iter_mut().zip(commands) {
                    let command = command.map(|(command, _)| command).unwrap_or_default();
                    if repo.command.read(cx).value().is_empty() {
                        repo.command.update(cx, |input, cx| input.set_value(command.clone(), window, cx));
                    }
                    repo.known = command;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        ChecksView { workspace, repos, page: None, page_busy: false, error: None, looks: 0, looked: 0, focus: cx.focus_handle(), scroll: ScrollHandle::new() }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    fn dirs(&self) -> Vec<PathBuf> {
        self.repos.iter().map(|repo| repo.root.dir.clone()).collect()
    }

    fn run(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(repo) = self.repos.get_mut(ix) else {
            return;
        };
        let command = repo.command.read(cx).value().trim().to_string();
        if command.is_empty() || matches!(repo.state, State::Running(_)) {
            return;
        }
        let save = (command != repo.known).then(|| (self.workspace.clone(), repo.root.name.clone()));
        repo.known = command.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        repo.state = State::Running(cancel.clone());
        repo.output_open = false;
        self.error = None;
        cx.notify();
        let dir = repo.root.dir.clone();
        cx.spawn(async move |this, cx| {
            let (saved, files, run) = cx
                .background_spawn(async move {
                    let saved = save.map_or(Ok(()), |(workspace, name)| api::set_check_command(&workspace, &name, &command));
                    // before the run: what changes while it goes is not what it tested
                    let files = checkpoint::snapshot(std::slice::from_ref(&dir));
                    (saved, files, checks::run(&dir, &command, &cancel))
                })
                .await;
            this.update(cx, |this, cx| {
                if let Err(message) = saved {
                    this.error = Some(format!("The command could not be saved. {message}").into());
                }
                if let Some(repo) = this.repos.get_mut(ix) {
                    repo.output_open = !matches!(run.outcome, Outcome::Passed | Outcome::Stopped);
                    repo.state = State::Done { run, files, stale: false };
                }
                this.files_changed(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn run_all(&mut self, cx: &mut Context<Self>) {
        for ix in 0..self.repos.len() {
            self.run(ix, cx);
        }
    }

    fn stop(&mut self, ix: usize) {
        if let Some(State::Running(cancel)) = self.repos.get(ix).map(|repo| &repo.state) {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    /// A look at the files is still going on.
    pub fn looking(&self) -> bool {
        self.looked != self.looks
    }

    /// The files may be different: marks the results that are about older ones.
    pub fn files_changed(&mut self, cx: &mut Context<Self>) {
        if self.page.is_none() && !self.repos.iter().any(|repo| matches!(repo.state, State::Done { .. })) {
            return;
        }
        self.looks += 1;
        let look = self.looks;
        let dirs = self.dirs();
        cx.spawn(async move |this, cx| {
            let (each, all) = cx
                .background_spawn(async move {
                    let each: Vec<Snapshot> = dirs.iter().map(|dir| checkpoint::snapshot(std::slice::from_ref(dir))).collect();
                    (each, checkpoint::snapshot(&dirs))
                })
                .await;
            this.update(cx, |this, cx| {
                if this.looks != look {
                    return;
                }
                this.looked = look;
                for (repo, now) in this.repos.iter_mut().zip(each) {
                    if let State::Done { files, stale, .. } = &mut repo.state {
                        *stale = *files != now;
                    }
                }
                if let Some(page) = &mut this.page {
                    page.stale = page.files != all;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The shell looks at the page now.
    pub fn page_checking(&mut self, cx: &mut Context<Self>) {
        self.page_busy = true;
        self.error = None;
        cx.notify();
    }

    /// What [`ChecksEvent::CheckPage`] found, or why it could not look.
    pub fn page_checked(&mut self, result: Result<PageShot, String>, cx: &mut Context<Self>) {
        cx.notify();
        let shot = match result {
            Ok(shot) => shot,
            Err(message) => {
                self.page_busy = false;
                self.error = Some(message.into());
                return;
            }
        };
        let dirs = self.dirs();
        cx.spawn(async move |this, cx| {
            let files = cx.background_spawn(async move { checkpoint::snapshot(&dirs) }).await;
            this.update(cx, |this, cx| {
                let image = shot.picture.as_ref().map(|(media, data)| {
                    let format = if *media == "image/png" { ImageFormat::Png } else { ImageFormat::Jpeg };
                    Arc::new(Image::from_bytes(format, data.clone()))
                });
                this.page_busy = false;
                this.page = Some(Page { shot, image, files, stale: false });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The results that are about the files as they are now: per repo, and of the page.
    pub fn results(&self) -> (Vec<(RepoRoot, CheckRun)>, Option<PageCheck>) {
        let runs = self
            .repos
            .iter()
            .filter_map(|repo| match &repo.state {
                State::Done { run, stale: false, .. } if run.outcome != Outcome::Stopped => Some((repo.root.clone(), run.clone())),
                _ => None,
            })
            .collect();
        (runs, self.page.as_ref().filter(|page| !page.stale).map(|page| page.shot.check.clone()))
    }

    fn hand_to_agent(&mut self, cx: &mut Context<Self>) {
        let (runs, page) = self.results();
        let runs: Vec<(String, CheckRun)> = runs.into_iter().map(|(repo, run)| (repo.name, run)).collect();
        let mut captures = vec![Capture::Text { name: "Check this work.md".into(), text: checks::for_agent(&runs, page.as_ref()) }];
        if let Some((media, data)) = self.page.as_ref().filter(|page| !page.stale).and_then(|page| page.shot.picture.clone()) {
            captures.push(Capture::Image { name: "Page".into(), media_type: media.to_string(), data });
        }
        cx.emit(ChecksEvent::AddToClaude(captures));
    }

    fn render_repo(&self, ix: usize, repo: &Repo, cx: &mut Context<Self>) -> AnyElement {
        let running = matches!(repo.state, State::Running(_));
        let empty = repo.command.read(cx).value().trim().is_empty();
        let (status, words) = match &repo.state {
            State::Idle => (ui::Status::Idle, "Not run yet".to_string()),
            State::Running(_) => (ui::Status::Working, "Running…".to_string()),
            State::Done { run, .. } => {
                let status = match run.outcome {
                    Outcome::Passed => ui::Status::Done,
                    Outcome::Stopped => ui::Status::Idle,
                    _ => ui::Status::Failed,
                };
                (status, format!("{} · {}", run.outcome.words(), checks::duration(run.took)))
            }
        };
        let done = match &repo.state {
            State::Done { run, stale, .. } => Some((run, *stale)),
            _ => None,
        };
        let output = done.map(|(run, _)| run.output.as_str()).filter(|output| !output.is_empty());
        let action = if running {
            ui::button(ui::eid("check-stop", ix), "Stop", ui::ButtonKind::Secondary, false).on_click(cx.listener(move |this, _, _, _| this.stop(ix)))
        } else {
            ui::button(ui::eid("check-run", ix), "Run", ui::ButtonKind::Secondary, empty)
                .when(!empty, |button| button.on_click(cx.listener(move |this, _, _, cx| this.run(ix, cx))))
        };
        section()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(ui::status(status, px(14.)))
                    .child(div().flex_none().w(px(120.)).truncate().font_weight(FontWeight::SEMIBOLD).child(repo.root.name.clone()))
                    .child(div().flex_1().min_w_0().child(
                        Input::new(&repo.command).text_size(theme::font_size()).bg(theme::input_bg()).id(ui::eid("check-command", ix)).aria_label("Command").disabled(running),
                    ))
                    .child(action),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .pl(px(24.))
                    .text_size(theme::font_small())
                    .text_color(theme::muted())
                    .child(words)
                    .when(done.is_some_and(|(_, stale)| stale), |line| line.child(stale_mark()))
                    .children(output.map(|_| {
                        let label = if repo.output_open { "Hide output" } else { "Show output" };
                        ui::small_button(ui::eid("check-output", ix), label).on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(repo) = this.repos.get_mut(ix) {
                                repo.output_open = !repo.output_open;
                                cx.notify();
                            }
                        }))
                    })),
            )
            .children(output.filter(|_| repo.output_open).map(|output| {
                let lines: Vec<&str> = output.lines().collect();
                let end = lines[lines.len().saturating_sub(SHOWN_LINES)..].join("\n");
                ui::well()
                    .id(ui::eid("check-log", ix))
                    .max_h(px(320.))
                    .overflow_y_scroll()
                    .px(px(10.))
                    .py(px(8.))
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(theme::font_small())
                    .text_color(theme::text_soft())
                    .child(SelectableText::new(ui::eid("check-log-text", ix), SharedString::from(end)))
            }))
            .into_any_element()
    }

    fn render_page(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (status, words) = match &self.page {
            _ if self.page_busy => (ui::Status::Working, "Looking at the page…".to_string()),
            None => (ui::Status::Idle, "Looks at the page in the browser tab: a picture, console errors and failed requests".to_string()),
            Some(page) => (if page.shot.check.ok() { ui::Status::Done } else { ui::Status::Failed }, page.shot.check.words()),
        };
        let busy = self.page_busy;
        section()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(ui::status(status, px(14.)))
                    .child(div().flex_none().w(px(120.)).font_weight(FontWeight::SEMIBOLD).child("Page"))
                    .child(div().flex_1().min_w_0().truncate().text_color(theme::text_soft()).children(self.page.as_ref().map(|page| page.shot.check.url.clone())))
                    .child(
                        ui::button("check-page", "Check page", ui::ButtonKind::Secondary, busy)
                            .when(!busy, |button| button.on_click(cx.listener(|_, _, _, cx| cx.emit(ChecksEvent::CheckPage)))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .pl(px(24.))
                    .text_size(theme::font_small())
                    .text_color(theme::muted())
                    .child(words)
                    .when(self.page.as_ref().is_some_and(|page| page.stale), |line| line.child(stale_mark())),
            )
            .children(self.page.as_ref().map(|page| {
                let check = &page.shot.check;
                let lines = check.load_error.iter().chain(&check.errors).chain(&check.failed_requests).cloned();
                div().pl(px(24.)).flex().flex_col().gap(px(4.)).children(lines.map(|line| {
                    div().text_size(theme::font_small()).font_family(cx.theme().mono_font_family.clone()).text_color(theme::red_text()).child(line)
                }))
            }))
            .when(self.page.as_ref().is_some_and(|page| page.image.is_none()), |card| {
                card.child(div().pl(px(24.)).text_size(theme::font_small()).text_color(theme::muted()).child("No picture could be taken"))
            })
            .children(self.page.as_ref().and_then(|page| page.image.clone()).map(|image| {
                div().pl(px(24.)).child(
                    div().max_w(px(720.)).rounded(theme::radius()).overflow_hidden().border_1().border_color(theme::border()).child(
                        img(image).w_full().max_h(px(460.)).object_fit(ObjectFit::Contain),
                    ),
                )
            }))
    }
}

fn section() -> Div {
    div().flex().flex_col().gap(px(8.)).p(px(14.)).rounded(px(10.)).border_1().border_color(theme::border())
}

fn stale_mark() -> Div {
    div().text_color(theme::amber_text()).child("The files changed since; run it again")
}

impl Render for ChecksView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let ready = self.repos.iter().any(|repo| !matches!(repo.state, State::Running(_)) && !repo.command.read(cx).value().trim().is_empty());
        let (runs, page) = self.results();
        let has_results = !runs.is_empty() || page.is_some();
        let rows: Vec<AnyElement> = self.repos.iter().enumerate().map(|(ix, repo)| self.render_repo(ix, repo, cx)).collect();
        let bar = div()
            .flex_none()
            .h(px(44.))
            .px(px(14.))
            .flex()
            .items_center()
            .gap(px(8.))
            .border_b_1()
            .border_color(theme::border())
            .child(
                ui::button("checks-run-all", "Run all tests", ui::ButtonKind::Primary(accent), !ready)
                    .when(ready, |button| button.on_click(cx.listener(|this, _, _, cx| this.run_all(cx)))),
            )
            .child(div().flex_1())
            .child(ui::button("checks-to-claude", "Let Claude check it", ui::ButtonKind::Secondary, false).on_click(cx.listener(|this, _, _, cx| this.hand_to_agent(cx))))
            .child(
                ui::button("checks-to-pull", "Add to pull request…", ui::ButtonKind::Secondary, !has_results)
                    .when(has_results, |button| button.on_click(cx.listener(|_, _, _, cx| cx.emit(ChecksEvent::AddToPulls)))),
            );
        div().id("checks-view").track_focus(&self.focus).size_full().flex().flex_col().child(bar).child(
            div().relative().flex_1().min_h_0().child(
                div()
                    .id("checks-rows")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .p(px(14.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .children(self.error.clone().map(ui::error_text))
                    .children(rows)
                    // the in-app browser is macOS only
                    .when(cfg!(target_os = "macos"), |list| list.child(self.render_page(cx))),
            )
            .child(ui::scrollbar(&self.scroll, true)),
        )
    }
}
