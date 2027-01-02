//! One pull request (merge request on GitLab) as an editor tab: the changed files as one diff with
//! the threads under their lines, which is what it opens with; its description and all comments; and
//! the checks with their logs. The header has its people, its web page and what to do with it, the
//! rest is in the menu. Everything that is done on the host's page can be done
//! here: answer, resolve, approve, request changes, edit, and (through the shell's dialog) merge.
//!
//! What it shows comes from `tandom_core::review`. Every action is one `PullAction`; when it is
//! done the request is read again, so the tab always shows what the host says, not what was
//! hoped for. A text being written stays until the host took it.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui_kit::component::diff::{
    Diff, DiffAnnotation, DiffChangeIndicator, DiffFile, DiffHunkSeparator, DiffLinePosition, DiffLineRange, DiffMode, DiffSide, DiffState,
};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::input::{Enter, Input, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollbarMode;
use gpui_kit::component::text::{TextView, TextViewState};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{
    self, Forge, LineSide, NewLineComment, PickKind, PrState, PullAction, PullChanges, PullCheck, PullChecks, PullDetails, PullThread, ReviewerState,
    Version,
};

use crate::access::Explained as _;
use crate::claude_contract::Capture;
use crate::diff_view::DiffSource;
use crate::file_tree::RepoRoot;
use crate::mermaid::with_diagrams;
use crate::theme::px;
use crate::{assets, theme, ui};

/// Unchanged lines kept around a change; the rest is folded.
const CONTEXT: usize = 4;
/// Lines of a log that go to Claude.
const LOG_LINES: usize = 400;
/// The list of files is shown from this width on; in a narrower tab the code needs all of it.
const LIST_FROM: f32 = 600.;

/// What an entry of the ⋯ menu does.
type MenuAction = Box<dyn Fn(&mut PullView, &mut Window, &mut Context<PullView>)>;

pub enum PullViewEvent {
    OpenUrl(String),
    AddToClaude(Vec<Capture>),
    /// "View" at a changed picture: both versions in a tab.
    OpenDiff(DiffSource),
    /// Something was done with it: the chip in the title bar is out of date.
    Changed,
    /// "Merge…": the shell's dialog, which knows the ticket's other requests.
    Merge,
    /// Pick reviewers, assignees or labels.
    Pick(PickKind),
    /// "Check out in a worktree".
    CheckOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Comments,
    Files,
    Checks,
}

/// What a text being written is for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Target {
    General,
    /// By [`PullThread::id`].
    Thread(String),
    Line { path: String, side: LineSide, line: usize, start: usize },
    RequestChanges,
}

struct Composer {
    input: Entity<TextareaState>,
}

struct Log {
    name: String,
    /// `None` while it is read.
    text: Option<Result<Rc<Vec<SharedString>>, SharedString>>,
}

pub struct PullView {
    repo: RepoRoot,
    number: u64,
    /// The checkout is on the request's branch.
    checked_out: bool,
    details: Option<Rc<PullDetails>>,
    changes: Option<Rc<PullChanges>>,
    changes_error: Option<SharedString>,
    error: Option<SharedString>,
    spin: ui::Spin,
    generation: usize,
    page: Page,
    diff: Entity<DiffState>,
    mode: DiffMode,
    composers: HashMap<Target, Composer>,
    /// The rendered Markdown per comment, with the text it was made from.
    texts: HashMap<String, (String, Entity<TextViewState>)>,
    /// Resolved threads the user opened.
    unfolded: HashSet<String>,
    /// The title and description being edited.
    edit: Option<(Entity<InputState>, Entity<TextareaState>)>,
    /// What is being done on the host now.
    busy: Option<SharedString>,
    /// How the last action went: the text, and whether it failed.
    notice: Option<(SharedString, bool)>,
    log: Option<Log>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    files_scroll: ScrollHandle,
    log_scroll: UniformListScrollHandle,
    /// The tab is narrower than [`LIST_FROM`], as last drawn.
    narrow: Rc<Cell<bool>>,
}

impl EventEmitter<PullViewEvent> for PullView {}

/// A button without a box, for inside cards and rows: soft text that gets a background on hover.
fn quiet_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> ui::Fade {
    ui::fade_row(id, theme::hover())
        .flex()
        .flex_none()
        .items_center()
        .h(px(24.))
        .px(px(7.))
        .rounded(theme::radius_row())
        .cursor_pointer()
        .text_size(theme::font_small())
        .text_color(theme::text_soft())
        .child(label.into())
}

/// An icon without a box, as in the toolbars of the panels.
fn quiet_icon(id: impl Into<ElementId>, icon: &'static str) -> ui::Fade {
    ui::fade_row(id, theme::hover())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(24.))
        .rounded(theme::radius())
        .cursor_pointer()
        .child(ui::glyph(icon, px(14.), theme::muted()))
}

/// The round badge with someone's letters.
fn avatar(name: &str) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(22.))
        .rounded(px(6.))
        .bg(theme::raised())
        .text_size(px(9.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_soft())
        .child(ui::initials(name))
}

/// The heading of a part of the comments page.
fn heading(text: impl Into<SharedString>) -> Div {
    div().text_size(theme::font_small()).font_weight(FontWeight::SEMIBOLD).text_color(theme::text_soft()).child(text.into())
}

/// The bordered box around a thread.
fn card() -> Div {
    div().flex().flex_col().w_full().min_w_0().rounded(theme::radius_panel()).border_1().border_color(theme::border_input()).overflow_hidden()
}

/// The colour and the word of a request's state.
pub fn state_pill(state: PrState) -> (&'static str, Hsla) {
    match state {
        PrState::Open => ("Open", theme::green_text()),
        PrState::Draft => ("Draft", theme::muted()),
        PrState::Merged => ("Merged", theme::violet_text()),
        PrState::Closed => ("Closed", theme::red_text()),
    }
}

pub fn check_color(state: PullChecks) -> Hsla {
    match state {
        PullChecks::Failing => theme::red_text(),
        PullChecks::Pending => theme::amber_text(),
        PullChecks::Passing => theme::green_text(),
        PullChecks::None => theme::muted(),
    }
}

/// The shape of the state of checks.
pub fn check_status(state: PullChecks) -> ui::Status {
    match state {
        PullChecks::Failing => ui::Status::Failed,
        PullChecks::Pending => ui::Status::Working,
        PullChecks::Passing => ui::Status::Done,
        PullChecks::None => ui::Status::Idle,
    }
}

impl PullView {
    pub fn new(repo: RepoRoot, number: u64, cx: &mut Context<Self>) -> Self {
        let mode = DiffMode::Unified;
        let mut this = PullView {
            repo,
            number,
            checked_out: true,
            details: None,
            changes: None,
            changes_error: None,
            error: None,
            spin: ui::Spin::default(),
            generation: 0,
            page: Page::Files,
            diff: cx.new(|cx| DiffState::new(Vec::<DiffFile>::new(), cx).with_mode(mode).with_context_lines(Some(CONTEXT))),
            mode,
            composers: HashMap::new(),
            texts: HashMap::new(),
            unfolded: HashSet::new(),
            edit: None,
            busy: None,
            notice: None,
            log: None,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            files_scroll: ScrollHandle::new(),
            log_scroll: UniformListScrollHandle::new(),
            narrow: Rc::new(Cell::new(false)),
        };
        this.reload(cx);
        this
    }

    /// The editor-tab key: one tab per request of a checkout.
    pub fn key(repo: &RepoRoot, number: u64) -> String {
        format!("pull:{number}:{}", repo.dir.display())
    }

    pub fn title(&self) -> SharedString {
        match &self.details {
            Some(of) => format!("{} {}", of.pull.reference(), of.pull.title).into(),
            None => format!("Request {}", self.number).into(),
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    pub fn repo(&self) -> &RepoRoot {
        &self.repo
    }

    pub fn details(&self) -> Option<Rc<PullDetails>> {
        self.details.clone()
    }

    /// Reads it all again. What is shown stays until the answer is there.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.spin.start();
        cx.notify();
        let (dir, number) = (self.repo.dir.clone(), self.number);
        cx.spawn(async move |this, cx| {
            let read_dir = dir.clone();
            let found = cx
                .background_spawn(async move { api::pull_details(&read_dir, number).map(|of| (tandom_core::git::current_branch(&read_dir), of)) })
                .await;
            let of = this
                .update(cx, |this, cx| {
                    if this.generation != generation {
                        return None;
                    }
                    cx.notify();
                    match found {
                        Ok((branch, of)) => {
                            this.checked_out = branch.as_deref() == Some(of.source_branch.as_str()) || branch == Some(format!("review-{number}"));
                            this.error = None;
                            let of = Rc::new(of);
                            let same = this.details.as_ref().is_some_and(|old| old.head_sha == of.head_sha && old.pull.base == of.pull.base);
                            this.details = Some(of.clone());
                            // the commits are the same: the diff is too
                            if same && this.changes.is_some() {
                                this.spin.stop(cx, |this| &mut this.spin);
                                return None;
                            }
                            Some((*of).clone())
                        }
                        Err(error) => {
                            this.spin.stop(cx, |this| &mut this.spin);
                            this.error = Some(error.into());
                            None
                        }
                    }
                })
                .ok()
                .flatten();
            let Some(of) = of else {
                return;
            };
            let changes = cx
                .background_spawn(async move {
                    let changes = api::pull_changes(&dir, &of)?;
                    let files = DiffFile::parse(&changes.patch).map_err(|e| format!("Could not show the changes: {e}"))?;
                    let files: Vec<DiffFile> = files
                        .into_iter()
                        .map(|file| {
                            let language = api::language_for(std::path::Path::new(file.path().as_ref()));
                            file.with_language(language)
                        })
                        .collect();
                    Ok::<_, String>((changes, files))
                })
                .await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.spin.stop(cx, |this| &mut this.spin);
                match changes {
                    Ok((changes, files)) => {
                        this.changes = Some(Rc::new(changes));
                        this.changes_error = None;
                        this.diff.update(cx, |diff, cx| diff.set_files(files, cx));
                    }
                    Err(error) => this.changes_error = Some(error.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ----- doing ------------------------------------------------------------------------------------

    /// Does `action` on the host. `target`: the text that was sent, dropped once it arrived.
    pub fn run(&mut self, doing: &'static str, action: PullAction, target: Option<Sent>, cx: &mut Context<Self>) {
        let Some(of) = self.details.clone().filter(|_| self.busy.is_none()) else {
            return;
        };
        self.busy = Some(doing.into());
        self.notice = None;
        cx.notify();
        let dir = self.repo.dir.clone();
        let of = (*of).clone();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { api::pull_act(&dir, &of, &action) }).await;
            this.update(cx, |this, cx| {
                this.busy = None;
                match result {
                    Ok(said) => {
                        this.notice = Some((said.into(), false));
                        match target {
                            Some(Sent::Composer(target)) => drop(this.composers.remove(&target)),
                            Some(Sent::Edit) => this.edit = None,
                            None => {}
                        }
                        this.reload(cx);
                        cx.emit(PullViewEvent::Changed);
                    }
                    Err(error) => {
                        tandom_core::log::error(&format!("pull request {}: {error}", this.number));
                        this.notice = Some((error.into(), true));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn compose(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let hint = match &target {
            Target::General => "Comment on the whole request",
            Target::Thread(_) => "Reply",
            Target::Line { .. } => "Comment on this line",
            Target::RequestChanges => "What should change?",
        };
        let input = match self.composers.get(&target) {
            Some(composer) => composer.input.clone(),
            None => {
                let input = cx.new(|cx| TextareaState::new(window, cx).placeholder(hint).auto_grow(3, 12));
                self.composers.insert(target, Composer { input: input.clone() });
                input
            }
        };
        input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn send(&mut self, target: Target, cx: &mut Context<Self>) {
        let Some(text) = self.composers.get(&target).map(|c| c.input.read(cx).value().trim().to_string()) else {
            return;
        };
        if text.is_empty() {
            return;
        }
        let (doing, action) = match &target {
            Target::General => ("Sending…", PullAction::Comment(text)),
            Target::RequestChanges => ("Requesting changes…", PullAction::RequestChanges(text)),
            Target::Thread(id) => {
                let Some(to) = self.details.as_ref().and_then(|of| of.threads.iter().find(|t| t.id == *id)).and_then(|t| t.reply_to.clone()) else {
                    return;
                };
                ("Sending…", PullAction::Reply { to, text })
            }
            Target::Line { path, side, line, start } => {
                let old_path = self.changes.as_ref().and_then(|c| c.files.iter().find(|f| f.path == *path)).and_then(|f| f.old_path.clone());
                let start_line = (start < line).then_some(*start);
                ("Sending…", PullAction::CommentOnLine(NewLineComment { path: path.clone(), old_path, side: *side, line: *line, start_line, text }))
            }
        };
        self.run(doing, action, Some(Sent::Composer(target)), cx);
    }

    fn start_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(of) = self.details.clone() else {
            return;
        };
        let title = cx.new(|cx| InputState::new(window, cx).placeholder("Title"));
        let body = cx.new(|cx| TextareaState::new(window, cx).placeholder("Description").auto_grow(6, 24));
        title.update(cx, |input, cx| {
            input.set_value(of.pull.title.clone(), window, cx);
            input.focus(window, cx);
        });
        body.update(cx, |input, cx| input.set_value(of.body.clone(), window, cx));
        self.edit = Some((title, body));
        cx.notify();
    }

    fn read_log(&mut self, check: &PullCheck, to_claude: bool, cx: &mut Context<Self>) {
        let (Some(of), Some(job)) = (self.details.clone(), check.job.clone()) else {
            return;
        };
        let (name, url) = (check.name.clone(), check.url.clone());
        self.log = Some(Log { name: name.clone(), text: None });
        cx.notify();
        let of = (*of).clone();
        cx.spawn(async move |this, cx| {
            let about = format!("{} {}", of.pull.reference(), of.pull.title);
            let result = cx.background_spawn(async move { api::pull_job_log(&of, &job) }).await;
            this.update(cx, |this, cx| {
                // another log was asked for since
                if !this.log.as_ref().is_some_and(|log| log.name == name && log.text.is_none()) {
                    return;
                }
                let shown = match result {
                    Ok(text) => {
                        if to_claude {
                            let part = api::failing_part(&text, LOG_LINES);
                            let text = format!("# Log of the check \"{name}\" of {about}\n\n{url}\n\n```\n{part}\n```\n");
                            cx.emit(PullViewEvent::AddToClaude(vec![Capture::Text { name: format!("Check {}.md", file_safe(&name)), text }]));
                        }
                        let lines: Vec<SharedString> = text.lines().map(|l| SharedString::from(l.to_string())).collect();
                        // what went wrong is near the end
                        this.log_scroll.scroll_to_item(lines.len().saturating_sub(1), ScrollStrategy::Bottom);
                        Ok(Rc::new(lines))
                    }
                    Err(error) => Err(error.into()),
                };
                if let Some(log) = &mut this.log {
                    log.text = Some(shown);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn threads_to_claude(&self, ids: &[String], cx: &mut Context<Self>) {
        let Some(of) = &self.details else {
            return;
        };
        let threads: Vec<&PullThread> = of.threads.iter().filter(|t| ids.contains(&t.id)).collect();
        if threads.is_empty() {
            return;
        }
        let text = api::threads_text(of, &threads);
        cx.emit(PullViewEvent::AddToClaude(vec![Capture::Text { name: format!("Review comments {}.md", self.number), text }]));
    }

    /// A brief for a first review: what it is and which commits to look at.
    fn review_with_claude(&self, cx: &mut Context<Self>) {
        let (Some(of), Some(changes)) = (&self.details, &self.changes) else {
            return;
        };
        let threads: Vec<&PullThread> = of.threads.iter().collect();
        let text = format!(
            "# Review this {noun}: {reference} {title}\n\nRepository: `{dir}`\nIts changes: `git diff {base} {head}` in that folder ({files} files). \
             The files on disk may be on another branch; `git show {head}:<path>` has the version under review.\n\n\
             Look for bugs, missing cases and risks, most important first, each with its file and line. Do not change files and do not post anything.\n\n\
             ## Its description\n\n{body}\n\n{threads}",
            noun = api::pull_noun(of.pull.forge),
            reference = of.pull.reference(),
            title = of.pull.title,
            dir = self.repo.dir.display(),
            base = changes.base,
            head = changes.head,
            files = changes.files.len(),
            body = of.body.trim(),
            threads = api::threads_text(of, &threads),
        );
        cx.emit(PullViewEvent::AddToClaude(vec![Capture::Text { name: format!("Review {}.md", self.number), text }]));
    }

    /// The diff's name of the file a thread is about: a host may use the old name of a rename.
    fn diff_path(&self, path: &str) -> Option<String> {
        let files = &self.changes.as_ref()?.files;
        let file = files.iter().find(|f| f.path == path).or(files.iter().find(|f| f.old_path.as_deref() == Some(path)))?;
        Some(file.path.clone())
    }

    fn show_line(&mut self, path: &str, side: LineSide, line: Option<usize>, cx: &mut Context<Self>) {
        let Some(path) = self.diff_path(path) else {
            return;
        };
        self.page = Page::Files;
        self.diff.update(cx, |diff, cx| {
            diff.set_file_collapsed(&path, false, cx);
            match line {
                Some(line) => diff.scroll_to_line(DiffLinePosition::new(path, diff_side(side), line), cx),
                None => diff.scroll_to_file(&path, cx),
            }
        });
        cx.notify();
    }

    /// Opens the versions of a changed picture: the diff here is of text.
    fn show_picture(&mut self, path: String, old_path: Option<String>, cx: &mut Context<Self>) {
        let Some(changes) = &self.changes else {
            return;
        };
        cx.emit(PullViewEvent::OpenDiff(DiffSource {
            repo: self.repo.clone(),
            left: Version::Rev(changes.base.clone()),
            right: Version::Rev(changes.head.clone()),
            left_path: old_path.filter(|old| *old != path),
            path,
        }));
    }

    fn set_mode(&mut self, mode: DiffMode, cx: &mut Context<Self>) {
        self.mode = mode;
        self.diff.update(cx, |diff, cx| diff.set_mode(mode, cx));
        cx.notify();
    }

    /// The Markdown view of a text, kept as long as the text is the same.
    fn markdown(&mut self, id: &str, text: &str, cx: &mut Context<Self>) -> AnyElement {
        let known = self.texts.get(id).filter(|(old, _)| old == text).map(|(_, state)| state.clone());
        let state = known.unwrap_or_else(|| {
            let shown = tandom_core::weblinks::linkify_markdown(text);
            let state = cx.new(|cx| TextViewState::markdown(&shown, cx));
            self.texts.insert(id.to_string(), (text.to_string(), state.clone()));
            state
        });
        let view = cx.weak_entity();
        div()
            .w_full()
            .min_w_0()
            .child(with_diagrams(TextView::new(&state), id.to_string()).selectable(true).on_link_click(move |url, _, window, cx| {
                if url.starts_with("http://") || url.starts_with("https://") {
                    let url = url.to_string();
                    view.update(cx, |_, cx| cx.emit(PullViewEvent::OpenUrl(url))).ok();
                } else {
                    ui::open_external(url, window, cx);
                }
            }))
            .into_any_element()
    }

    // ----- drawing ----------------------------------------------------------------------------------

    /// A field with its buttons: Send, Cancel.
    fn render_composer(&self, target: Target, send: &'static str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let composer = self.composers.get(&target)?;
        let accent = theme::active_accent(cx).color();
        let empty = composer.input.read(cx).value().trim().is_empty();
        let disabled = empty || self.busy.is_some();
        let name = target_id(&target);
        let (sent, dropped, entered) = (target.clone(), target.clone(), target);
        Some(
            div()
                // before the text box sees it: that puts a new line at the cursor
                .capture_action(cx.listener(move |this, enter: &Enter, _, cx| {
                    if enter.secondary {
                        cx.stop_propagation();
                        this.send(entered.clone(), cx);
                    }
                }))
                .flex()
                .flex_col()
                .gap(px(6.))
                .w_full()
                .child(ui::clickable(SharedString::from(format!("pull-text-{name}"))).child(Textarea::new(&composer.input).aria_label("Comment").text_size(theme::font_size()).bg(theme::input_bg()).disabled(self.busy.is_some())))
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(6.))
                        .child(ui::small_button(SharedString::from(format!("pull-cancel-{name}")), "Cancel").on_click(cx.listener(move |this, _, _, cx| {
                            this.composers.remove(&dropped);
                            cx.notify();
                        })))
                        .child(
                            ui::button(SharedString::from(format!("pull-send-{name}")), send, ui::ButtonKind::Primary(accent), disabled)
                                .h(px(24.))
                                .when(!disabled, |b| b.on_click(cx.listener(move |this, _, _, cx| this.send(sent.clone(), cx)))),
                        ),
                )
                .into_any_element(),
        )
    }

    /// A thread as a card: in the conversation (`in_diff` false, with where it is) or under its line.
    fn render_thread(&mut self, ix: usize, in_diff: bool, cx: &mut Context<Self>) -> AnyElement {
        let Some(thread) = self.details.as_ref().and_then(|of| of.threads.get(ix)).cloned() else {
            return div().into_any_element();
        };
        let where_ = if in_diff { "line" } else { "talk" };
        let id = |what: &str| SharedString::from(format!("pull-{what}-{where_}-{ix}"));
        let folded = thread.resolved && !self.unfolded.contains(&thread.id);
        let now = (api::history_now() / 1000) as i64;
        let place = thread.place.clone().map(|place| {
            let name = match place.line {
                Some(line) => format!("{}:{line}", place.path),
                None => place.path.clone(),
            };
            (name, place)
        });

        let has_head = thread.resolved || (!in_diff && thread.place.is_some());
        let toggled = thread.id.clone();
        let first = thread.comments.first().map(|c| c.body.lines().next().unwrap_or_default().to_string()).unwrap_or_default();
        let head = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(32.))
            .px(px(12.))
            .text_size(theme::font_small())
            .when(!folded, |row| row.border_b_1().border_color(theme::border_input()))
            .when(thread.resolved, |row| row.child(ui::glyph(assets::ICON_CHECK, px(13.), theme::green_text())))
            .when_some(place.filter(|_| !in_diff), |row, (name, place)| {
                row.child(
                    ui::clickable(id("place"))
                        .min_w_0()
                        .truncate()
                        .cursor_pointer()
                        .text_color(theme::blue_text())
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(name)
                        .on_click(cx.listener(move |this, _, _, cx| this.show_line(&place.path, place.side, place.line, cx))),
                )
                .when(place.outdated, |row| row.child(div().flex_none().text_color(theme::amber_text()).child("Outdated")))
            })
            .child(div().flex_1().min_w_0().truncate().text_color(theme::muted()).when(folded, |text| text.child(first)))
            .when(thread.resolved, |row| {
                row.child(div().flex_none().text_color(theme::muted()).child("Resolved")).child(
                    quiet_icon(id("fold"), if folded { assets::ICON_CHEVRON_RIGHT } else { assets::ICON_CHEVRON_DOWN })
                        .mr(px(-6.))
                        .explain(if folded { "Show" } else { "Hide" })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.unfolded.remove(&toggled) {
                                this.unfolded.insert(toggled.clone());
                            }
                            cx.notify();
                        })),
                )
            });

        // under its line the card has to stand out from the code
        let card = card()
            .when(in_diff, |card| card.bg(theme::input_bg()))
            .font_family(cx.theme().font_family.clone())
            .text_size(theme::font_size())
            .when(has_head, |card| card.child(head));
        if folded {
            return card.into_any_element();
        }
        let mut talk = div().flex().flex_col().gap(px(12.)).min_w_0().px(px(12.)).pt(px(12.)).pb(px(8.));
        for comment in &thread.comments {
            let age = comment.time.map(|time| api::age(time, now)).unwrap_or_default();
            let text = self.markdown(&format!("{where_}:{}:{}", thread.id, comment.id), &comment.body, cx);
            talk = talk.child(
                div().flex().gap(px(10.)).min_w_0().child(avatar(&comment.author)).child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .min_w_0()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(div().font_weight(FontWeight::SEMIBOLD).child(comment.author.clone()))
                                .child(div().text_size(theme::font_small()).text_color(theme::muted()).child(age)),
                        )
                        .child(text),
                ),
            );
        }
        let target = Target::Thread(thread.id.clone());
        let composer = self.render_composer(target.clone(), "Reply", cx);
        let writing = composer.is_some();
        let busy = self.busy.is_some();
        let actions = div()
            .flex()
            .flex_wrap()
            .gap(px(2.))
            // the labels line up with the text of the comments
            .pl(px(23.))
            .when(thread.reply_to.is_some() && !writing, |row| {
                row.child(quiet_button(id("reply"), "Reply").on_click(cx.listener(move |this, _, window, cx| this.compose(target.clone(), window, cx))))
            })
            .when(thread.resolvable, |row| {
                let (thread_id, resolved) = (thread.id.clone(), !thread.resolved);
                row.child(quiet_button(id("resolve"), if resolved { "Resolve" } else { "Open again" }).when(busy, |b| b.opacity(0.45)).when(!busy, |b| {
                    b.on_click(cx.listener(move |this, _, _, cx| {
                        this.run("Saving…", PullAction::Resolve { thread: thread_id.clone(), resolved }, None, cx);
                    }))
                }))
            })
            .child(div().flex_1())
            .child({
                let ids = vec![thread.id.clone()];
                quiet_button(id("claude"), "Add to Claude").on_click(cx.listener(move |this, _, _, cx| this.threads_to_claude(&ids, cx)))
            });
        card.child(talk.children(composer).child(actions)).into_any_element()
    }

    /// Its title with the way to its web page, where it goes, and whose turn it is.
    fn render_header(&self, of: &PullDetails, cx: &mut Context<Self>) -> impl IntoElement {
        let (state, color) = state_pill(of.pull.state);
        let mono = cx.theme().mono_font_family.clone();
        let branch = |name: &str| div().min_w_0().truncate().font_family(mono.clone()).text_color(theme::text_soft()).child(name.to_string());
        // the pill says so for a draft
        let blocked = of.merging.blocked.clone().filter(|_| of.pull.state == PrState::Open && !of.merging.auto_on);
        let blocked = if of.merging.auto_on && of.pull.is_open() { Some("Merges by itself when it can".to_string()) } else { blocked };
        div()
            .flex()
            .flex_none()
            .flex_col()
            .gap(px(8.))
            .px(px(20.))
            .pt(px(16.))
            .pb(px(12.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w(px(220.))
                            .items_center()
                            .gap(px(8.))
                            .child(div().min_w_0().truncate().text_size(px(18.)).line_height(px(24.)).font_weight(FontWeight::SEMIBOLD).child(of.pull.title.clone()))
                            .child(div().flex_none().text_size(px(18.)).line_height(px(24.)).text_color(theme::muted()).child(of.pull.reference())),
                    )
                    .child(self.render_actions(of, cx)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_size(theme::font_small())
                    .text_color(theme::muted())
                    .child(div().flex().flex_none().items_center().h(px(18.)).px(px(7.)).rounded(px(9.)).bg(color.opacity(0.18)).text_size(theme::font_tiny()).font_weight(FontWeight::MEDIUM).text_color(color).child(state))
                    .child(branch(&of.source_branch))
                    .child(div().flex_none().child(ui::glyph(assets::ICON_ARROW_RIGHT, px(12.), theme::muted())))
                    .child(branch(&of.pull.base).flex_none().max_w(px(160.)))
                    .children(blocked.map(|why| div().min_w_0().truncate().text_color(theme::amber_text()).child(why))),
            )
            .child(self.render_people(of, cx))
    }

    /// The main thing to do with it now, then what else is often done; the rest is in the menu.
    fn render_actions(&self, of: &PullDetails, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let busy = self.busy.is_some();
        let open = of.pull.is_open();
        let draft = of.pull.state == PrState::Draft;
        // of someone else: the review comes first, merging is not the main action yet
        let to_review = open && !of.mine && !of.approved_by_me;
        let main = |id: &'static str, label: &'static str, primary: bool| {
            ui::button(id, label, if primary { ui::ButtonKind::Primary(accent) } else { ui::ButtonKind::Secondary }, busy)
        };
        let act = |id: &'static str, label: &'static str, primary: bool, doing: &'static str, action: PullAction, cx: &mut Context<Self>| {
            main(id, label, primary).when(!busy, |b| b.on_click(cx.listener(move |this, _, _, cx| this.run(doing, action.clone(), None, cx))))
        };

        let view = cx.entity();
        let (mine, checked_out, can_unapprove, auto_on) = (of.mine, self.checked_out, of.can_unapprove(), of.merging.auto_on);
        let can_review = self.changes.is_some();
        let waiting: Vec<String> = of.threads.iter().filter(|t| t.resolvable && !t.resolved).map(|t| t.id.clone()).collect();
        let (labels, split) = (of.supports(PickKind::Labels), self.mode == DiffMode::Split);
        let close = if of.pull.forge == Forge::Bitbucket { "Decline…" } else { "Close…" };
        let link = of.pull.url.clone();
        let more = ui::MenuTrigger(quiet_icon("pull-more", assets::ICON_MORE).opens_popover().explain("More")).dropdown_menu_with_anchor(
            Anchor::TopRight,
            move |menu, window, _| {
                let item = |label: &str, run: MenuAction| {
                    PopupMenuItem::new(label.to_string()).on_click(window.listener_for(&view, move |this: &mut PullView, _, window, cx| run(this, window, cx)))
                };
                let act = |label: &str, doing: &'static str, action: PullAction| item(label, Box::new(move |this, _, cx| this.run(doing, action.clone(), None, cx))).disabled(busy);
                let (link, waiting) = (link.clone(), waiting.clone());
                menu.min_w(px(210.))
                    .item(item("Review with Claude", Box::new(|this, _, cx| this.review_with_claude(cx))).disabled(!can_review))
                    .when(!checked_out && open, |menu| menu.item(item("Check out in a worktree", Box::new(|_, _, cx| cx.emit(PullViewEvent::CheckOut)))))
                    .when(!waiting.is_empty(), |menu| menu.item(item("Add open comments to Claude", Box::new(move |this, _, cx| this.threads_to_claude(&waiting, cx)))))
                    .separator()
                    .item(item(
                        if split { "Show changes in one column" } else { "Show changes side by side" },
                        Box::new(move |this, _, cx| this.set_mode(if split { DiffMode::Unified } else { DiffMode::Split }, cx)),
                    ))
                    .when(labels, |menu| menu.item(item("Labels…", Box::new(|_, _, cx| cx.emit(PullViewEvent::Pick(PickKind::Labels))))))
                    .item(item("Copy link", Box::new(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(link.clone())))))
                    .when(open, |menu| {
                        menu.separator()
                            .when(mine && !draft, |menu| menu.item(act("Back to draft", "Saving…", PullAction::SetDraft(true))))
                            .when(can_unapprove, |menu| menu.item(act("Take approval back", "Saving…", PullAction::Unapprove)))
                            .when(auto_on, |menu| menu.item(act("Cancel auto-merge", "Saving…", PullAction::CancelAutoMerge)))
                            .item(item(close, Box::new(|this, window, cx| this.confirm_close(window, cx))).disabled(busy))
                    })
            },
        );

        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .when(open && !of.mine, |row| {
                row.child(main("pull-request-changes", "Request changes…", false).when(!busy, |b| {
                    b.on_click(cx.listener(|this, _, window, cx| {
                        this.page = Page::Comments;
                        this.compose(Target::RequestChanges, window, cx);
                        this.scroll.scroll_to_bottom();
                    }))
                }))
            })
            .when(to_review, |row| row.child(act("pull-approve", "Approve", true, "Approving…", PullAction::Approve, cx)))
            .when(draft, |row| row.child(act("pull-ready", "Ready for review", of.mine, "Saving…", PullAction::SetDraft(false), cx)))
            .when(of.can_reopen(), |row| row.child(act("pull-reopen", "Open again", false, "Opening…", PullAction::Reopen, cx)))
            .when(open, |row| row.child(main("pull-merge", "Merge…", !to_review && !draft && of.pull.checks != PullChecks::Failing).when(!busy, |b| b.on_click(cx.listener(|_, _, _, cx| cx.emit(PullViewEvent::Merge))))))
            .child({
                let (url, host) = (of.pull.url.clone(), of.pull.forge.label());
                quiet_icon("pull-web", assets::ICON_EXTERNAL)
                    .explain(format!("Open on {host}"))
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(PullViewEvent::OpenUrl(url.clone()))))
            })
            .child(more)
    }

    /// What is being done now, or how the last action went.
    fn render_notice(&self) -> Option<AnyElement> {
        let (text, color) = match (&self.busy, &self.notice, &self.error) {
            (Some(doing), ..) => (doing.clone(), theme::muted()),
            (_, Some((text, true)), _) => (text.clone(), theme::red_text()),
            (_, _, Some(error)) => (error.clone(), theme::red_text()),
            (_, Some((text, false)), _) => (text.clone(), theme::green_text()),
            _ => return None,
        };
        let row = div().id("pull-notice").test_support().flex_none().px(px(16.)).py(px(6.)).border_b_1().border_color(theme::border());
        let row = row.text_size(theme::font_small());
        Some(if self.busy.is_some() { row.child(ui::working_line(text, color)) } else { row.text_color(color).child(text) }.into_any_element())
    }

    /// The first failing check, with its log one click away; the Checks page has them all.
    fn render_failing(&self, of: &PullDetails, cx: &mut Context<Self>) -> Option<AnyElement> {
        let failing: Vec<&PullCheck> = of.checks.iter().filter(|c| c.state == PullChecks::Failing).collect();
        let first = failing.iter().find(|c| c.job.is_some()).or(failing.first()).copied().filter(|_| of.pull.is_open() && self.page != Page::Checks)?;
        let (read, claude) = (first.clone(), first.clone());
        let more = if failing.len() > 1 { format!("failed, and {} more", failing.len() - 1) } else { "failed".to_string() };
        let row = div()
            .id("pull-failing")
            .test_support()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .mx(px(20.))
            .mb(px(6.))
            .h(px(42.))
            .pl(px(12.))
            .pr(px(6.))
            .rounded(theme::radius_panel())
            .bg(theme::red_text().opacity(0.14))
            .child(ui::status(ui::Status::Failed, px(14.)))
            .child(div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(first.name.clone()))
            .child(div().flex_none().child(more))
            .child(div().flex_1())
            .when(first.job.is_some(), |row| {
                row.child(quiet_button("pull-failing-log", "Read the log").h(px(28.)).px(px(12.)).text_size(theme::font_size()).font_weight(FontWeight::MEDIUM).on_click(cx.listener(move |this, _, _, cx| {
                    this.page = Page::Checks;
                    this.read_log(&read, false, cx);
                })))
                .child(ui::fade("pull-failing-claude", theme::red_text().opacity(0.2), theme::red_text().opacity(0.3))
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(28.))
                    .px(px(12.))
                    .rounded(theme::radius())
                    .cursor_pointer()
                    .font_weight(FontWeight::MEDIUM)
                    .child("Fix with Claude").on_click(cx.listener(move |this, _, _, cx| {
                    this.page = Page::Checks;
                    this.read_log(&claude, true, cx);
                })))
            });
        Some(row.into_any_element())
    }

    fn confirm_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(of) = self.details.clone() else {
            return;
        };
        let decline = of.pull.forge == Forge::Bitbucket;
        let word = if decline { "Decline" } else { "Close" };
        let text = if decline { "Bitbucket can not open a declined pull request again. Its branch stays." } else { "Nothing is merged, and its branch stays. You can open it again later." };
        let view = cx.weak_entity();
        ui::confirm(format!("{word} {}", of.pull.reference()), text, "pull-close-cancel")
            .action("pull-close-confirm", word, ui::ButtonKind::Danger, move |_, cx| {
                view.update(cx, |this, cx| this.run("Closing…", PullAction::Close, None, cx)).ok();
            })
            .open(window, cx);
    }

    /// The pages, as tabs with a line under the open one.
    fn render_pages(&self, of: &PullDetails, cx: &mut Context<Self>) -> impl IntoElement {
        let files = self.changes.as_ref().map(|c| c.files.len());
        let failing = of.checks.iter().filter(|c| c.state == PullChecks::Failing).count();
        let open = of.unresolved();
        let tab = |id: &'static str, page: Page, label: &'static str, count: Option<(String, Hsla)>, cx: &mut Context<Self>| {
            let on = self.page == page;
            ui::clickable(id)
                .tab(label, on)
                .flex()
                .flex_none()
                .items_center()
                .gap(px(7.))
                .h(px(38.))
                .px(px(4.))
                .cursor_pointer()
                .border_b_2()
                .border_color(if on { theme::text() } else { gpui::transparent_black() })
                .text_color(if on { theme::text() } else { theme::muted() })
                .when(on, |t| t.font_weight(FontWeight::SEMIBOLD))
                .when(!on, |t| t.hover(|s| s.text_color(theme::text())))
                .child(label)
                .when_some(count, |tab, (count, color)| tab.child(div().font_weight(FontWeight::NORMAL).text_size(theme::font_small()).text_color(color).child(count)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.page = page;
                    cx.notify();
                }))
        };
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(px(18.))
            .px(px(20.))
            .border_b_1()
            .border_color(theme::border())
            .child(tab("pull-page-files", Page::Files, "Changes", files.map(|n| (n.to_string(), theme::muted())), cx))
            .child(tab("pull-page-talk", Page::Comments, "Comments", (open > 0).then(|| (format!("{open} open"), theme::muted())), cx))
            .when(!of.checks.is_empty(), |row| {
                let count = if failing > 0 { (format!("{failing} failed"), theme::red_text()) } else { (of.checks.len().to_string(), theme::muted()) };
                row.child(tab("pull-page-checks", Page::Checks, "Checks", Some(count), cx))
            })
            .child(div().flex_1())
            .child(
                ui::fade_row("pull-reload", theme::hover())
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(26.))
                    .rounded(theme::radius())
                    .cursor_pointer()
                    .explain("Refresh")
                    .child(self.spin.icon("pull-reload-spin", ui::glyph(assets::ICON_RELOAD, px(14.), theme::muted()), cx))
                    .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
            )
    }

    fn render_comments(&mut self, of: &PullDetails, cx: &mut Context<Self>) -> AnyElement {
        let accent = theme::active_accent(cx).color();
        let busy = self.busy.is_some();
        let editing = self.edit.is_some();
        let description = match &self.edit {
            Some((title, body)) => {
                let (title_state, body_state) = (title.clone(), body.clone());
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(Input::new(title).text_size(theme::font_size()).bg(theme::input_bg()).id("pull-edit-title").aria_label("Title").disabled(busy))
                    .child(ui::clickable("pull-edit-body").child(Textarea::new(body).aria_label("Description").text_size(theme::font_size()).bg(theme::input_bg()).disabled(busy)))
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(6.))
                            .child(ui::small_button("pull-edit-cancel", "Cancel").on_click(cx.listener(|this, _, _, cx| {
                                this.edit = None;
                                cx.notify();
                            })))
                            .child(ui::button("pull-edit-save", "Save", ui::ButtonKind::Primary(accent), busy).h(px(24.)).when(!busy, |b| {
                                b.on_click(cx.listener(move |this, _, _, cx| {
                                    let title = title_state.read(cx).value().to_string();
                                    let body = body_state.read(cx).value().to_string();
                                    this.run("Saving…", PullAction::Edit { title, body }, Some(Sent::Edit), cx);
                                }))
                            })),
                    )
                    .into_any_element()
            }
            None if of.body.trim().is_empty() => div().text_color(theme::muted()).child("No description.").into_any_element(),
            None => self.markdown("description", &of.body, cx),
        };

        let threads: Vec<AnyElement> = (0..of.threads.len()).map(|ix| self.render_thread(ix, false, cx)).collect();
        let changes_text = self.render_composer(Target::RequestChanges, "Request changes", cx);
        let comment = self.render_composer(Target::General, "Comment", cx);
        let writing = comment.is_some();
        let part = || div().flex().flex_col().gap(px(8.)).min_w_0();

        let main = div()
            .w_full()
            .max_w(px(860.))
            .flex()
            .flex_col()
            .gap(px(20.))
            .child(
                part()
                    .child(div().flex().items_center().h(px(24.)).child(heading("Description")).child(div().flex_1()).when(!editing, |row| {
                        row.child(
                            quiet_icon("pull-edit", assets::ICON_PENCIL)
                                .explain("Edit the title and description")
                                .on_click(cx.listener(|this, _, window, cx| this.start_edit(window, cx))),
                        )
                    }))
                    .child(description),
            )
            .child(
                part()
                    .child(heading("Comments"))
                    .children(threads)
                    .children(changes_text)
                    .children(comment)
                    // looks like the field it turns into
                    .when(!writing, |col| {
                        col.child(
                            ui::clickable("pull-comment")
                                .flex()
                                .items_center()
                                .h(px(34.))
                                .px(px(12.))
                                .rounded(theme::radius())
                                .border_1()
                                .border_color(theme::border_input())
                                .bg(theme::input_bg())
                                .text_color(theme::muted())
                                .cursor_text()
                                .hover(|s| s.border_color(theme::border_popover()))
                                .child("Write a comment…")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.compose(Target::General, window, cx);
                                    this.scroll.scroll_to_bottom();
                                })),
                        )
                    }),
            );

        div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .id("pull-talk")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(div().p(px(16.)).child(main)),
            )
            .child(ui::scrollbar(&self.scroll, true))
            .into_any_element()
    }

    /// The reviewers with what they said, and the assignees, on one line.
    fn render_people(&self, of: &PullDetails, cx: &mut Context<Self>) -> impl IntoElement {
        let person = |id: ElementId, name: &str, said: Option<(&'static str, AnyElement)>| {
            ui::clickable(id)
                .flex()
                .flex_none()
                .items_center()
                .gap(px(7.))
                .child(avatar(name))
                .child(div().text_size(theme::font_size()).text_color(theme::text()).child(name.to_string()))
                .when_some(said, |row, (said, mark)| row.child(mark).child(div().text_color(theme::muted()).child(said)))
        };
        let group = |id: &'static str, title: &'static str, kind: PickKind, people: Vec<AnyElement>, cx: &mut Context<Self>| {
            let none = people.is_empty();
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x(px(20.))
                .children(people)
                .child(
                    quiet_button(id, if none { format!("Add {title}…") } else { format!("Edit {title}…") })
                        .when(none, |button| button.ml(px(-7.)))
                        .font_weight(FontWeight::MEDIUM)
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(PullViewEvent::Pick(kind)))),
                )
        };
        let reviewers = of
            .reviewers
            .iter()
            .enumerate()
            .map(|(ix, reviewer)| {
                let said = match reviewer.state {
                    ReviewerState::Waiting => ("No answer yet", ui::status(ui::Status::Idle, px(12.)).into_any_element()),
                    ReviewerState::Commented => ("Commented", ui::glyph(assets::ICON_CHAT, px(12.), theme::muted()).into_any_element()),
                    ReviewerState::Approved => ("Approved", ui::status(ui::Status::Done, px(12.)).into_any_element()),
                    ReviewerState::ChangesRequested => ("Wants changes", ui::status(ui::Status::NeedsYou, px(12.)).into_any_element()),
                };
                person(ui::eid("pull-reviewer", ix), &reviewer.person.name, Some(said)).into_any_element()
            })
            .collect();
        let assignees = of.assignees.iter().enumerate().map(|(ix, p)| person(ui::eid("pull-assignee", ix), &p.name, None).into_any_element()).collect();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(20.))
            .text_size(theme::font_small())
            .child(group("pull-pick-reviewers", "reviewers", PickKind::Reviewers, reviewers, cx))
            .when(of.supports(PickKind::Assignees), |row| row.child(group("pull-pick-assignees", "assignees", PickKind::Assignees, assignees, cx)))
    }

    fn render_files(&mut self, of: &PullDetails, cx: &mut Context<Self>) -> AnyElement {
        let Some(changes) = self.changes.clone() else {
            let Some(text) = self.changes_error.clone() else {
                return ui::loading_area("Reading the changes…").into_any_element();
            };
            return div().flex_1().flex().items_center().justify_center().p(px(24.)).text_color(theme::muted()).child(text).into_any_element();
        };
        if changes.files.is_empty() {
            return div().flex_1().flex().items_center().justify_center().text_color(theme::muted()).child("It changes nothing.").into_any_element();
        }
        // Where each thread and each comment being written is drawn.
        let mut annotations = Vec::new();
        let mut per_file: HashMap<String, usize> = HashMap::new();
        for (ix, thread) in of.threads.iter().enumerate() {
            let Some(place) = &thread.place else {
                continue;
            };
            let Some(path) = self.diff_path(&place.path) else {
                continue;
            };
            if thread.resolvable && !thread.resolved {
                *per_file.entry(path.clone()).or_default() += 1;
            }
            let id = ElementId::NamedInteger("pull-thread".into(), ix as u64);
            match place.line {
                Some(line) => annotations.push(DiffAnnotation::line(id, DiffLinePosition::new(path, diff_side(place.side), line))),
                None if !place.outdated => annotations.push(DiffAnnotation::file(id, path)),
                None => {}
            }
        }
        let mut writing: Vec<Target> = self.composers.keys().filter(|t| matches!(t, Target::Line { .. })).cloned().collect();
        writing.sort_by_key(target_id);
        for (ix, target) in writing.iter().enumerate() {
            if let Target::Line { path, side, line, .. } = target {
                let id = ElementId::NamedInteger("pull-new".into(), ix as u64);
                annotations.push(DiffAnnotation::line(id, DiffLinePosition::new(path.clone(), diff_side(*side), *line)));
            }
        }

        let files = self.diff.read(cx).files().to_vec();
        let rows = changes.files.iter().enumerate().map(|(ix, file)| {
            let (dir, name) = file.path.rsplit_once('/').unwrap_or(("", &file.path));
            let color = match file.kind.as_str() {
                "A" => theme::green_text(),
                "D" => theme::red_text(),
                "R" => theme::violet_text(),
                _ => theme::blue_text(),
            };
            let counts = files.iter().find(|f| f.path().as_ref() == file.path).map(|f| (f.additions(), f.deletions()));
            let path = file.path.clone();
            ui::clickable(ui::eid("pull-file", ix))
                .aria_label(file.path.clone())
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(8.))
                .py(px(3.))
                .rounded(theme::radius_row())
                .cursor_pointer()
                .hover(|s| s.bg(theme::hover()))
                .child(div().flex_none().w(px(12.)).text_size(theme::font_small()).text_color(color).child(file.kind.clone()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().child(name.to_string()))
                        .when(!dir.is_empty(), |col| col.child(div().truncate().text_size(theme::font_tiny()).text_color(theme::muted()).child(dir.to_string()))),
                )
                .when_some(per_file.get(&file.path).copied(), |row, open| {
                    row.child(div().flex_none().px(px(5.)).rounded_full().bg(theme::amber_text().opacity(0.2)).text_size(theme::font_tiny()).text_color(theme::amber_text()).child(open.to_string()))
                })
                .when_some(counts, |row, (added, deleted)| {
                    row.child(
                        div()
                            .flex()
                            .flex_none()
                            .gap(px(4.))
                            .text_size(theme::font_tiny())
                            .child(div().text_color(theme::green_text()).child(format!("+{added}")))
                            .child(div().text_color(theme::red_text()).child(format!("−{deleted}"))),
                    )
                })
                .on_click(cx.listener(move |this, _, _, cx| this.show_line(&path, LineSide::New, None, cx)))
        });
        // one file needs no list
        let list = (changes.files.len() > 1 && !self.narrow.get()).then(|| {
            div()
                .relative()
                .w(px(220.))
                .flex_none()
                .h_full()
                .border_r_1()
                .border_color(theme::border())
                .child(div().id("pull-files").size_full().overflow_y_scroll().track_scroll(&self.files_scroll).p(px(4.)).children(rows))
                .child(ui::scrollbar(&self.files_scroll, true))
        });

        let mono = cx.theme().mono_font_family.clone();
        let (draw, add, show) = (cx.weak_entity(), cx.weak_entity(), cx.weak_entity());
        let diff = Diff::new(&self.diff)
            .hunk_separator(DiffHunkSeparator::Simple)
            .change_indicator(DiffChangeIndicator::Bars)
            .horizontal_scrollbar_mode(ScrollbarMode::Scrolling)
            .annotations(annotations)
            .render_header(move |file, _, _| {
                let path = file.path();
                let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
                let old = file.original_path().filter(|old| file.modified_path().is_some_and(|new| new != *old)).map(|old| format!("was {old}"));
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(8.))
                    .h(px(30.))
                    .pr(px(8.))
                    .text_size(theme::font_size())
                    .child(ui::file_icon(crate::file_icons::for_file(name)))
                    .child(div().flex_none().font_weight(FontWeight::SEMIBOLD).child(name.to_string()))
                    .child(div().flex_1().min_w_0().truncate().text_size(theme::font_small()).text_color(theme::muted()).child(old.unwrap_or_else(|| dir.to_string())))
                    .child(crate::claude_panel::line_counts(file.additions() as u32, file.deletions() as u32, &mono))
                    .when(api::is_image(std::path::Path::new(path.as_ref())), |row| {
                        let (show, path, old) = (show.clone(), path.to_string(), file.original_path().map(|old| old.to_string()));
                        row.child(quiet_button(SharedString::from(format!("pull-picture-{path}")), "View picture").on_click(move |_, _, cx| {
                            // the header folds the file
                            cx.stop_propagation();
                            show.update(cx, |this, cx| this.show_picture(path.clone(), old.clone(), cx)).ok();
                        }))
                    })
            })
            .render_annotation(move |annotation, _, cx| {
                let content = draw.update(cx, |this, cx| match annotation.id() {
                    ElementId::NamedInteger(name, ix) if name.as_ref() == "pull-thread" => this.render_thread(*ix as usize, true, cx),
                    ElementId::NamedInteger(_, ix) => match writing.get(*ix as usize) {
                        Some(target) => div()
                            .p(px(10.))
                            .rounded(theme::radius())
                            .border_1()
                            .border_color(theme::border_input())
                            .bg(theme::raised())
                            .children(this.render_composer(target.clone(), "Comment", cx))
                            .into_any_element(),
                        None => div().into_any_element(),
                    },
                    _ => div().into_any_element(),
                });
                div().w_full().max_w(px(760.)).p(px(8.)).child(content.unwrap_or_else(|_| div().into_any_element()))
            })
            .on_add_annotation(move |range, window, cx| {
                let target = line_target(range);
                add.update(cx, |this, cx| this.compose(target, window, cx)).ok();
            });
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .children(list)
            .child(div().flex_1().min_w_0().h_full().font_features(FontFeatures::disable_ligatures()).child(diff.size_full()))
            .into_any_element()
    }

    fn render_checks(&self, of: &PullDetails, cx: &mut Context<Self>) -> AnyElement {
        if of.checks.is_empty() {
            return div().flex_1().flex().items_center().justify_center().text_color(theme::muted()).child("No checks ran on its last commit.").into_any_element();
        }
        // what fails first, then what still runs
        let rank = |state| match state {
            PullChecks::Failing => 0,
            PullChecks::Pending => 1,
            PullChecks::Passing => 2,
            PullChecks::None => 3,
        };
        let mut checks: Vec<&PullCheck> = of.checks.iter().collect();
        checks.sort_by_key(|check| rank(check.state));
        let rows = checks.into_iter().enumerate().map(|(ix, check)| {
            let word = match check.state {
                PullChecks::Failing => "failed",
                PullChecks::Pending => "running",
                PullChecks::Passing => "passed",
                PullChecks::None => "skipped",
            };
            let (read, claude, url) = (check.clone(), check.clone(), check.url.clone());
            let reading = self.log.as_ref().is_some_and(|log| log.name == check.name);
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .mx(px(8.))
                .pl(px(8.))
                .pr(px(4.))
                .h(px(32.))
                .rounded(theme::radius_row())
                .when(reading, |row| row.bg(theme::raised()))
                .child(ui::status(check_status(check.state), px(13.)))
                .child(div().flex_1().min_w_0().truncate().child(check.name.clone()))
                .child(div().flex_none().text_size(theme::font_small()).text_color(check_color(check.state)).child(word))
                .when(check.job.is_some(), |row| {
                    row.child(quiet_button(ui::eid("pull-log", ix), "Log").on_click(cx.listener(move |this, _, _, cx| this.read_log(&read, false, cx))))
                        .when(check.state == PullChecks::Failing, |row| {
                            row.child(quiet_button(ui::eid("pull-log-claude", ix), "Add to Claude").on_click(cx.listener(move |this, _, _, cx| this.read_log(&claude, true, cx))))
                        })
                })
                .when(!url.is_empty(), |row| {
                    row.child(
                        quiet_icon(ui::eid("pull-check-web", ix), assets::ICON_EXTERNAL)
                            .explain("Open its web page")
                            .on_click(cx.listener(move |_, _, _, cx| cx.emit(PullViewEvent::OpenUrl(url.clone())))),
                    )
                })
        });
        let list = div().id("pull-checks").py(px(8.)).overflow_y_scroll().children(rows);
        let Some(log) = &self.log else {
            return div().flex_1().min_h_0().flex().flex_col().child(list.flex_1().min_h_0()).into_any_element();
        };
        let mono = cx.theme().mono_font_family.clone();
        let body = match &log.text {
            None => div().p(px(16.)).child(ui::loading("Reading the log…")).into_any_element(),
            Some(Err(error)) => div().p(px(16.)).child(ui::error_text(error.clone())).into_any_element(),
            Some(Ok(lines)) => {
                let shown = lines.clone();
                div()
                    .relative()
                    .size_full()
                    .child(
                        uniform_list("pull-log-lines", lines.len(), move |range, _, _| {
                            range
                                .map(|ix| {
                                    let line = shown[ix].clone();
                                    let wrong = line.contains("##[error]") || line.starts_with("ERROR");
                                    div()
                                        .px(px(16.))
                                        .whitespace_nowrap()
                                        .when(wrong, |row| row.text_color(theme::red_text()))
                                        // an empty line keeps its height
                                        .child(if line.is_empty() { " ".into() } else { line })
                                })
                                .collect::<Vec<_>>()
                        })
                        .track_scroll(&self.log_scroll)
                        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                        .size_full(),
                    )
                    .child(ui::scrollbar(&self.log_scroll, true))
                    .into_any_element()
            }
        };
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(list.max_h(relative(0.4)).flex_none())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .px(px(16.))
                    .py(px(4.))
                    .border_t_1()
                    .border_b_1()
                    .border_color(theme::border())
                    .child(div().flex_1().min_w_0().truncate().text_color(theme::text_soft()).child(format!("Log of {}", log.name)))
                    .child(quiet_icon("pull-log-close", assets::ICON_CLOSE).on_click(cx.listener(|this, _, _, cx| {
                        this.log = None;
                        cx.notify();
                    }))),
            )
            .child(div().flex_1().min_h_0().bg(theme::input_bg()).font_family(mono).text_size(theme::font_small()).font_features(FontFeatures::disable_ligatures()).child(body))
            .into_any_element()
    }
}

/// What was being written when an action went out: it closes when the host took it.
pub enum Sent {
    #[allow(private_interfaces)]
    Composer(Target),
    Edit,
}

fn diff_side(side: LineSide) -> DiffSide {
    match side {
        LineSide::Old => DiffSide::Original,
        LineSide::New => DiffSide::Modified,
    }
}

/// The lines a comment is asked for. A selection over both sides is about its last line: a host
/// takes a range on one side only.
fn line_target(range: &DiffLineRange) -> Target {
    let side = if range.end_side() == DiffSide::Original { LineSide::Old } else { LineSide::New };
    let (line, start) = if range.side() == range.end_side() { (range.start().max(range.end()), range.start().min(range.end())) } else { (range.end(), range.end()) };
    Target::Line { path: range.path().to_string(), side, line, start }
}

/// A name for the elements of a target, the same on every render.
fn target_id(target: &Target) -> String {
    match target {
        Target::General => "general".into(),
        Target::RequestChanges => "changes".into(),
        Target::Thread(id) => format!("thread-{id}"),
        Target::Line { path, side, line, start } => format!("line-{path}-{side:?}-{line:06}-{start:06}"),
    }
}

/// A check's name as part of a file name.
fn file_safe(name: &str) -> String {
    let safe: String = name.chars().map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ' ') { c } else { '-' }).collect();
    safe.chars().take(60).collect()
}

impl Render for PullView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let base = div().id("pull-view").track_focus(&self.focus).size_full().flex().flex_col().bg(theme::panel());
        let Some(of) = self.details.clone() else {
            let text = match &self.error {
                Some(error) => div().flex().flex_col().items_center().gap(px(10.)).child(ui::error_text(error.clone())).child(
                    ui::small_button("pull-retry", "Try again").on_click(cx.listener(|this, _, _, cx| {
                        this.error = None;
                        this.reload(cx);
                    })),
                ),
                None => div().child(ui::loading("Reading it…")),
            };
            return base.child(div().flex_1().flex().items_center().justify_center().p(px(24.)).child(text));
        };
        let page = match self.page {
            Page::Comments => self.render_comments(&of, cx),
            Page::Files => self.render_files(&of, cx),
            Page::Checks => self.render_checks(&of, cx),
        };
        let (view, narrow) = (cx.entity_id(), self.narrow.clone());
        let measure = canvas(
            move |bounds, _, cx| {
                let now = bounds.size.width < px(LIST_FROM);
                if narrow.replace(now) != now {
                    cx.notify(view);
                }
            },
            |_, _, _, _| {},
        );
        base.relative().child(measure.absolute().top_0().left_0().size_full()).child(self.render_header(&of, cx)).children(self.render_failing(&of, cx)).child(self.render_pages(&of, cx)).children(self.render_notice()).child(page)
    }
}

#[cfg(test)]
mod tests {
    use super::{file_safe, line_target, LineSide, Target};
    use gpui_kit::component::diff::{DiffLineRange, DiffSide};

    #[test]
    fn a_selection_becomes_the_lines_a_host_takes() {
        // selected upwards
        let up = DiffLineRange::new("a.php", DiffSide::Modified, 9, 7);
        assert_eq!(line_target(&up), Target::Line { path: "a.php".into(), side: LineSide::New, line: 9, start: 7 });
        let across = DiffLineRange::new("a.php", DiffSide::Original, 3, 8).with_end_side(DiffSide::Modified);
        assert_eq!(line_target(&across), Target::Line { path: "a.php".into(), side: LineSide::New, line: 8, start: 8 });
    }

    #[test]
    fn check_names_are_no_paths() {
        assert_eq!(file_safe("CI / test (ubuntu)"), "CI - test -ubuntu-");
    }
}
