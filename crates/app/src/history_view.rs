//! The local history of one file, as an editor tab: the earlier versions on the left (newest
//! first, with what made them), and on the right what changed between the chosen one and the
//! file as it is now. "Revert to this version" puts the chosen text back.
//!
//! The versions come from `tandom_core::local_history`: they are kept when a tab saves and when
//! another program changes a file that is open. The shell does the revert (it saves the open
//! tabs first) and tells the view to read its list again.

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, HistoryRevision, Version};

use crate::diff_view::{DiffSource, DiffView};
use crate::file_tree::RepoRoot;
use crate::theme::px;
use crate::{theme, ui};

/// A revision is written in the background after the save it belongs to: the list is read again
/// this long after the files changed.
const RELOAD_DELAY: Duration = Duration::from_millis(300);

pub enum HistoryViewEvent {
    /// "Revert to this version": put this revision's text back in the file.
    Revert(HistoryRevision),
}

pub struct HistoryView {
    path: PathBuf,
    repo: RepoRoot,
    /// The file's path inside `repo`, with `/`.
    rel: String,
    revisions: Vec<HistoryRevision>,
    selected: usize,
    /// The chosen revision against the file on disk; `None` while there is no revision.
    diff: Option<Entity<DiffView>>,
    focus: FocusHandle,
    reload: Option<Task<()>>,
}

impl EventEmitter<HistoryViewEvent> for HistoryView {}

impl HistoryView {
    pub fn new(path: PathBuf, repo: RepoRoot, rel: String, cx: &mut Context<Self>) -> Self {
        let mut this = HistoryView { path, repo, rel, revisions: Vec::new(), selected: 0, diff: None, focus: cx.focus_handle(), reload: None };
        let revisions = api::history_revisions(&this.path);
        this.set_revisions(revisions, cx);
        this
    }

    /// The editor-tab key of the history of `path`: one tab per file.
    pub fn key(path: &std::path::Path) -> String {
        format!("history:{}", path.display())
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    pub fn title(&self) -> SharedString {
        format!("History: {}", self.file_name()).into()
    }

    fn file_name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// The files changed (a save, a revert, another program): reads the list and the diff again.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if let Some(diff) = &self.diff {
            diff.update(cx, |diff, cx| diff.reload(cx));
        }
        let path = self.path.clone();
        self.reload = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RELOAD_DELAY).await;
            let revisions = cx.background_spawn(async move { api::history_revisions(&path) }).await;
            this.update(cx, |this, cx| this.set_revisions(revisions, cx)).ok();
        }));
    }

    /// Shows a new list. The chosen revision stays chosen; without one it is the newest that
    /// differs from the file (the newest itself is usually the file as it is).
    fn set_revisions(&mut self, revisions: Vec<HistoryRevision>, cx: &mut Context<Self>) {
        if revisions == self.revisions && (self.diff.is_some() || revisions.is_empty()) {
            return;
        }
        let chosen = self.revisions.get(self.selected).map(|r| r.time_ms).filter(|_| self.diff.is_some());
        self.revisions = revisions;
        let selected = match chosen.and_then(|time| self.revisions.iter().position(|r| r.time_ms == time)) {
            Some(ix) => ix,
            None => usize::from(self.revisions.len() > 1),
        };
        self.select(selected, cx);
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.selected = ix;
        match self.revisions.get(ix) {
            None => self.diff = None,
            Some(revision) => {
                let source = DiffSource {
                    repo: self.repo.clone(),
                    path: self.rel.clone(),
                    left: Version::Snapshot { file: revision.file.clone(), label: when(revision.time_ms, api::history_now()) },
                    right: Version::WorkTree,
                    left_path: None,
                };
                match &self.diff {
                    Some(diff) => diff.update(cx, |diff, cx| diff.set_source(source, cx)),
                    None => self.diff = Some(cx.new(|cx| DiffView::new(source, cx))),
                }
            }
        }
        cx.notify();
    }
}

/// The day a revision was made and the time on that day: ("Today", "19:33"), ("18 Dec", "19:33").
fn day_and_time(time_ms: u64, now_ms: u64) -> (String, String) {
    let text = when(time_ms, now_ms);
    let (day, time) = text.rsplit_once(' ').unwrap_or((&text, ""));
    (day.to_string(), time.get(..5).unwrap_or(time).to_string())
}

/// When a revision was made, for people: `Today 19:33:42`, else `18 Dec 19:33`.
fn when(time_ms: u64, now_ms: u64) -> String {
    let (stamp, today) = (api::local_time(time_ms), api::local_time(now_ms));
    let (date, time) = stamp.split_once(' ').unwrap_or((&stamp, ""));
    if today.starts_with(date) {
        return format!("Today {}", time.trim_end_matches('Z'));
    }
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let mut parts = date.split('-').skip(1).map(|part| part.parse::<usize>().unwrap_or(1));
    let (month, day) = (parts.next().unwrap_or(1), parts.next().unwrap_or(1));
    format!("{day} {} {}", MONTHS[(month.clamp(1, 12)) - 1], time.get(..5).unwrap_or(time))
}

impl Render for HistoryView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = api::history_now();
        let mut shown_day = String::new();
        let rows: Vec<_> = self.revisions.iter().enumerate().map(|(ix, revision)| {
            let selected = ix == self.selected;
            let (day, time) = day_and_time(revision.time_ms, now);
            // a title above the first of each day
            let said = format!("{day}, {time}");
            let title = (day != shown_day).then(|| ui::menu_title(day.clone()));
            shown_day = day;
            let row = ui::clickable(("history-row", ix))
                .aria_label(said)
                .aria_description(revision.origin.label())
                .aria_selected(selected)
                .flex()
                .flex_col()
                .gap(px(2.))
                .px(px(10.))
                .py(px(5.))
                .rounded(theme::radius_row())
                .cursor_pointer()
                .when(selected, |row| row.bg(theme::selected()))
                .when(!selected, |row| row.hover(|s| s.bg(theme::hover())))
                .child(div().text_color(theme::text()).font_weight(FontWeight::MEDIUM).child(time))
                .child(div().text_size(theme::font_small()).text_color(theme::muted()).child(revision.origin.label()))
                .on_click(cx.listener(move |this, _, _, cx| this.select(ix, cx)));
            div().flex_none().flex().flex_col().children(title).child(row)
        }).collect();
        let chosen = self.revisions.get(self.selected).cloned();
        let time = chosen.as_ref().map(|revision| day_and_time(revision.time_ms, now)).map(|(day, time)| if day == "Today" { time } else { format!("{day} {time}") });
        let revert = ui::button("history-revert", "Revert to this version", ui::ButtonKind::Secondary, chosen.is_none()).h(px(26.)).when_some(chosen, |button, revision| {
            button.on_click(cx.listener(move |_, _, _, cx| cx.emit(HistoryViewEvent::Revert(revision.clone()))))
        });
        let list = div()
            .w(px(190.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(theme::border())
            .child(div().id("history-rows").flex_1().min_h_0().overflow_y_scroll().p(px(6.)).flex().flex_col().gap(px(1.)).children(rows))
            .child(div().flex_none().px(px(16.)).py(px(14.)).text_size(theme::font_small()).text_color(theme::muted()).child("Kept for a week"));
        let body = match &self.diff {
            Some(diff) => div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex_none()
                        .h(px(38.))
                        .pl(px(14.))
                        .pr(px(8.))
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .border_b_1()
                        .border_color(theme::border())
                        .children(time.map(|time| div().flex_none().font_weight(FontWeight::SEMIBOLD).child(time)))
                        .child(div().flex_1().min_w_0().truncate().text_size(theme::font_small()).text_color(theme::muted()).child("compared with the file now"))
                        .child(revert),
                )
                .child(div().flex_1().min_h_0().child(diff.clone())),
            None => div().flex_1().min_w_0().h_full().flex().items_center().justify_center().px(px(24.)).child(
                div().max_w(px(360.)).text_center().text_color(theme::muted()).child(
                    "No earlier versions yet. One is kept each time this file is saved here, or changed by another program while it is open.",
                ),
            ),
        };
        div().id("history-view").track_focus(&self.focus).size_full().flex().child(list).child(body)
    }
}
