//! The agent's own task list ([`ClaudeEvent::Todo`]), as a card above the input: every task
//! with a mark for done, in progress or still to do, and "2 of 5" in its header. A click on the
//! header folds it to that one line (then with the task that runs now); the ✕ takes the list
//! away until the agent changes it again.
//!
//! The calls of the task-list tools are not rows of the conversation: the card shows them.
//! A list on which everything is done goes when the next prompt is sent.
//!
//! [`ClaudeEvent::Todo`]: tandom_core::api::ClaudeEvent::Todo

use gpui_kit::component::{h_flex, v_flex, Icon, IconName, Sizable as _};
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{prelude::FluentBuilder as _, *};
use tandom_core::api::{AgentOutcome, Todo, TodoList, TodoStatus};

use crate::access::Explained as _;
use super::session::Session;
use super::{on_raised, ClaudePanel};
use crate::theme::{self, px};
use crate::ui;

/// Tasks past this many scroll.
const MAX_ROWS: f32 = 6.;
const ROW_HEIGHT: f32 = 26.;

/// The header's words: "Tasks · 2 of 5", and folded also what runs now.
pub(super) fn title(todos: &TodoList, folded: bool) -> String {
    let count = format!("Tasks · {} of {}", todos.done(), todos.items().len());
    match todos.current().filter(|_| folded) {
        Some(current) => format!("{count} · {}", current.label()),
        None => count,
    }
}

impl ClaudePanel {
    /// The task card of `session`; `None` while the agent has no list.
    pub(super) fn render_todos(&self, session: &Session, cx: &mut Context<Self>) -> Option<AnyElement> {
        let todos = &session.todos;
        if todos.is_empty() {
            return None;
        }
        let key = session.key;
        let folded = session.todos_folded;
        let running = session.running;
        let marker: AnyElement = if todos.all_done() {
            ui::status(ui::Status::Done, px(12.)).into_any_element()
        } else if running && todos.current().is_some() {
            ui::status(ui::Status::Working, px(12.)).into_any_element()
        } else {
            ui::status(ui::Status::Idle, px(12.)).into_any_element()
        };
        let fold_id = format!("claude-todos-header-{key}");
        let fold = h_flex().id(SharedString::from(fold_id.clone())).flex_1().min_w_0().gap_2().h(px(24.)).px(px(6.)).rounded(px(4.)).cursor_pointer();
        let fold = on_raised(fold, &fold_id)
            .aria_label(title(todos, folded))
            .aria_expanded(!folded)
            .child(div().w(px(12.)).flex_none().flex().justify_center().child(marker))
            .child(div().flex_1().min_w_0().truncate().text_size(theme::font_small()).text_color(theme::text_soft()).child(title(todos, folded)))
            .child(Icon::new(if folded { IconName::ChevronUp } else { IconName::ChevronDown }).xsmall().flex_none().text_color(theme::muted()))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(session) = this.session_mut(key) {
                    session.todos_folded = !session.todos_folded;
                    cx.notify();
                }
            }));
        let hide_id = format!("claude-todos-hide-{key}");
        let hide = h_flex().id(SharedString::from(hide_id.clone())).flex_none().size(px(24.)).justify_center().rounded(px(4.)).cursor_pointer().text_color(theme::muted());
        let hide = on_raised(hide, &hide_id)
            .child(Icon::new(IconName::Close).xsmall())
            .explain("Hide the task list")
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(session) = this.session_mut(key) {
                    session.todos.clear();
                    cx.notify();
                }
            }));
        let list = (!folded).then(|| {
            let rows = todos.items().iter().enumerate().map(|(ix, todo)| render_row(key, ix, todo, running));
            v_flex()
                .id(SharedString::from(format!("claude-todos-list-{key}")))
                .max_h(px(MAX_ROWS * ROW_HEIGHT))
                .overflow_y_scroll()
                .children(rows)
        });
        Some(
            v_flex()
                .id(SharedString::from(format!("claude-todos-{key}")))
                .flex_none()
                .mx(self.side())
                .mb(px(6.))
                .p(px(4.))
                .rounded(px(6.))
                .bg(theme::raised())
                .child(h_flex().gap(px(2.)).child(fold).child(hide))
                .children(list)
                .into_any_element(),
        )
    }
}

impl ClaudePanel {
    /// The tasks and subagents of the shown session as sections of agentic mode's right panel.
    pub(crate) fn render_beside(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mono = cx.theme().mono_font_family.clone();
        let Some(session) = self.sessions.get(self.active) else {
            return Vec::new();
        };
        let (key, running) = (session.key, session.running);
        let section = |title: &'static str, side: String, rows: Vec<AnyElement>| {
            v_flex()
                .flex_none()
                .border_t_1()
                .border_color(theme::border())
                .pt(px(4.))
                .pb(px(6.))
                .child(
                    h_flex()
                        .h(px(32.))
                        .px(px(16.))
                        .gap_2()
                        .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child(title))
                        .child(div().text_size(theme::font_small()).text_color(theme::muted()).child(side)),
                )
                .child(v_flex().px(px(6.)).children(rows))
                .into_any_element()
        };
        let mut sections = Vec::new();
        let todos = &session.todos;
        if !todos.is_empty() {
            let rows = todos.items().iter().enumerate().map(|(ix, todo)| render_row(key, ix, todo, running)).collect();
            sections.push(section("Tasks", format!("{} of {}", todos.done(), todos.items().len()), rows));
        }
        let mut agents = Self::agent_card_rows(session);
        // there is only room for the clock
        agents.iter_mut().for_each(|agent| agent.tool_uses = 0);
        if !agents.is_empty() {
            let left = agents.iter().filter(|row| row.ended.is_none()).count();
            let failed = agents.iter().filter(|row| row.ended == Some(AgentOutcome::Failed)).count();
            let side = match (left, failed) {
                (0, 0) => "Done".to_string(),
                (0, failed) => format!("{failed} failed"),
                (left, 0) => format!("{left} running"),
                (left, failed) => format!("{left} running, {failed} failed"),
            };
            let title = if agents.iter().any(|row| row.shell) { "In the background" } else { "Subagents" };
            sections.push(section(title, side, agents.iter().enumerate().map(|(ix, row)| super::agents::render_row(key, ix, row, &mono, cx)).collect()));
        }
        sections
    }
}

fn render_row(key: u64, ix: usize, todo: &Todo, running: bool) -> AnyElement {
    let (mark, colour): (AnyElement, Hsla) = match todo.status {
        TodoStatus::Completed => (ui::status(ui::Status::Done, px(12.)).into_any_element(), theme::muted()),
        TodoStatus::InProgress if running => (ui::status(ui::Status::Working, px(12.)).into_any_element(), theme::text()),
        TodoStatus::InProgress => (ui::status(ui::Status::Idle, px(12.)).into_any_element(), theme::text()),
        TodoStatus::Pending => (ui::status(ui::Status::Idle, px(12.)).into_any_element(), theme::text_soft()),
    };
    h_flex()
        .id(SharedString::from(format!("claude-todo-{key}-{ix}")))
        .flex_none()
        .gap(px(9.))
        .h(px(ROW_HEIGHT))
        .px(px(10.))
        .when(running && todo.status == TodoStatus::InProgress, |row| row.font_weight(FontWeight::MEDIUM))
        .child(div().w(px(12.)).flex_none().flex().justify_center().child(mark))
        .child(div().flex_1().min_w_0().truncate().text_color(colour).child(todo.label().to_string()))
        .explain(todo.text.clone())
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use tandom_core::api::{TodoList, TodoStatus, TodoStep};

    use super::title;

    #[test]
    fn the_title_counts_and_names_what_runs_when_folded() {
        let mut todos = TodoList::default();
        for (ix, text) in ["Read the code", "Write the fix"].into_iter().enumerate() {
            todos.apply(TodoStep::Create { call: ix.to_string(), text: text.into(), active: Some(format!("Doing: {text}")) });
            todos.apply(TodoStep::Created { call: ix.to_string(), id: ix.to_string(), text: None });
        }
        assert_eq!(title(&todos, true), "Tasks · 0 of 2");
        let update = |id: &str, status| TodoStep::Update { id: id.into(), status: Some(status), text: None, active: None, deleted: false };
        todos.apply(update("0", TodoStatus::Completed));
        todos.apply(update("1", TodoStatus::InProgress));
        assert_eq!(title(&todos, false), "Tasks · 1 of 2");
        assert_eq!(title(&todos, true), "Tasks · 1 of 2 · Doing: Write the fix");
    }
}
