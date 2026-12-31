//! The Create pull request dialog of a ticket: per repo the branch and where it goes, which repos
//! get one, and one title and description for all of them. It reads each repo first (commits on
//! the branch, whether it is pushed, an open pull request it may have already), then pushes what
//! is not on the remote yet and opens the pull requests through `gh` / `glab`.

use std::path::PathBuf;

use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, Forge, NewPull, PullPlan, PullRequest};

use crate::file_tree::RepoRoot;
use crate::theme::px;
use crate::{assets, theme, ui};

pub enum PullEvent {
    /// Pull requests that were opened (also when others failed).
    Created(Vec<(RepoRoot, PullRequest)>),
}

struct Row {
    repo: RepoRoot,
    base: String,
    /// `None` while reading.
    plan: Option<PullPlan>,
    picked: bool,
    /// Opened in this dialog already.
    done: Option<PullRequest>,
}

impl Row {
    fn can_pick(&self) -> bool {
        self.done.is_none() && self.plan.as_ref().is_some_and(|plan| plan.blocked().is_none())
    }
}

enum Phase {
    Reading,
    Editing,
    Creating,
    /// Some failed; the message per repo.
    Failed(Vec<SharedString>),
}

pub struct PullDialog {
    ticket: String,
    issue_link: Option<String>,
    /// The issue's title, when the worktree was made from one.
    issue_title: Option<String>,
    rows: Vec<Row>,
    title: Entity<InputState>,
    body: Entity<TextareaState>,
    draft: bool,
    /// The last recording of the page, and whether it goes along (not on Bitbucket).
    video: Option<PathBuf>,
    with_video: bool,
    phase: Phase,
    /// The user typed in the title or description: they are not filled in again.
    edited: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PullEvent> for PullDialog {}

impl PullDialog {
    /// `repos`: each repo with the branch its pull request goes into.
    pub fn new(ticket: String, issue_link: Option<String>, issue_title: Option<String>, repos: Vec<(RepoRoot, String)>, video: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let title = cx.new(|cx| InputState::new(window, cx).placeholder("Title"));
        let body = cx.new(|cx| TextareaState::new(window, cx).placeholder("Description").auto_grow(4, 12));
        let subscriptions = vec![
            cx.subscribe_in(&title, window, |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.edited = true;
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.create(window, cx),
                _ => {}
            }),
            cx.subscribe_in(&body, window, |this, _, event: &InputEvent, _, cx| {
                if let InputEvent::Change = event {
                    this.edited = true;
                    cx.notify();
                }
            }),
        ];
        let rows = repos.into_iter().map(|(repo, base)| Row { repo, base, plan: None, picked: false, done: None }).collect();
        let this = PullDialog {
            ticket,
            issue_link,
            issue_title,
            rows,
            title,
            body,
            draft: false,
            with_video: video.is_some(),
            video,
            phase: Phase::Reading,
            edited: false,
            _subscriptions: subscriptions,
        };
        this.read_plans(window, cx);
        this
    }

    fn read_plans(&self, window: &mut Window, cx: &mut Context<Self>) {
        let jobs: Vec<_> = self.rows.iter().map(|row| (row.repo.dir.clone(), row.base.clone())).collect();
        cx.spawn_in(window, async move |this, cx| {
            let plans: Vec<PullPlan> = cx.background_spawn(async move { jobs.iter().map(|(dir, base)| api::plan_pull(dir, base)).collect() }).await;
            this.update_in(cx, |this, window, cx| {
                for (row, plan) in this.rows.iter_mut().zip(plans) {
                    row.plan = Some(plan);
                    row.picked = row.can_pick();
                }
                this.phase = Phase::Editing;
                this.fill_text(window, cx);
                this.title.update(cx, |title, cx| title.focus(window, cx));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Title and description from the commits of the picked repos, until the user types.
    fn fill_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.edited {
            return;
        }
        let mut commits: Vec<String> = Vec::new();
        for row in self.rows.iter().filter(|r| r.picked) {
            for commit in row.plan.iter().flat_map(|p| p.commits.iter()) {
                if !commits.contains(commit) {
                    commits.push(commit.clone());
                }
            }
        }
        let (title, body) = api::default_pull_text(&self.ticket, self.issue_title.as_deref(), self.issue_link.as_deref(), &commits);
        self.title.update(cx, |input, cx| input.set_value(title, window, cx));
        self.body.update(cx, |input, cx| input.set_value(body, window, cx));
        // Setting the text sends Change events of its own.
        self.edited = false;
    }

    /// "pull request", or "merge request" when every repo is on GitLab.
    fn noun(&self) -> &'static str {
        let forges: Vec<Forge> =
            self.rows.iter().filter_map(|r| r.plan.as_ref().and_then(|p| p.remote.as_ref().ok()).map(|remote| remote.forge)).collect();
        if !forges.is_empty() && forges.iter().all(|f| *f == Forge::GitLab) {
            "merge request"
        } else {
            "pull request"
        }
    }

    /// The recording, when a picked repo can take it.
    fn video(&self) -> Option<&PathBuf> {
        let takes_it = |row: &Row| row.picked && row.plan.as_ref().and_then(|plan| plan.remote.as_ref().ok()).is_some_and(|remote| tandom_core::pulls::can_attach(remote.forge));
        self.video.as_ref().filter(|_| self.rows.iter().any(takes_it))
    }

    /// Why Create can not be pressed; `None` when it can.
    fn problem(&self, cx: &App) -> Option<&'static str> {
        if !self.rows.iter().any(|r| r.picked) {
            return Some("Choose a repo.");
        }
        if self.title.read(cx).value().trim().is_empty() {
            return Some("Give it a title.");
        }
        None
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.phase, Phase::Editing | Phase::Failed(_)) || self.problem(cx).is_some() {
            return;
        }
        let title = self.title.read(cx).value().trim().to_string();
        let body = self.body.read(cx).value().trim().to_string();
        let draft = self.draft;
        let video = self.video().filter(|_| self.with_video).cloned();
        let jobs: Vec<(usize, RepoRoot, NewPull)> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.picked)
            .filter_map(|(ix, row)| {
                let plan = row.plan.as_ref()?;
                let new = NewPull { branch: plan.branch.clone()?, base: plan.base.clone(), title: title.clone(), body: body.clone(), draft };
                Some((ix, row.repo.clone(), new))
            })
            .collect();
        self.phase = Phase::Creating;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let (results, unadded) = cx
                .background_spawn(async move {
                    let results: Vec<_> = jobs.into_iter().map(|(ix, repo, new)| (ix, api::create_pull(&repo.dir, &new).map_err(|e| format!("{}: {e}", repo.name)), repo)).collect();
                    let opened = results.iter().filter_map(|(_, result, repo)| Some((result.as_ref().ok().filter(|pr| tandom_core::pulls::can_attach(pr.forge))?, repo)));
                    let unadded: Vec<SharedString> = video
                        .iter()
                        .flat_map(|video| opened.clone().filter_map(move |(pr, repo)| tandom_core::recordings::add(&pr.url, video).err().map(|e| (repo, e))))
                        .map(|(repo, e)| format!("{}: the pull request is open, but without the video. {e}", repo.name).into())
                        .collect();
                    (results, unadded)
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                let mut created = Vec::new();
                let mut failed = unadded;
                for (ix, result, repo) in results {
                    match result {
                        Ok(pr) => {
                            if let Some(row) = this.rows.get_mut(ix) {
                                row.done = Some(pr.clone());
                                row.picked = false;
                            }
                            created.push((repo, pr));
                        }
                        Err(message) => failed.push(SharedString::from(message)),
                    }
                }
                if !created.is_empty() {
                    cx.emit(PullEvent::Created(created));
                }
                if failed.is_empty() {
                    window.close_dialog(cx);
                } else {
                    this.phase = Phase::Failed(failed);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for PullDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let mono = cx.theme().mono_font_family.clone();
        let busy = matches!(self.phase, Phase::Creating);
        let reading = matches!(self.phase, Phase::Reading);
        let noun = self.noun();

        let rows = self.rows.iter().enumerate().map(|(ix, row)| {
            let branch = row.plan.as_ref().and_then(|p| p.branch.clone()).unwrap_or_else(|| "…".into());
            let forge_icon = row.plan.as_ref().and_then(|p| p.remote.as_ref().ok()).map(|remote| match remote.forge {
                Forge::GitHub => assets::ICON_GITHUB,
                Forge::GitLab => assets::ICON_GITLAB,
                Forge::Bitbucket => assets::ICON_BITBUCKET,
            });
            let (detail, tone) = match (&row.done, &row.plan) {
                (Some(pr), _) => (format!("Opened {}", pr.reference()), theme::green_text()),
                (None, None) => ("Checking…".to_string(), theme::muted()),
                (None, Some(plan)) => match plan.blocked() {
                    Some(why) => (why, theme::muted()),
                    None => {
                        let n = plan.commits.len();
                        let commits = if n == 1 { "1 commit".to_string() } else { format!("{n} commits") };
                        (if plan.needs_push { format!("{commits}, pushed first") } else { commits }, theme::muted())
                    }
                },
            };
            let can_pick = row.can_pick() && !busy;
            ui::box_row()
                .child(
                    ui::checkbox(ui::eid("pull-repo", ix), row.picked, row.repo.name.clone(), div().font_weight(FontWeight::MEDIUM).child(row.repo.name.clone()))
                        .flex_none()
                        .when(!can_pick, |check| check.opacity(0.55))
                        .when(can_pick, |check| {
                            check.on_click(cx.listener(move |this, _, window, cx| {
                                if let Some(row) = this.rows.get_mut(ix) {
                                    row.picked = !row.picked;
                                }
                                this.fill_text(window, cx);
                                cx.notify();
                            }))
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(8.))
                        .font_family(mono.clone())
                        .text_size(theme::font_small())
                        .text_color(theme::muted())
                        .child(div().min_w_0().truncate().child(branch))
                        .child(ui::glyph(assets::ICON_ARROW_RIGHT, px(11.), theme::muted()))
                        .child(div().flex_none().child(row.base.clone())),
                )
                .child(div().max_w(px(260.)).truncate().text_size(theme::font_small()).text_color(tone).child(detail))
                .when_some(forge_icon, |r, icon| r.child(ui::glyph(icon, px(13.), theme::muted())))
                .into_any_element()
        });

        let problem = if reading { None } else { self.problem(cx) };
        let many = self.rows.len() > 1;
        let repos = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(ui::field_label(if many { "Opens one in each repo" } else { "Repo" }))
            .child(ui::rows_box(rows));
        ui::dialog_body()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(ui::field_label("Title"))
                    .child(Input::new(&self.title).text_size(theme::font_size()).bg(theme::input_bg()).id("pull-title").aria_label("Title").disabled(busy || reading)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(ui::field_label("Description"))
                    .child(ui::clickable("pull-body").child(Textarea::new(&self.body).aria_label("Description").text_size(theme::font_size()).bg(theme::input_bg()).disabled(busy || reading))),
            )
            .child(repos)
            .child(match &self.phase {
                Phase::Reading => ui::loading_small("Reading the branches…"),
                Phase::Creating => div().text_size(theme::font_small()).text_color(theme::text_soft()).child(format!("Pushing and opening the {noun}…")),
                Phase::Failed(errors) => div().flex().flex_col().gap(px(4.)).children(errors.iter().map(|e| ui::error_text(e.clone()))),
                Phase::Editing => match problem {
                    Some(problem) if !problem.is_empty() => div().text_size(theme::font_small()).text_color(theme::muted()).child(problem),
                    _ => div().hidden(),
                },
            })
            .children(self.video().map(|path| {
                let made = std::fs::metadata(path).ok();
                let seconds = |time: std::time::SystemTime| time.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
                let age = made.as_ref().and_then(|meta| meta.modified().ok()).map_or(String::new(), |at| api::age(seconds(at), seconds(std::time::SystemTime::now())));
                let size = crate::image_view::file_size(made.map_or(0, |meta| meta.len()));
                let url = format!("file://{}", path.to_string_lossy().replace('%', "%25").replace(' ', "%20").replace('#', "%23").replace('?', "%3F"));
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        ui::checkbox("pull-video", self.with_video, "Add the video of the page", div().child("Add the video of the page")).when(!busy, |check| {
                            check.on_click(cx.listener(|this, _, _, cx| {
                                this.with_video = !this.with_video;
                                cx.notify();
                            }))
                        }),
                    )
                    .child(div().text_size(theme::font_small()).text_color(theme::muted()).child(format!("{age} · {size}")))
                    .child(ui::clickable("pull-video-watch").cursor_pointer().text_size(theme::font_small()).text_color(theme::text_soft()).hover(|s| s.underline()).child("Watch").on_click(move |_, _, cx| cx.open_url(&url)))
            }))
            .child(
                ui::dialog_footer(
                    ui::checkbox("pull-draft", self.draft, "Open as draft", div().child("Open as draft"))
                        .h(px(28.))
                        .when(!busy, |check| check.on_click(cx.listener(|this, _, _, cx| {
                            this.draft = !this.draft;
                            cx.notify();
                        }))),
                )
                .child(div().flex_1())
                .child(ui::cancel_button("pull-cancel", "Cancel", busy))
                .child({
                    let disabled = busy || reading || problem.is_some();
                    let label = if busy { "Creating…".to_string() } else {
                        match self.rows.iter().filter(|row| row.picked).count() {
                            0 | 1 => format!("Create {noun}"),
                            n => format!("Create {n} {noun}s"),
                        }
                    };
                    ui::job_button("pull-create", label, ui::ButtonKind::Primary(accent), disabled, busy)
                        .when(!disabled, |b| b.on_click(cx.listener(|this, _, window, cx| this.create(window, cx))))
                }),
            )
    }
}
