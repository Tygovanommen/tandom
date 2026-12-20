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
use gpui_kit::*;
use tandom_core::api::{Todo, TodoList, TodoStatus};

use super::session::Session;
use super::{motion, on_raised, tip, ClaudePanel};
use crate::theme::{self, px};
use crate::{assets, ui};

/// Tasks past this many scroll.
const MAX_ROWS: f32 = 6.;
const ROW_HEIGHT: f32 = 24.;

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
    pub(super) fn render_todos(&self, session: &Session, accent: Hsla, cx: &mut Context<Self>) -> Option<AnyElement> {
        let todos = &session.todos;
        if todos.is_empty() {
            return None;
        }
        let key = session.key;
        let folded = session.todos_folded;
        let running = session.running;
        let marker: AnyElement = if todos.all_done() {
            Icon::new(IconName::Check).xsmall().flex_none().text_color(theme::green_text()).into_any_element()
        } else if running && todos.current().is_some() {
            motion::pulse_dot(px(6.), accent).into_any_element()
        } else {
            ui::glyph(assets::ICON_DOT, px(6.), theme::muted()).into_any_element()
        };
        let fold_id = format!("claude-todos-header-{key}");
        let fold = h_flex().id(SharedString::from(fold_id.clone())).flex_1().min_w_0().gap_2().h(px(24.)).px(px(6.)).rounded(px(4.)).cursor_pointer();
        let fold = on_raised(fold, &fold_id)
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
            .tooltip(tip("Hide the task list"))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(session) = this.session_mut(key) {
                    session.todos.clear();
                    cx.notify();
                }
            }));
        let list = (!folded).then(|| {
            let rows = todos.items().iter().enumerate().map(|(ix, todo)| render_row(key, ix, todo, running, accent));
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
                .mx_2()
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

fn render_row(key: u64, ix: usize, todo: &Todo, running: bool, accent: Hsla) -> AnyElement {
    let (mark, colour): (AnyElement, Hsla) = match todo.status {
        TodoStatus::Completed => (Icon::new(IconName::Check).xsmall().text_color(theme::green_text()).into_any_element(), theme::muted()),
        TodoStatus::InProgress if running => (motion::pulse_dot(px(6.), accent).into_any_element(), theme::text()),
        TodoStatus::InProgress => (ui::glyph(assets::ICON_DOT, px(6.), accent).into_any_element(), theme::text()),
        TodoStatus::Pending => (ui::glyph(assets::ICON_DOT, px(4.), theme::muted()).into_any_element(), theme::text_soft()),
    };
    h_flex()
        .id(SharedString::from(format!("claude-todo-{key}-{ix}")))
        .flex_none()
        .gap_2()
        .h(px(ROW_HEIGHT))
        .px(px(6.))
        .child(div().w(px(12.)).flex_none().flex().justify_center().child(mark))
        .child(div().flex_1().min_w_0().truncate().text_color(colour).child(todo.label().to_string()))
        .tooltip(tip(todo.text.clone()))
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
