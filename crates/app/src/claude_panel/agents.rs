//! The subagents and background commands of a session, and the card at the bottom right of the
//! conversation that lists them while they work, as PhpStorm shows its background tasks at the
//! bottom right of the window. Each row says what the subagent was asked, what it does now, how long it has run and
//! how many tools it used; a finished one keeps its outcome for [`LINGER`], then leaves. One that
//! failed in the background stays until the user takes it away or sends the next prompt. The card
//! goes when the last one has left. Its header folds it down to one line.
//!
//! A click on a row opens its details below it: what the task was given (the command, the prompt)
//! and what came of it. Of a command that is the end of what it printed, read again every second
//! while it runs (see [`tandom_core::claude::task_output`]). An open row stays.
//!
//! What a subagent does comes from the CLI's task lines ([`ClaudeEvent::AgentStarted`] and the
//! rest). A CLI that does not print them still shows its subagents: their `Agent`/`Task` tool
//! rows that have no result yet (see [`super::ClaudePanel::agent_rows`]). Those miss the ones in
//! the background, whose tool call returns at once.
//!
//! A background command (a `Bash` call with `run_in_background`, such as a build or a dev
//! server) is a row as well, from [`ClaudeEvent::CommandStarted`]: what it was described as, how
//! long it has run and how it ended. Unlike a subagent it has no steps or tool count.
//!
//! [`ClaudeEvent::AgentStarted`]: tandom_core::api::ClaudeEvent::AgentStarted
//! [`ClaudeEvent::CommandStarted`]: tandom_core::api::ClaudeEvent::CommandStarted

use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui_kit::component::{h_flex, v_flex, Icon, IconName, Sizable as _};
use gpui_kit::{prelude::FluentBuilder as _, *};
use tandom_core::api::AgentOutcome;

use super::tokens::*;
use super::session::ToolRow;
use super::transcript::detail_part;
use super::{logic, popover_surface, ClaudePanel};
use crate::access::Explained as _;
use crate::assets;
use crate::theme::{self, px};
use crate::ui;

/// How long a finished subagent stays in the card, with its outcome, before it leaves.
pub const LINGER: Duration = Duration::from_secs(4);

/// How long after a command ended its file is still read: its last lines may come just after.
const LAST_LINES: Duration = Duration::from_secs(2);

/// One subagent or background command of a session.
pub struct AgentRun {
    /// The CLI's id of it, which its later lines name.
    pub task_id: String,
    /// What it was asked, in the words of its tool call.
    pub description: SharedString,
    /// Its `subagent_type` ("Explore"), when the call named one.
    pub kind: Option<SharedString>,
    /// It runs on after its tool call returned.
    pub background: bool,
    /// A background shell command, not a subagent.
    pub shell: bool,
    /// The id of the `Agent`/`Task` call that started it: the `parent` of the calls it makes.
    pub tool_use_id: Option<String>,
    pub started: Instant,
    /// The step it is on, from its latest progress line.
    pub activity: Option<SharedString>,
    pub tool_uses: u64,
    pub tokens: u64,
    /// How it ended and when; `None` while it runs.
    pub ended: Option<(AgentOutcome, Instant)>,
    /// The exit code of a command that ended, when the CLI named it.
    pub exit_code: Option<i64>,
    /// What a subagent answered.
    pub report: Option<SharedString>,
    /// Where the CLI says the output is; known once it ended (see `read_task_outputs`).
    pub output_file: Option<PathBuf>,
    /// The user opened its details.
    pub open: bool,
    /// The end of what a command printed, as last read; `None` before that.
    pub output: Option<SharedString>,
    /// When the output was last read.
    pub read_at: Option<Instant>,
    pub output_scroll: ScrollHandle,
}

impl AgentRun {
    /// It ended and does not leave by itself: the user looks at its details, or has to know that
    /// it failed (in the foreground its tool row says so).
    fn stays(&self) -> bool {
        self.open || (self.background && matches!(self.ended, Some((AgentOutcome::Failed, _))))
    }

    /// Its details are open and the command can have printed more than was read.
    pub fn wants_output(&self) -> bool {
        self.open
            && self.shell
            && match (self.ended, self.read_at) {
                (Some((_, ended)), Some(read)) => read < ended + LAST_LINES,
                _ => true,
            }
    }

    /// What it printed was read. Whether that is something new; then the end of it is shown,
    /// unless the user scrolled up in it.
    pub fn printed(&mut self, text: String) -> bool {
        if self.output.as_deref() == Some(text.as_str()) {
            return false;
        }
        self.output = Some(text.into());
        let scroll = &self.output_scroll;
        if scroll.offset().y <= px(4.) - scroll.max_offset().y {
            scroll.scroll_to_bottom();
        }
        true
    }

    /// How long it ran, or has been running.
    pub fn took(&self) -> Duration {
        match self.ended {
            Some((_, at)) => at.saturating_duration_since(self.started),
            None => self.started.elapsed(),
        }
    }
}

/// The subagents and background commands of one session.
#[derive(Default)]
pub struct Agents {
    /// Oldest first.
    pub runs: Vec<AgentRun>,
    /// The CLI reported a subagent as a task: from then on the runs are the truth, not the tool
    /// rows. Background commands do not count: they never had a tool row to stand in for them.
    pub reported: bool,
    /// How many tasks the CLI last said run in the background, of any kind (also ones that have
    /// no run here, such as monitors).
    pub background: usize,
    /// Turns the CLI began and has not ended yet: the user's, and the ones it runs on its own
    /// to report a background task that ended (which can begin before the user's has ended).
    pub open_turns: u32,
    /// A background task ended and the CLI has not begun the turn that reports it yet.
    pub report_owed: bool,
}

impl Agents {
    pub fn started(&mut self, task_id: String, description: String, kind: Option<String>, background: bool, tool_use_id: Option<String>) {
        self.reported = true;
        if self.runs.iter().any(|run| run.task_id == task_id) {
            return;
        }
        self.runs.push(AgentRun {
            task_id,
            description: description.into(),
            kind: kind.map(SharedString::from),
            background,
            shell: false,
            tool_use_id,
            started: Instant::now(),
            activity: None,
            tool_uses: 0,
            tokens: 0,
            ended: None,
            exit_code: None,
            report: None,
            output_file: None,
            open: false,
            output: None,
            read_at: None,
            output_scroll: ScrollHandle::new(),
        });
    }

    /// A shell command started in the background.
    pub fn command_started(&mut self, task_id: String, description: String, tool_use_id: Option<String>) {
        if self.runs.iter().any(|run| run.task_id == task_id) {
            return;
        }
        self.runs.push(AgentRun {
            task_id,
            description: description.into(),
            kind: None,
            background: true,
            shell: true,
            tool_use_id,
            started: Instant::now(),
            activity: None,
            tool_uses: 0,
            tokens: 0,
            ended: None,
            exit_code: None,
            report: None,
            output_file: None,
            open: false,
            output: None,
            read_at: None,
            output_scroll: ScrollHandle::new(),
        });
    }

    /// The background commands; for a CLI that does not report subagents, the only runs.
    pub fn commands(&self) -> impl Iterator<Item = &AgentRun> {
        self.runs.iter().filter(|run| run.shell)
    }

    /// A progress line; an id that never started (a shell of a subagent) is ignored.
    pub fn progress(&mut self, task_id: &str, activity: Option<String>, tool_uses: Option<u64>, tokens: Option<u64>) {
        let Some(run) = self.runs.iter_mut().find(|run| run.task_id == task_id && run.ended.is_none()) else {
            return;
        };
        if let Some(activity) = activity {
            run.activity = Some(activity.into());
        }
        run.tool_uses = tool_uses.unwrap_or(run.tool_uses);
        run.tokens = tokens.unwrap_or(run.tokens);
    }

    /// A subagent ended. The id of the call that started it, when it was running and that is
    /// known: its calls that are still open are to be closed.
    pub fn ended(&mut self, task_id: &str, outcome: AgentOutcome) -> Option<String> {
        let run = self.runs.iter_mut().find(|run| run.task_id == task_id && run.ended.is_none())?;
        run.ended = Some((outcome, Instant::now()));
        run.tool_use_id.clone()
    }

    /// The turn ended. A subagent in the foreground cannot outlive it, even when the CLI did not
    /// say how it ended; one in the background goes on.
    pub fn turn_ended(&mut self, ok: bool) {
        let now = Instant::now();
        let outcome = if ok { AgentOutcome::Completed } else { AgentOutcome::Stopped };
        for run in self.runs.iter_mut().filter(|run| run.ended.is_none() && !run.background) {
            run.ended = Some((outcome, now));
        }
    }

    /// The CLI process is gone (it crashed, or was restarted for new settings): every subagent
    /// and background command went with it.
    pub fn process_gone(&mut self) {
        let now = Instant::now();
        for run in self.runs.iter_mut().filter(|run| run.ended.is_none()) {
            run.ended = Some((AgentOutcome::Stopped, now));
        }
        self.background = 0;
        self.open_turns = 0;
        self.report_owed = false;
    }

    pub fn running(&self) -> impl Iterator<Item = &AgentRun> {
        self.runs.iter().filter(|run| run.ended.is_none())
    }

    /// The CLI began a turn; it reports what ended in the background so far.
    pub fn turn_began(&mut self) {
        self.open_turns += 1;
        self.report_owed = false;
    }

    /// One of the CLI's turns ended.
    pub fn turn_done(&mut self) {
        self.open_turns = self.open_turns.saturating_sub(1);
    }

    /// The CLI's count of background tasks changed. One that left ended: the CLI will begin a
    /// turn of its own to report it.
    pub fn background_tasks(&mut self, count: usize) {
        if count < self.background {
            self.report_owed = true;
        }
        self.background = count;
    }

    /// Claude is not done with the session yet: a subagent or command runs on, a turn is under
    /// way, or one is still to come for a background task that ended. The sound waits.
    pub fn busy(&self) -> bool {
        self.running().next().is_some() || self.background > 0 || self.open_turns > 0 || self.report_owed
    }

    /// One of the CLI's turns is under way.
    pub fn in_turn(&self) -> bool {
        self.open_turns > 0
    }

    /// Only a report is owed and nothing else runs: if no turn begins after a short wait, the
    /// CLI reported it inside a turn of its own and the session is done.
    pub fn only_report_owed(&self) -> bool {
        self.report_owed && self.running().next().is_none() && self.background == 0 && self.open_turns == 0
    }

    pub fn run_mut(&mut self, task_id: &str) -> Option<&mut AgentRun> {
        self.runs.iter_mut().find(|run| run.task_id == task_id)
    }

    /// Something changes with time: a clock runs, a finished run is to leave, or there is output
    /// to read.
    pub fn need_ticks(&self) -> bool {
        self.runs.iter().any(|run| run.ended.is_none() || !run.stays() || run.wants_output())
    }

    /// The user takes away a run that ended.
    pub fn dismiss(&mut self, task_id: &str) {
        self.runs.retain(|run| run.task_id != task_id || run.ended.is_none());
    }

    /// The user goes on with the conversation: what failed was seen. An open one stays.
    pub fn dismiss_failed(&mut self) {
        self.runs.retain(|run| run.open || !matches!(run.ended, Some((AgentOutcome::Failed, _))));
    }

    /// Forgets the runs that ended more than [`LINGER`] ago, but for the ones that stay. Whether
    /// any went.
    pub fn prune(&mut self) -> bool {
        let before = self.runs.len();
        self.runs.retain(|run| run.stays() || run.ended.is_none_or(|(_, at)| at.elapsed() < LINGER));
        self.runs.len() != before
    }
}

/// What the card lists: a run of the CLI's, or an `Agent` tool row that has no result yet (for a
/// CLI that does not report tasks).
pub struct CardRow {
    /// `None` for a tool row: its details open in the conversation.
    pub task_id: Option<String>,
    pub description: SharedString,
    pub kind: Option<SharedString>,
    pub background: bool,
    /// A background command, not a subagent.
    pub shell: bool,
    pub activity: Option<SharedString>,
    pub started: Instant,
    pub took: Duration,
    pub tool_uses: u64,
    pub ended: Option<AgentOutcome>,
    pub exit_code: Option<i64>,
    /// What shows below the row; `None` while that is closed.
    pub details: Option<Details>,
}

/// What a task was given and what came of it.
pub struct Details {
    /// The whole command, or the prompt of a subagent.
    pub given: Option<SharedString>,
    /// What the command printed (its end), or what the subagent answered.
    pub result: Option<SharedString>,
    /// Said when there is no `result`.
    pub silent: &'static str,
    pub scroll: ScrollHandle,
}

impl Details {
    fn of(run: &AgentRun, call: Option<&ToolRow>) -> Self {
        let result = if run.shell {
            run.output.clone()
        } else {
            // the call of one in the background returned at once, with no answer in it
            let answer = call.filter(|_| !run.background).and_then(|call| call.output.clone()).map(SharedString::from);
            run.report.clone().or(answer)
        };
        let silent = match (run.ended, run.shell) {
            (None, true) if run.output.is_some() => "Nothing printed yet.",
            (None, true) => "Still running: its output cannot be read yet.",
            (None, false) => "Still running: the result shows once it is done.",
            (Some(_), true) if run.output.is_some() => "No output.",
            (Some(_), true) => "Its output is not available.",
            (Some(_), false) => "No result.",
        };
        Details {
            given: call.and_then(|call| call.detail.clone()).map(SharedString::from),
            result: result.filter(|text| !text.is_empty()),
            silent,
            scroll: run.output_scroll.clone(),
        }
    }
}

impl CardRow {
    /// `call` is the tool call that started the run; only looked at while its details are open.
    pub fn of(run: &AgentRun, call: Option<&ToolRow>) -> Self {
        CardRow {
            task_id: Some(run.task_id.clone()),
            started: run.started,
            exit_code: run.exit_code,
            details: run.open.then(|| Details::of(run, call)),
            description: run.description.clone(),
            kind: run.kind.clone(),
            background: run.background,
            shell: run.shell,
            activity: run.activity.clone(),
            took: run.took(),
            tool_uses: run.tool_uses,
            ended: run.ended.map(|(outcome, _)| outcome),
        }
    }

    /// Its description, or what it is when it was given none.
    pub fn name(&self) -> SharedString {
        match (self.description.trim().is_empty(), self.shell) {
            (false, _) => self.description.clone(),
            (true, true) => "Background command".into(),
            (true, false) => "Subagent".into(),
        }
    }
}

/// The header's words: "2 subagents running", "1 subagent finished", "1 of 3 subagents failed";
/// "1 background command running" when only commands are listed, "2 tasks running" for both.
pub fn card_title(rows: &[CardRow]) -> String {
    let running = rows.iter().filter(|row| row.ended.is_none()).count();
    let failed = rows.iter().filter(|row| row.ended == Some(AgentOutcome::Failed)).count();
    let shells = rows.iter().filter(|row| row.shell).count();
    let (one, many) = if shells == 0 {
        ("subagent", "subagents")
    } else if shells == rows.len() {
        ("background command", "background commands")
    } else {
        ("task", "tasks")
    };
    let noun = |n: usize| if n == 1 { one } else { many };
    if running > 0 {
        return format!("{running} {} running", noun(running));
    }
    if failed > 0 {
        return if failed == rows.len() {
            format!("{failed} {} failed", noun(failed))
        } else {
            format!("{failed} of {} {} failed", rows.len(), noun(rows.len()))
        };
    }
    format!("{} {} finished", rows.len(), noun(rows.len()))
}

/// The second line of a row: "Explore · background · Reading LoginController.php", or
/// "background command"; once it ended first how, which has to fit: "failed with exit code 101 ·
/// background command".
pub fn row_detail(row: &CardRow) -> String {
    let state = row.ended.map(|outcome| match (outcome, row.exit_code) {
        (AgentOutcome::Failed, Some(code)) => format!("failed with exit code {code}"),
        (AgentOutcome::Failed, None) => "failed".to_string(),
        (AgentOutcome::Stopped, _) => "stopped".to_string(),
        (AgentOutcome::Completed, _) => "finished".to_string(),
    });
    let state = state.as_deref();
    if row.shell {
        return state.into_iter().chain(["background command"]).collect::<Vec<_>>().join(" · ");
    }
    let activity = row.ended.is_none().then_some(row.activity.as_deref()).flatten();
    // "general-purpose" is what a subagent is when nothing else was asked for: not worth a word
    let kind = row.kind.as_deref().filter(|kind| *kind != "general-purpose");
    [state, kind, row.background.then_some("background"), activity]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Roughly how tall the card is, so that the end of the conversation can scroll out from under
/// it.
pub fn card_height(rows: &[CardRow], folded: bool) -> Pixels {
    if folded {
        return px(46.);
    }
    let open = rows.iter().filter(|row| row.details.is_some()).count();
    px(46. + (rows.len() as f32 * ROW_HEIGHT + open as f32 * DETAILS_HEIGHT).min(list_height(rows)))
}

/// How high the list gets before it scrolls.
fn list_height(rows: &[CardRow]) -> f32 {
    MAX_ROWS * ROW_HEIGHT + if rows.iter().any(|row| row.details.is_some()) { DETAILS_HEIGHT } else { 0. }
}

/// Rows past this many scroll.
const MAX_ROWS: f32 = 5.;
const ROW_HEIGHT: f32 = 42.;
/// About how high the details of a row get: each part scrolls past its own height.
const DETAILS_HEIGHT: f32 = 240.;
const GIVEN_HEIGHT: f32 = 60.;
const RESULT_HEIGHT: f32 = 130.;

impl ClaudePanel {
    /// The card of the session `key`, at the bottom right of its conversation; `None` while it
    /// has no subagents.
    pub(super) fn render_agents_card(&self, key: u64, rows: Vec<CardRow>, mono: &SharedString, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if rows.is_empty() {
            return None;
        }
        let folded = self.agents_folded;
        let running = rows.iter().any(|row| row.ended.is_none());
        let failed = rows.iter().any(|row| row.ended == Some(AgentOutcome::Failed));
        let marker: AnyElement = if running {
            ui::status(ui::Status::Working, px(12.)).into_any_element()
        } else if failed {
            ui::status(ui::Status::Failed, px(12.)).into_any_element()
        } else {
            ui::status(ui::Status::Done, px(12.)).into_any_element()
        };
        let header = ui::press(SharedString::from(format!("claude-agents-header-{key}")), h_flex())
            .aria_label(card_title(&rows))
            .aria_expanded(!folded)
            .flex_none()
            .gap_2()
            .h(px(30.))
            .px(px(8.))
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|el| el.bg(hex(CONTROL_BG)))
            .child(div().w(px(12.)).flex_none().flex().justify_center().child(marker))
            .child(div().flex_1().min_w_0().truncate().text_color(theme::text_soft()).child(card_title(&rows)))
            .child(
                Icon::new(if folded { IconName::ChevronUp } else { IconName::ChevronDown })
                    .xsmall()
                    .flex_none()
                    .text_color(theme::muted()),
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.agents_folded = !this.agents_folded;
                cx.notify();
            }));
        let list = (!folded).then(|| {
            let items: Vec<AnyElement> = rows.iter().enumerate().map(|(ix, row)| render_row(key, ix, row, mono, cx)).collect();
            v_flex()
                .id(SharedString::from(format!("claude-agents-list-{key}")))
                .max_h(ui::list_height(px(list_height(&rows)), px(330.), window))
                .overflow_y_scroll()
                .children(items)
        });
        let surface = popover_surface("claude-agents", key, v_flex().w_full().gap(px(2.)).child(header).children(list), cx);
        Some(
            div()
                .id(SharedString::from(format!("claude-agents-{key}")))
                .absolute()
                .bottom(px(10.))
                .right(px(16.))
                .w(px(320.))
                .max_w(relative(0.9))
                .occlude()
                .child(surface)
                .into_any_element(),
        )
    }
}

pub(super) fn render_row(key: u64, ix: usize, row: &CardRow, mono: &SharedString, cx: &mut Context<ClaudePanel>) -> AnyElement {
    let status: AnyElement = match row.ended {
        None => ui::status(ui::Status::Working, px(12.)).into_any_element(),
        Some(AgentOutcome::Completed) => ui::status(ui::Status::Done, px(12.)).into_any_element(),
        Some(AgentOutcome::Failed) => ui::status(ui::Status::Failed, px(12.)).into_any_element(),
        Some(AgentOutcome::Stopped) => Icon::new(IconName::Close).xsmall().text_color(theme::muted()).into_any_element(),
    };
    let failed = row.ended == Some(AgentOutcome::Failed);
    let open = row.details.is_some();
    let detail = row_detail(row);
    let took = logic::clock(row.took);
    let said = [row.name().as_ref(), detail.as_str(), took.as_str()].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(", ");
    let stats = [Some(took), (row.tool_uses > 0).then(|| tools_label(row.tool_uses))]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
    let id = |part: &str| SharedString::from(format!("claude-agent-{part}{key}-{ix}"));
    let small = || div().flex_none().size(px(16.)).flex().items_center().justify_center();
    // one that ended and stays can be taken away
    let dismiss = row.task_id.clone().filter(|_| row.ended.is_some() && (failed || open)).map(|task_id| {
        ui::press(id("dismiss-"), small())
            .rounded(px(4.))
            .cursor_pointer()
            .hover(|el| el.bg(theme::border_input()))
            .aria_label("Remove from the list")
            .explain("Remove from the list")
            .child(ui::glyph(assets::ICON_CLOSE, px(10.), theme::muted()))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.dismiss_task(key, &task_id, cx);
            }))
    });
    let line = ui::press(id(""), h_flex())
        .aria_label(said)
        .flex_none()
        .items_start()
        .gap(px(9.))
        .h(px(ROW_HEIGHT))
        .px(px(10.))
        .py(px(5.))
        .rounded(px(6.))
        .when(row.ended.is_some() && !failed && !open, |el| el.opacity(0.65))
        .child(div().w(px(12.)).mt(px(2.)).flex_none().flex().justify_center().child(status))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(1.))
                .child(div().id(id("name-")).truncate().child(row.name()).explain_full(row.name()))
                .when(!detail.is_empty(), |col| {
                    let colour = if failed { theme::red_text() } else { theme::muted() };
                    col.child(div().id(id("detail-")).truncate().text_size(theme::font_small()).text_color(colour).child(detail.clone()).explain_full(detail))
                }),
        )
        .child(div().flex_none().mt(px(1.)).font_family(mono.clone()).text_size(theme::font_tiny()).text_color(theme::muted()).child(stats))
        .children(dismiss);
    let line = match row.task_id.clone() {
        Some(task_id) => line
            .aria_expanded(open)
            .cursor_pointer()
            .hover(|el| el.bg(theme::hover()))
            .child(small().child(Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight }).xsmall().text_color(theme::muted())))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_task(key, &task_id, cx))),
        None => line.role(Role::Label),
    };
    let details = row.details.as_ref().map(|details| {
        let (given, result) = if row.shell { ("Command", "Output") } else { ("Prompt", "Result") };
        v_flex()
            .flex_none()
            .mx(px(4.))
            .mb(px(4.))
            .rounded(px(6.))
            .border_1()
            .border_color(theme::border())
            .text_size(theme::font_small())
            .children(details.given.clone().map(|text| detail_part(id("given-"), given, text, px(GIVEN_HEIGHT), None, mono)))
            .map(|parts| match details.result.clone() {
                Some(text) => parts.child(detail_part(id("result-"), result, text, px(RESULT_HEIGHT), Some(&details.scroll), mono)),
                None => parts.child(div().px(px(10.)).py(px(8.)).text_color(theme::muted()).child(details.silent)),
            })
    });
    v_flex().flex_none().child(line).children(details).into_any_element()
}

fn tools_label(count: u64) -> String {
    if count == 1 { "1 tool".to_string() } else { format!("{count} tools") }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use tandom_core::api::AgentOutcome;

    use super::{card_title, row_detail, Agents, CardRow, LINGER};

    fn row(ended: Option<AgentOutcome>) -> CardRow {
        CardRow {
            task_id: None,
            description: "Find the login form".into(),
            kind: None,
            background: false,
            shell: false,
            activity: None,
            started: Instant::now(),
            took: Duration::ZERO,
            tool_uses: 0,
            ended,
            exit_code: None,
            details: None,
        }
    }

    fn command(ended: Option<AgentOutcome>) -> CardRow {
        CardRow { description: "Build the release app".into(), background: true, shell: true, ..row(ended) }
    }

    #[test]
    fn a_run_lives_from_start_to_its_end_and_lingers() {
        let mut agents = Agents::default();
        agents.started("a1".into(), "Find the login form".into(), Some("Explore".into()), false, None);
        agents.started("a1".into(), "again".into(), None, false, None);
        agents.started("a2".into(), "Review the routes".into(), None, true, None);
        assert!(agents.reported);
        assert_eq!(agents.runs.len(), 2);

        agents.progress("a1", Some("Reading login.php".into()), Some(3), Some(1200));
        agents.progress("shell-of-a1", Some("ls".into()), Some(9), None);
        assert_eq!(agents.runs[0].activity.as_deref(), Some("Reading login.php"));
        assert_eq!(agents.runs[0].tool_uses, 3);

        agents.ended("a1", AgentOutcome::Completed);
        assert_eq!(agents.running().count(), 1);
        // a finished run stays a while, with its outcome
        assert!(!agents.prune());
        agents.runs[0].ended = Some((AgentOutcome::Completed, Instant::now() - LINGER));
        assert!(agents.prune());
        assert_eq!(agents.runs.len(), 1);
    }

    #[test]
    fn the_end_of_a_turn_ends_only_the_foreground() {
        let mut agents = Agents::default();
        agents.started("fg".into(), "a".into(), None, false, None);
        agents.started("bg".into(), "b".into(), None, true, None);
        agents.turn_ended(false);
        assert_eq!(agents.runs[0].ended.map(|(o, _)| o), Some(AgentOutcome::Stopped));
        assert!(agents.runs[1].ended.is_none());
        agents.process_gone();
        assert_eq!(agents.runs[1].ended.map(|(o, _)| o), Some(AgentOutcome::Stopped));
    }

    #[test]
    fn busy_until_the_cli_reported_every_background_task() {
        // a background subagent ended while the user's turn ran: the CLI ends that turn, then
        // begins one of its own to report it
        let mut agents = Agents::default();
        agents.turn_began();
        agents.background_tasks(1);
        agents.started("bg".into(), "b".into(), None, true, None);
        agents.ended("bg", AgentOutcome::Completed);
        agents.background_tasks(0);
        agents.turn_done();
        assert!(agents.busy());
        assert!(agents.only_report_owed());
        agents.turn_began();
        assert!(agents.busy());
        assert!(!agents.only_report_owed());
        agents.turn_done();
        assert!(!agents.busy());

        // the report's turn can begin before the user's has ended
        let mut agents = Agents::default();
        agents.turn_began();
        agents.background_tasks(2);
        agents.background_tasks(1);
        agents.turn_began();
        agents.turn_done();
        assert!(agents.busy());
        agents.turn_done();
        // the other task still runs
        assert!(agents.busy());
        agents.background_tasks(0);
        agents.turn_began();
        agents.turn_done();
        assert!(!agents.busy());

        // a task the CLI counts but that has no run here (a monitor) keeps it busy too
        let mut agents = Agents::default();
        agents.background_tasks(1);
        assert!(agents.busy());
        agents.process_gone();
        assert!(!agents.busy());
    }

    #[test]
    fn background_commands_are_runs_too() {
        let mut agents = Agents::default();
        agents.command_started("b1".into(), "Build the release app".into(), Some("toolu_1".into()));
        agents.command_started("b1".into(), "again".into(), None);
        // not a sign that the CLI reports subagents: their tool rows still count
        assert!(!agents.reported);
        assert_eq!(agents.commands().count(), 1);
        // a command in the background outlives the turn, not the process
        agents.turn_ended(true);
        assert_eq!(agents.running().count(), 1);
        assert_eq!(agents.ended("b1", AgentOutcome::Failed).as_deref(), Some("toolu_1"));
        assert_eq!(agents.runs[0].ended.map(|(o, _)| o), Some(AgentOutcome::Failed));
    }

    #[test]
    fn titles() {
        assert_eq!(card_title(&[row(None)]), "1 subagent running");
        assert_eq!(card_title(&[row(None), row(Some(AgentOutcome::Completed))]), "1 subagent running");
        assert_eq!(card_title(&[row(None), row(None)]), "2 subagents running");
        assert_eq!(card_title(&[row(Some(AgentOutcome::Completed)), row(Some(AgentOutcome::Completed))]), "2 subagents finished");
        assert_eq!(card_title(&[row(Some(AgentOutcome::Failed))]), "1 subagent failed");
        assert_eq!(card_title(&[row(Some(AgentOutcome::Failed)), row(Some(AgentOutcome::Completed))]), "1 of 2 subagents failed");
        assert_eq!(card_title(&[command(None)]), "1 background command running");
        assert_eq!(card_title(&[command(Some(AgentOutcome::Completed))]), "1 background command finished");
        assert_eq!(card_title(&[command(None), row(None)]), "2 tasks running");
        assert_eq!(card_title(&[command(Some(AgentOutcome::Failed)), row(Some(AgentOutcome::Completed))]), "1 of 2 tasks failed");
    }

    #[test]
    fn details() {
        let mut busy = row(None);
        busy.kind = Some("Explore".into());
        busy.background = true;
        busy.activity = Some("Reading login.php".into());
        assert_eq!(row_detail(&busy), "Explore · background · Reading login.php");
        // a finished one says how it ended, not what it last did
        busy.ended = Some(AgentOutcome::Failed);
        assert_eq!(row_detail(&busy), "failed · Explore · background");
        assert_eq!(row_detail(&row(Some(AgentOutcome::Completed))), "finished");
        let mut plain = row(None);
        plain.kind = Some("general-purpose".into());
        assert_eq!(row_detail(&plain), "");
        assert_eq!(row_detail(&command(None)), "background command");
        assert_eq!(row_detail(&command(Some(AgentOutcome::Completed))), "finished · background command");
        assert_eq!(row_detail(&command(Some(AgentOutcome::Stopped))), "stopped · background command");
        assert_eq!(row_detail(&command(Some(AgentOutcome::Failed))), "failed · background command");
        let failed = CardRow { exit_code: Some(101), ..command(Some(AgentOutcome::Failed)) };
        assert_eq!(row_detail(&failed), "failed with exit code 101 · background command");
        // one that came without a description still says what it is
        assert_eq!(CardRow { description: " ".into(), ..command(None) }.name(), "Background command");
        assert_eq!(CardRow { description: "".into(), ..row(None) }.name(), "Subagent");
        assert_eq!(command(None).name(), "Build the release app");
    }

    /// The agents with one background command that ended `ago`.
    fn ended_command(outcome: AgentOutcome, ago: Duration) -> Agents {
        let mut agents = Agents::default();
        agents.command_started("b1".into(), "Build".into(), None);
        agents.runs[0].ended = Some((outcome, Instant::now() - ago));
        agents
    }

    #[test]
    fn a_failed_background_task_stays_until_it_was_seen() {
        let mut agents = ended_command(AgentOutcome::Failed, LINGER);
        assert!(!agents.prune());
        // nothing moves any more: no redraw every second for it, and the session is done
        assert!(!agents.need_ticks() && !agents.busy());
        agents.dismiss_failed();
        assert!(agents.runs.is_empty());

        let mut agents = ended_command(AgentOutcome::Failed, LINGER);
        agents.dismiss("other");
        assert_eq!(agents.runs.len(), 1);
        agents.dismiss("b1");
        assert!(agents.runs.is_empty());

        // one that runs cannot be taken away
        agents.command_started("b2".into(), "Serve".into(), None);
        agents.dismiss("b2");
        agents.dismiss_failed();
        assert_eq!(agents.running().count(), 1);

        // in the foreground its tool row says that it failed
        let mut agents = Agents::default();
        agents.started("fg".into(), "a".into(), None, false, None);
        agents.runs[0].ended = Some((AgentOutcome::Failed, Instant::now() - LINGER));
        assert!(agents.prune());
    }

    #[test]
    fn an_open_task_stays_and_is_read_to_its_end() {
        let mut agents = ended_command(AgentOutcome::Completed, LINGER);
        assert!(!agents.runs[0].wants_output());
        agents.runs[0].open = true;
        assert!(!agents.prune());
        assert!(agents.runs[0].wants_output() && agents.need_ticks());
        // read just before it ended: the last lines can be missing
        agents.runs[0].read_at = Some(Instant::now() - LINGER);
        assert!(agents.runs[0].wants_output());
        agents.runs[0].read_at = Some(Instant::now());
        assert!(!agents.runs[0].wants_output() && !agents.need_ticks());
        assert!(agents.runs[0].printed("done".into()));
        assert!(!agents.runs[0].printed("done".into()));
        // closed, it leaves as any other
        agents.runs[0].open = false;
        assert!(agents.prune());
    }

    #[test]
    fn what_the_details_say() {
        let mut agents = Agents::default();
        agents.command_started("b1".into(), "Build".into(), None);
        let run = &mut agents.runs[0];
        assert!(CardRow::of(run, None).details.is_none());
        run.open = true;
        let says = |run: &super::AgentRun| CardRow::of(run, None).details.map(|details| (details.result, details.silent)).unwrap();
        assert_eq!(says(run), (None, "Still running: its output cannot be read yet."));
        run.printed(String::new());
        assert_eq!(says(run), (None, "Nothing printed yet."));
        run.printed("Compiling".into());
        assert_eq!(says(run).0.as_deref(), Some("Compiling"));
        run.printed(String::new());
        run.ended = Some((AgentOutcome::Completed, Instant::now()));
        assert_eq!(says(run), (None, "No output."));

        agents.started("a1".into(), "Review".into(), None, true, None);
        let run = &mut agents.runs[1];
        run.open = true;
        assert_eq!(says(run), (None, "Still running: the result shows once it is done."));
        run.report = Some("All good".into());
        assert_eq!(says(run).0.as_deref(), Some("All good"));
    }
}
