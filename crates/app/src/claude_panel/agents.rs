//! The subagents and background commands of a session, and the card at the bottom right of the
//! conversation that lists them while they work, as PhpStorm shows its background tasks at the
//! bottom right of the window. Each row says what the subagent was asked, what it does now, how long it has run and
//! how many tools it used; a finished one keeps its outcome for [`LINGER`], then leaves. The card
//! goes when the last one has left. Its header folds it down to one line.
//!
//! What a subagent does comes from the CLI's task lines ([`ClaudeEvent::AgentStarted`] and the
//! rest). A CLI that does not print them still shows its subagents: their `Agent`/`Task` tool
//! rows that have no result yet (see [`super::ClaudePanel::agent_rows`]). Those miss the ones in
//! the background, whose tool call returns at once.
//!
//! A background command (a `Bash` call with `run_in_background`, such as a build or a dev
//! server) is a row as well, from [`ClaudeEvent::CommandStarted`]: what it was described as and
//! how long it has run. Unlike a subagent it has no steps or tool count.
//!
//! [`ClaudeEvent::AgentStarted`]: tandom_core::api::ClaudeEvent::AgentStarted
//! [`ClaudeEvent::CommandStarted`]: tandom_core::api::ClaudeEvent::CommandStarted

use std::time::{Duration, Instant};

use gpui_kit::component::{h_flex, spinner::Spinner, v_flex, Icon, IconName, Sizable as _};
use gpui_kit::{prelude::FluentBuilder as _, *};
use tandom_core::api::AgentOutcome;

use super::tokens::*;
use super::{logic, motion, popover_surface, ClaudePanel};
use crate::theme::{self, px};

/// How long a finished subagent stays in the card, with its outcome, before it leaves.
pub const LINGER: Duration = Duration::from_secs(4);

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
}

impl AgentRun {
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
        });
    }

    /// A shell command started in the background.
    pub fn command_started(&mut self, task_id: String, description: String) {
        if self.runs.iter().any(|run| run.task_id == task_id) {
            return;
        }
        self.runs.push(AgentRun {
            task_id,
            description: description.into(),
            kind: None,
            background: true,
            shell: true,
            tool_use_id: None,
            started: Instant::now(),
            activity: None,
            tool_uses: 0,
            tokens: 0,
            ended: None,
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

    /// Only a report is owed and nothing else runs: if no turn begins after a short wait, the
    /// CLI reported it inside a turn of its own and the session is done.
    pub fn only_report_owed(&self) -> bool {
        self.report_owed && self.running().next().is_none() && self.background == 0 && self.open_turns == 0
    }

    /// Forgets the runs that ended more than [`LINGER`] ago. Whether any went.
    pub fn prune(&mut self) -> bool {
        let before = self.runs.len();
        self.runs.retain(|run| run.ended.is_none_or(|(_, at)| at.elapsed() < LINGER));
        self.runs.len() != before
    }
}

/// What the card lists: a run of the CLI's, or an `Agent` tool row that has no result yet (for a
/// CLI that does not report tasks).
pub struct CardRow {
    pub description: SharedString,
    pub kind: Option<SharedString>,
    pub background: bool,
    /// A background command, not a subagent.
    pub shell: bool,
    pub activity: Option<SharedString>,
    pub took: Duration,
    pub tool_uses: u64,
    pub ended: Option<AgentOutcome>,
}

impl CardRow {
    pub fn of(run: &AgentRun) -> Self {
        CardRow {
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
/// "background command" (with "failed" or "stopped" once it ended that way).
pub fn row_detail(row: &CardRow) -> String {
    let state = match row.ended {
        Some(AgentOutcome::Failed) => Some("failed"),
        Some(AgentOutcome::Stopped) => Some("stopped"),
        _ => None,
    };
    if row.shell {
        return ["background command"].into_iter().chain(state).collect::<Vec<_>>().join(" · ");
    }
    let activity = row.ended.is_none().then_some(row.activity.as_deref()).flatten();
    // "general-purpose" is what a subagent is when nothing else was asked for: not worth a word
    let kind = row.kind.as_deref().filter(|kind| *kind != "general-purpose");
    [kind, row.background.then_some("background"), state, activity]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Roughly how tall the card is, so that the end of the conversation can scroll out from under
/// it.
pub fn card_height(rows: usize, folded: bool) -> Pixels {
    let shown = if folded { 0 } else { rows.min(MAX_ROWS) };
    px(46. + shown as f32 * ROW_HEIGHT)
}

/// Rows past this many scroll.
const MAX_ROWS: usize = 5;
const ROW_HEIGHT: f32 = 42.;

impl ClaudePanel {
    /// The card of the session `key`, at the bottom right of its conversation; `None` while it
    /// has no subagents.
    pub(super) fn render_agents_card(&self, key: u64, rows: Vec<CardRow>, accent: Hsla, mono: &SharedString, cx: &mut Context<Self>) -> Option<AnyElement> {
        if rows.is_empty() {
            return None;
        }
        let folded = self.agents_folded;
        let running = rows.iter().any(|row| row.ended.is_none());
        let failed = rows.iter().any(|row| row.ended == Some(AgentOutcome::Failed));
        let marker: AnyElement = if running {
            motion::pulse_dot(px(6.), accent).into_any_element()
        } else if failed {
            Icon::new(IconName::Close).xsmall().flex_none().text_color(theme::red_text()).into_any_element()
        } else {
            Icon::new(IconName::Check).xsmall().flex_none().text_color(theme::green_text()).into_any_element()
        };
        let header = h_flex()
            .id(SharedString::from(format!("claude-agents-header-{key}")))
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
            let items = rows.iter().enumerate().map(|(ix, row)| render_row(key, ix, row, mono));
            v_flex()
                .id(SharedString::from(format!("claude-agents-list-{key}")))
                .max_h(px(MAX_ROWS as f32 * ROW_HEIGHT))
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

fn render_row(key: u64, ix: usize, row: &CardRow, mono: &SharedString) -> AnyElement {
    let status: AnyElement = match row.ended {
        None => Spinner::new().xsmall().color(theme::muted()).into_any_element(),
        Some(AgentOutcome::Completed) => Icon::new(IconName::Check).xsmall().text_color(theme::green_text()).into_any_element(),
        Some(AgentOutcome::Failed) => Icon::new(IconName::Close).xsmall().text_color(theme::red_text()).into_any_element(),
        Some(AgentOutcome::Stopped) => Icon::new(IconName::Close).xsmall().text_color(theme::muted()).into_any_element(),
    };
    let detail = row_detail(row);
    let stats = [Some(logic::clock(row.took)), (row.tool_uses > 0).then(|| tools_label(row.tool_uses))]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
    h_flex()
        .id(SharedString::from(format!("claude-agent-{key}-{ix}")))
        .flex_none()
        .items_start()
        .gap_2()
        .h(px(ROW_HEIGHT))
        .px(px(8.))
        .py(px(5.))
        .when(row.ended.is_some(), |el| el.opacity(0.65))
        .child(div().w(px(12.)).mt(px(2.)).flex_none().flex().justify_center().child(status))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(1.))
                .child(div().truncate().child(row.description.clone()))
                .when(!detail.is_empty(), |col| {
                    col.child(div().truncate().text_size(theme::font_small()).text_color(theme::muted()).child(detail))
                }),
        )
        .child(div().flex_none().mt(px(1.)).font_family(mono.clone()).text_size(theme::font_small()).text_color(theme::muted()).child(stats))
        .into_any_element()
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
        CardRow { description: "Find the login form".into(), kind: None, background: false, shell: false, activity: None, took: Duration::ZERO, tool_uses: 0, ended }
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
        agents.command_started("b1".into(), "Build the release app".into());
        agents.command_started("b1".into(), "again".into());
        // not a sign that the CLI reports subagents: their tool rows still count
        assert!(!agents.reported);
        assert_eq!(agents.commands().count(), 1);
        // a command in the background outlives the turn, not the process
        agents.turn_ended(true);
        assert_eq!(agents.running().count(), 1);
        assert_eq!(agents.ended("b1", AgentOutcome::Failed), None);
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
        assert_eq!(row_detail(&busy), "Explore · background · failed");
        assert_eq!(row_detail(&row(Some(AgentOutcome::Completed))), "");
        let mut plain = row(None);
        plain.kind = Some("general-purpose".into());
        assert_eq!(row_detail(&plain), "");
        assert_eq!(row_detail(&command(None)), "background command");
        assert_eq!(row_detail(&command(Some(AgentOutcome::Completed))), "background command");
        assert_eq!(row_detail(&command(Some(AgentOutcome::Failed))), "background command · failed");
    }
}
