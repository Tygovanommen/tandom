//! One pull request (merge request on GitLab) as an editor tab: the conversation with its
//! description, people and threads; the changed files as one diff with the threads under their
//! lines; and the checks with their logs. Everything that is done on the host's page can be done
//! here: answer, resolve, approve, request changes, edit, and (through the shell's dialog) merge.
//!
//! What it shows comes from `tandom_core::review`. Every action is one `PullAction`; when it is
//! done the request is read again, so the tab always shows what the host says, not what was
//! hoped for. A text being written stays until the host took it.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui_kit::component::diff::{
    Diff, DiffAnnotation, DiffChangeIndicator, DiffFile, DiffHunkSeparator, DiffLinePosition, DiffLineRange, DiffMode, DiffSide, DiffState,
};
use gpui_kit::component::input::{Enter, Input, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollbarMode;
use gpui_kit::component::text::{TextView, TextViewState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{
    self, Forge, LineSide, NewLineComment, PickKind, PrState, PullAction, PullChanges, PullCheck, PullChecks, PullDetails, PullThread, ReviewerState,
};

use crate::claude_contract::Capture;
use crate::file_tree::RepoRoot;
use crate::theme::px;
use crate::{assets, theme, ui};

/// Unchanged lines kept around a change; the rest is folded.
const CONTEXT: usize = 4;
/// Lines of a log that go to Claude.
const LOG_LINES: usize = 400;

pub enum PullViewEvent {
    OpenUrl(String),
    AddToClaude(Vec<Capture>),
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
    Conversation,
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
}

impl EventEmitter<PullViewEvent> for PullView {}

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
            page: Page::Conversation,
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
            .child(TextView::new(&state).selectable(true).on_link_click(move |url, _, window, cx| {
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
                .child(ui::clickable(SharedString::from(format!("pull-text-{name}"))).child(Textarea::new(&composer.input).disabled(self.busy.is_some())))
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

        let head = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(theme::font_small())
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
            .when(thread.resolved, |row| {
                let toggled = thread.id.clone();
                row.child(div().flex_none().text_color(theme::green_text()).child("Resolved")).child(
                    ui::small_button(id("fold"), if folded { "Show" } else { "Hide" }).on_click(cx.listener(move |this, _, _, cx| {
                        if !this.unfolded.remove(&toggled) {
                            this.unfolded.insert(toggled.clone());
                        }
                        cx.notify();
                    })),
                )
            });
        let has_head = thread.resolved || (!in_diff && thread.place.is_some());

        let mut card = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .w_full()
            .min_w_0()
            .p(px(12.))
            .rounded(theme::radius())
            .border_1()
            .border_color(theme::border_input())
            .bg(theme::raised())
            .font_family(cx.theme().font_family.clone())
            .text_size(theme::font_size())
            .when(has_head, |card| card.child(head));
        if folded {
            return card.into_any_element();
        }
        for comment in &thread.comments {
            let age = comment.time.map(|time| api::age(time, now)).unwrap_or_default();
            let text = self.markdown(&format!("{where_}:{}:{}", thread.id, comment.id), &comment.body, cx);
            card = card.child(
                div()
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
            );
        }
        let target = Target::Thread(thread.id.clone());
        let composer = self.render_composer(target.clone(), "Reply", cx);
        let writing = composer.is_some();
        let busy = self.busy.is_some();
        card.children(composer)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .when(thread.reply_to.is_some() && !writing, |row| {
                        row.child(ui::small_button(id("reply"), "Reply").on_click(cx.listener(move |this, _, window, cx| this.compose(target.clone(), window, cx))))
                    })
                    .when(thread.resolvable, |row| {
                        let (thread_id, resolved) = (thread.id.clone(), !thread.resolved);
                        row.child(ui::small_button(id("resolve"), if resolved { "Resolve" } else { "Open again" }).when(!busy, |b| {
                            b.on_click(cx.listener(move |this, _, _, cx| {
                                this.run("Saving…", PullAction::Resolve { thread: thread_id.clone(), resolved }, None, cx);
                            }))
                        }))
                    })
                    .child({
                        let ids = vec![thread.id.clone()];
                        ui::small_button(id("claude"), "Add to Claude").on_click(cx.listener(move |this, _, _, cx| this.threads_to_claude(&ids, cx)))
                    }),
            )
            .into_any_element()
    }

    fn render_header(&self, of: &PullDetails, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let (state, color) = state_pill(of.pull.state);
        let busy = self.busy.is_some();
        let open = of.pull.is_open();
        let draft = of.pull.state == PrState::Draft;
        // of someone else: the review comes first, merging is not the main action yet
        let to_review = open && !of.mine && !of.approved_by_me;
        let act = |id: &'static str, label: &'static str, doing: &'static str, action: PullAction, cx: &mut Context<Self>| {
            ui::small_button(id, label)
                .when(busy, |b| b.opacity(0.5))
                .when(!busy, |b| b.on_click(cx.listener(move |this, _, _, cx| this.run(doing, action.clone(), None, cx))))
        };
        let buttons = div()
            .flex()
            .flex_wrap()
            .gap(px(6.))
            .when(to_review, |row| {
                row.child(
                    ui::button("pull-approve", "Approve", ui::ButtonKind::Primary(accent), busy)
                        .h(px(24.))
                        .when(!busy, |b| b.on_click(cx.listener(|this, _, _, cx| this.run("Approving…", PullAction::Approve, None, cx)))),
                )
            })
            .when(open && of.can_unapprove(), |row| row.child(act("pull-unapprove", "Take approval back", "Saving…", PullAction::Unapprove, cx)))
            .when(open && !of.mine, |row| {
                row.child(ui::small_button("pull-request-changes", "Request changes…").on_click(cx.listener(|this, _, window, cx| {
                    this.page = Page::Conversation;
                    this.compose(Target::RequestChanges, window, cx);
                    this.scroll.scroll_to_bottom();
                })))
            })
            .when(draft, |row| {
                let kind = if of.mine { ui::ButtonKind::Primary(accent) } else { ui::ButtonKind::Secondary };
                row.child(
                    ui::button("pull-ready", "Ready for review", kind, busy)
                        .h(px(24.))
                        .when(!busy, |b| b.on_click(cx.listener(|this, _, _, cx| this.run("Saving…", PullAction::SetDraft(false), None, cx)))),
                )
            })
            .when(open && !draft && of.mine, |row| row.child(act("pull-draft", "Back to draft", "Saving…", PullAction::SetDraft(true), cx)))
            .when(of.merging.auto_on && open, |row| row.child(act("pull-cancel-auto", "Cancel auto-merge", "Saving…", PullAction::CancelAutoMerge, cx)))
            .when(open, |row| {
                row.child(
                    ui::small_button("pull-close", if of.pull.forge == Forge::Bitbucket { "Decline…" } else { "Close…" })
                        .on_click(cx.listener(|this, _, window, cx| this.confirm_close(window, cx))),
                )
            })
            .when(of.can_reopen(), |row| row.child(act("pull-reopen", "Open again", "Opening…", PullAction::Reopen, cx)))
            .when(!self.checked_out && open, |row| {
                row.child(ui::small_button("pull-checkout", "Check out in a worktree").on_click(cx.listener(|_, _, _, cx| cx.emit(PullViewEvent::CheckOut))))
            })
            .when(self.changes.is_some(), |row| {
                row.child(ui::small_button("pull-review-claude", "Review with Claude").on_click(cx.listener(|this, _, _, cx| this.review_with_claude(cx))))
            })
            .when(open, |row| {
                row.child(
                    ui::button("pull-merge", "Merge…", if to_review || draft { ui::ButtonKind::Secondary } else { ui::ButtonKind::Primary(accent) }, busy)
                        .h(px(24.))
                        .when(!busy, |b| b.on_click(cx.listener(|_, _, _, cx| cx.emit(PullViewEvent::Merge)))),
                )
            });
        let url = of.pull.url.clone();
        div()
            .flex()
            .flex_none()
            .flex_col()
            .gap(px(8.))
            .px(px(16.))
            .pt(px(12.))
            .pb(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(div().min_w_0().truncate().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child(of.pull.title.clone()))
                    .child(div().flex_none().text_size(px(16.)).text_color(theme::muted()).child(of.pull.reference()))
                    .child(div().flex_1())
                    .child(
                        ui::icon_button("pull-web", assets::ICON_EXTERNAL, false)
                            .tooltip(|window, cx| Tooltip::new("Open its web page").build(window, cx))
                            .on_click(cx.listener(move |_, _, _, cx| cx.emit(PullViewEvent::OpenUrl(url.clone())))),
                    )
                    .child(
                        ui::clickable("pull-reload")
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .size(px(24.))
                            .rounded(theme::radius_row())
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::hover()))
                            .tooltip(|window, cx| Tooltip::new("Refresh").build(window, cx))
                            .child(self.spin.icon("pull-reload-spin", ui::glyph(assets::ICON_RELOAD, px(14.), theme::muted()), cx))
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_size(theme::font_small())
                    .text_color(theme::text_soft())
                    .child(div().flex_none().px(px(7.)).py(px(1.)).rounded_full().bg(color.opacity(0.18)).text_color(color).child(state))
                    .child(div().min_w_0().truncate().child(format!("{} · {} · {} → {}", self.repo.name, of.author, of.source_branch, of.pull.base))),
            )
            .child(buttons)
            .when_some(self.busy.clone(), |col, doing| col.child(div().text_size(theme::font_small()).text_color(theme::muted()).child(doing)))
            .when_some(self.notice.clone(), |col, (text, failed)| {
                let color = if failed { theme::red_text() } else { theme::green_text() };
                col.child(div().id("pull-notice").test_support().text_size(theme::font_small()).text_color(color).child(text))
            })
            .when_some(self.error.clone(), |col, error| col.child(ui::error_text(error)))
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

    fn render_pages(&self, of: &PullDetails, cx: &mut Context<Self>) -> impl IntoElement {
        let open = of.unresolved();
        let files = self.changes.as_ref().map(|c| c.files.len());
        let failing = of.checks.iter().filter(|c| c.state == PullChecks::Failing).count();
        let tab = |id: &'static str, page: Page, label: String, note: Option<(String, Hsla)>, cx: &mut Context<Self>| {
            let on = self.page == page;
            ui::clickable(id)
                .flex()
                .items_center()
                .gap(px(6.))
                .h(px(30.))
                .px(px(10.))
                .cursor_pointer()
                .border_b_2()
                .border_color(if on { theme::accent() } else { transparent_black() })
                .text_color(if on { theme::text() } else { theme::muted() })
                .hover(|s| s.text_color(theme::text()))
                .child(label)
                .when_some(note, |tab, (note, color)| tab.child(div().text_size(theme::font_small()).text_color(color).child(note)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.page = page;
                    cx.notify();
                }))
        };
        div()
            .flex()
            .flex_none()
            .px(px(8.))
            .border_b_1()
            .border_color(theme::border())
            .child(tab("pull-page-talk", Page::Conversation, "Conversation".into(), (open > 0).then(|| (format!("{open} open"), theme::amber_text())), cx))
            .child(tab("pull-page-files", Page::Files, "Files".into(), files.map(|n| (n.to_string(), theme::muted())), cx))
            .child(tab(
                "pull-page-checks",
                Page::Checks,
                "Checks".into(),
                match (failing, of.checks.len()) {
                    (_, 0) => None,
                    (0, n) => Some((n.to_string(), check_color(of.pull.checks))),
                    (n, _) => Some((format!("{n} failing"), theme::red_text())),
                },
                cx,
            ))
    }

    fn render_conversation(&mut self, of: &PullDetails, cx: &mut Context<Self>) -> AnyElement {
        let accent = theme::active_accent(cx).color();
        let busy = self.busy.is_some();
        let description = match &self.edit {
            Some((title, body)) => {
                let (title_state, body_state) = (title.clone(), body.clone());
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(Input::new(title).id("pull-edit-title").disabled(busy))
                    .child(ui::clickable("pull-edit-body").child(Textarea::new(body).disabled(busy)))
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
            None => {
                let text = if of.body.trim().is_empty() {
                    div().text_color(theme::muted()).child("No description.").into_any_element()
                } else {
                    self.markdown("description", &of.body, cx)
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(text)
                    .child(div().flex().child(ui::small_button("pull-edit", "Edit").on_click(cx.listener(|this, _, window, cx| this.start_edit(window, cx)))))
                    .into_any_element()
            }
        };

        let waiting: Vec<String> = of.threads.iter().filter(|t| t.resolvable && !t.resolved).map(|t| t.id.clone()).collect();
        let threads: Vec<AnyElement> = (0..of.threads.len()).map(|ix| self.render_thread(ix, false, cx)).collect();
        let changes_text = self.render_composer(Target::RequestChanges, "Request changes", cx);
        let comment = self.render_composer(Target::General, "Comment", cx);
        let writing = comment.is_some();

        let talk = div()
            .flex_1()
            .min_w_0()
            .max_w(px(860.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(description)
            .when(!waiting.is_empty(), |col| {
                let label = if waiting.len() == 1 { "Add the open thread to Claude".to_string() } else { format!("Add {} open threads to Claude", waiting.len()) };
                col.child(div().flex().child(ui::small_button("pull-claude-all", label).on_click(cx.listener(move |this, _, _, cx| this.threads_to_claude(&waiting, cx)))))
            })
            .children(threads)
            .children(changes_text)
            .children(comment)
            .when(!writing, |col| {
                col.child(div().flex().child(ui::small_button("pull-comment", "Comment…").on_click(cx.listener(|this, _, window, cx| this.compose(Target::General, window, cx)))))
            });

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
                    .child(div().flex().items_start().gap(px(24.)).p(px(16.)).child(talk).child(self.render_people(of, cx))),
            )
            .child(ui::scrollbar(&self.scroll, true))
            .into_any_element()
    }

    /// The column beside the conversation: who and what, and whether it can be merged.
    fn render_people(&self, of: &PullDetails, cx: &mut Context<Self>) -> impl IntoElement {
        let section = |id: &'static str, title: &'static str, kind: PickKind, rows: Vec<AnyElement>, cx: &mut Context<Self>| {
            let none = rows.is_empty();
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div().flex().items_center().child(div().flex_1().child(ui::field_label(title))).child(
                        ui::icon_button(id, assets::ICON_PENCIL, false)
                            .tooltip(move |window, cx| Tooltip::new(format!("Change the {}", title.to_lowercase())).build(window, cx))
                            .on_click(cx.listener(move |_, _, _, cx| cx.emit(PullViewEvent::Pick(kind)))),
                    ),
                )
                .children(rows)
                .when(none, |col| col.child(div().text_color(theme::muted()).child("None")))
        };
        let reviewers = of
            .reviewers
            .iter()
            .map(|reviewer| {
                let (said, color) = match reviewer.state {
                    ReviewerState::Waiting => ("waiting", theme::muted()),
                    ReviewerState::Commented => ("commented", theme::text_soft()),
                    ReviewerState::Approved => ("approved", theme::green_text()),
                    ReviewerState::ChangesRequested => ("wants changes", theme::amber_text()),
                };
                div()
                    .flex()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().truncate().child(reviewer.person.name.clone()))
                    .child(div().flex_none().text_size(theme::font_small()).text_color(color).child(said))
                    .into_any_element()
            })
            .collect();
        let plain = |text: &str| div().min_w_0().truncate().child(text.to_string()).into_any_element();
        let assignees = of.assignees.iter().map(|p| plain(&p.name)).collect();
        let labels = of.labels.iter().map(|l| plain(l)).collect();
        let (merge, color) = match (&of.merging.blocked, of.pull.state) {
            (_, PrState::Merged) => ("Merged.".to_string(), theme::violet_text()),
            (_, PrState::Closed) => ("Closed without merging.".into(), theme::muted()),
            _ if of.merging.auto_on => ("Merges by itself once its requirements are met.".into(), theme::text_soft()),
            (Some(why), _) => (why.clone(), theme::amber_text()),
            (None, _) if of.pull.checks == PullChecks::Failing => ("Can be merged, but a check fails.".into(), theme::amber_text()),
            (None, _) => ("Can be merged.".into(), theme::green_text()),
        };
        div()
            .w(px(220.))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(section("pull-pick-reviewers", "Reviewers", PickKind::Reviewers, reviewers, cx))
            .when(of.supports(PickKind::Assignees), |col| col.child(section("pull-pick-assignees", "Assignees", PickKind::Assignees, assignees, cx)))
            .when(of.supports(PickKind::Labels), |col| col.child(section("pull-pick-labels", "Labels", PickKind::Labels, labels, cx)))
            .child(div().flex().flex_col().gap(px(4.)).child(ui::field_label("Merging")).child(div().text_color(color).child(merge)))
    }

    fn render_files(&mut self, of: &PullDetails, cx: &mut Context<Self>) -> AnyElement {
        let Some(changes) = self.changes.clone() else {
            let text = self.changes_error.clone().unwrap_or_else(|| "Reading the changes…".into());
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
        let split = self.mode == DiffMode::Split;
        let mode = |id: &'static str, icon: &'static str, tip: &'static str, on: bool, mode: DiffMode, cx: &Context<Self>| {
            ui::icon_button(id, icon, false)
                .when(on, |b| b.bg(theme::raised()))
                .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                .on_click(cx.listener(move |this, _, _, cx| this.set_mode(mode, cx)))
        };
        let list = div()
            .w(px(250.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(2.))
                    .px(px(10.))
                    .py(px(5.))
                    .child(div().flex_1().text_size(theme::font_small()).text_color(theme::muted()).child("Hover a line, + to comment"))
                    .child(mode("pull-unified", assets::ICON_UNIFIED, "Unified viewer", !split, DiffMode::Unified, cx))
                    .child(mode("pull-split", assets::ICON_SPLIT, "Side-by-side viewer", split, DiffMode::Split, cx)),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(div().id("pull-files").size_full().overflow_y_scroll().track_scroll(&self.files_scroll).px(px(4.)).children(rows))
                    .child(ui::scrollbar(&self.files_scroll, true)),
            );

        let (draw, add) = (cx.weak_entity(), cx.weak_entity());
        let diff = Diff::new(&self.diff)
            .hunk_separator(DiffHunkSeparator::Simple)
            .change_indicator(DiffChangeIndicator::Bars)
            .horizontal_scrollbar_mode(ScrollbarMode::Scrolling)
            .annotations(annotations)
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
            .child(list)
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
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .px(px(16.))
                .py(px(4.))
                .child(ui::dot(check_color(check.state)))
                .child(div().flex_1().min_w_0().truncate().child(check.name.clone()))
                .child(div().flex_none().text_size(theme::font_small()).text_color(check_color(check.state)).child(word))
                .when(check.job.is_some(), |row| {
                    row.child(ui::small_button(ui::eid("pull-log", ix), "Log").on_click(cx.listener(move |this, _, _, cx| this.read_log(&read, false, cx))))
                        .when(check.state == PullChecks::Failing, |row| {
                            row.child(ui::small_button(ui::eid("pull-log-claude", ix), "Add to Claude").on_click(cx.listener(move |this, _, _, cx| this.read_log(&claude, true, cx))))
                        })
                })
                .when(!url.is_empty(), |row| {
                    row.child(
                        ui::icon_button(ui::eid("pull-check-web", ix), assets::ICON_EXTERNAL, false)
                            .tooltip(|window, cx| Tooltip::new("Open its web page").build(window, cx))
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
            None => div().p(px(16.)).text_color(theme::muted()).child("Reading the log…").into_any_element(),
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
                    .child(ui::icon_button("pull-log-close", assets::ICON_CLOSE, false).on_click(cx.listener(|this, _, _, cx| {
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
                None => div().text_color(theme::muted()).child("Reading it…"),
            };
            return base.child(div().flex_1().flex().items_center().justify_center().p(px(24.)).child(text));
        };
        let page = match self.page {
            Page::Conversation => self.render_conversation(&of, cx),
            Page::Files => self.render_files(&of, cx),
            Page::Checks => self.render_checks(&of, cx),
        };
        base.child(self.render_header(&of, cx)).child(self.render_pages(&of, cx)).child(page)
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
