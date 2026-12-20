//! The agent's own task list: the steps it wrote down for the work at hand and how far it is.
//!
//! A CLI line gives a [`TodoStep`] (one change), and a [`TodoList`] applies the steps in the
//! order they come. The list is the UI's to keep: this module holds no state of its own.
//!
//! # Where the steps come from
//!
//! **Claude Code.** Checked with a real CLI (v2.1.332, 2026-12-20, tiny prompts in an empty temp
//! folder, `-p --output-format stream-json --verbose`):
//!
//! - For the current models the CLI offers no task-list tool at all in a `-p` run (its `init`
//!   line lists none, and its tool search finds none). With `CLAUDE_CODE_ENABLE_TODO_TOOLS=1`
//!   in its environment ([`ENABLE_ENV`]; the name was read from the CLI's binary, no page
//!   documents it) it offers `TaskCreate`, `TaskUpdate`, `TaskList` and `TaskGet`.
//! - `TaskCreate` has the input `{"subject", "description", "activeForm"}`. The task's id is
//!   only in its result: the `user` line of the `tool_result` has, at the top level,
//!   `"tool_use_result": {"task": {"id": "1", "subject": ..}}` (the result's own text is
//!   `Task #1 created successfully: ..`).
//! - `TaskUpdate` has the input `{"taskId": "1", "status": "in_progress"}`; `status` is one of
//!   `pending`, `in_progress`, `completed`. That `subject` and `activeForm` can be changed the
//!   same way, and that the status `deleted` removes a task, was read from the tool's
//!   description, not seen in a run.
//! - `TodoWrite` (`{"todos": [{"content", "status", "activeForm"}]}`, the whole list every
//!   time) is the older tool. This CLI did not offer it in any run; it is parsed because older
//!   CLIs and models use it. Not seen in a run.
//!
//! **Codex.** `codex exec --json` (v0.177.4) names a `todo_list` item type in its binary; the
//! published shape is `{"type": "todo_list", "items": [{"text", "completed"}]}`, the whole list
//! on `item.started`, `item.updated` and `item.completed`. Not seen in a run: a prompt that
//! asked for a plan printed no such item. It has no "in progress".

use serde_json::Value;

/// The variable that makes the Claude Code CLI offer its task-list tools in a `-p` run, set to
/// `1` (see the module docs).
pub const ENABLE_ENV: &str = "CLAUDE_CODE_ENABLE_TODO_TOOLS";

/// How far one task is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

/// One task of the agent's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Todo {
    /// The CLI's id of the task, which a later update names; `None` when the CLI sends the
    /// whole list every time.
    pub id: Option<String>,
    /// What is to be done: "Run the tests".
    pub text: String,
    /// The same while it is being done ("Running the tests"), when the agent gave it.
    pub active: Option<String>,
    pub status: TodoStatus,
}

impl Todo {
    /// What to show for it: `active` while it is in progress, `text` otherwise.
    pub fn label(&self) -> &str {
        match (&self.active, self.status) {
            (Some(active), TodoStatus::InProgress) => active,
            _ => &self.text,
        }
    }
}

/// One change to the task list, as a line of the CLI tells it. Apply with [`TodoList::apply`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TodoStep {
    /// The whole list, as it is now.
    Replace(Vec<Todo>),
    /// The agent asks for a new task (the tool call `call`). Its id follows in
    /// [`Created`](TodoStep::Created); until then it is not in the list.
    Create { call: String, text: String, active: Option<String> },
    /// The task asked for by `call` exists and has this id. `text` is the CLI's own copy of
    /// its subject, for when the [`Create`](TodoStep::Create) was never seen.
    Created { call: String, id: String, text: Option<String> },
    /// A task changed: every `Some` replaces what was there. `deleted` takes it off the list.
    Update { id: String, status: Option<TodoStatus>, text: Option<String>, active: Option<String>, deleted: bool },
}

/// The agent's task list, built from the [`TodoStep`]s of a conversation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TodoList {
    todos: Vec<Todo>,
    /// Tasks asked for whose id is not known yet: the call, the text, the active form.
    creating: Vec<(String, String, Option<String>)>,
}

impl TodoList {
    /// The tasks, in the order the agent made them.
    pub fn items(&self) -> &[Todo] {
        &self.todos
    }

    pub fn is_empty(&self) -> bool {
        self.todos.is_empty()
    }

    /// How many tasks are completed.
    pub fn done(&self) -> usize {
        self.todos.iter().filter(|todo| todo.status == TodoStatus::Completed).count()
    }

    /// There are tasks and every one is completed.
    pub fn all_done(&self) -> bool {
        !self.todos.is_empty() && self.done() == self.todos.len()
    }

    /// The task the agent works on now: the first one in progress.
    pub fn current(&self) -> Option<&Todo> {
        self.todos.iter().find(|todo| todo.status == TodoStatus::InProgress)
    }

    /// Forgets every task.
    pub fn clear(&mut self) {
        self.todos.clear();
        self.creating.clear();
    }

    /// Applies one step. Returns whether the list changed (what [`items`](Self::items) gives).
    /// An update of a task that is not on the list changes nothing.
    pub fn apply(&mut self, step: TodoStep) -> bool {
        match step {
            TodoStep::Replace(todos) => {
                self.creating.clear();
                let changed = self.todos != todos;
                self.todos = todos;
                changed
            }
            TodoStep::Create { call, text, active } => {
                self.creating.retain(|(known, ..)| *known != call);
                self.creating.push((call, text, active));
                false
            }
            TodoStep::Created { call, id, text } => {
                let asked = self.creating.iter().position(|(known, ..)| *known == call).map(|at| self.creating.remove(at));
                let (text, active) = match (asked, text) {
                    (Some((_, text, active)), _) => (text, active),
                    (None, Some(text)) => (text, None),
                    (None, None) => return false,
                };
                if self.todos.iter().any(|todo| todo.id.as_deref() == Some(id.as_str())) {
                    return false;
                }
                // a task after everything was done starts a new list
                if self.all_done() {
                    self.todos.clear();
                }
                self.todos.push(Todo { id: Some(id), text, active, status: TodoStatus::Pending });
                true
            }
            TodoStep::Update { id, status, text, active, deleted } => {
                let Some(at) = self.todos.iter().position(|todo| todo.id.as_deref() == Some(id.as_str())) else {
                    return false;
                };
                if deleted {
                    self.todos.remove(at);
                    return true;
                }
                let todo = &mut self.todos[at];
                let before = todo.clone();
                if let Some(status) = status {
                    todo.status = status;
                }
                if let Some(text) = text {
                    todo.text = text;
                }
                if active.is_some() {
                    todo.active = active;
                }
                *todo != before
            }
        }
    }
}

/// Whether `name` is one of Claude Code's task-list tools: their calls are shown as the list,
/// not as rows of the conversation.
pub fn is_todo_tool(name: &str) -> bool {
    matches!(name, "TodoWrite" | "TaskCreate" | "TaskUpdate" | "TaskList" | "TaskGet")
}

/// The step a `tool_use` block of Claude Code gives: the call `id` of the tool `name` with
/// `input`. `None` for other tools, and for a call that says nothing usable.
pub(crate) fn claude_tool_use(name: &str, id: Option<&str>, input: &Value) -> Option<TodoStep> {
    match name {
        "TodoWrite" => {
            let todos = input.get("todos")?.as_array()?;
            Some(TodoStep::Replace(
                todos
                    .iter()
                    .filter_map(|todo| {
                        let text = text_field(todo, "content")?;
                        let status = str_field(todo, "status").and_then(status).unwrap_or(TodoStatus::Pending);
                        Some(Todo { id: None, text, active: text_field(todo, "activeForm"), status })
                    })
                    .collect(),
            ))
        }
        "TaskCreate" => Some(TodoStep::Create {
            call: id.filter(|id| !id.is_empty())?.to_string(),
            text: text_field(input, "subject")?,
            active: text_field(input, "activeForm"),
        }),
        "TaskUpdate" => {
            let state = str_field(input, "status");
            Some(TodoStep::Update {
                id: id_field(input, "taskId")?,
                status: state.and_then(status),
                text: text_field(input, "subject"),
                active: text_field(input, "activeForm"),
                deleted: state == Some("deleted"),
            })
        }
        _ => None,
    }
}

/// The step a `tool_result` of Claude Code gives: `line` is its whole `user` line, `call` the
/// `tool_use_id` of the result block and `text` that block's own text. Only the result of a
/// `TaskCreate` gives one (see the module docs).
pub(crate) fn claude_tool_result(line: &Value, call: &str, text: &str) -> Option<TodoStep> {
    if call.is_empty() {
        return None;
    }
    if let Some(task) = line.get("tool_use_result").and_then(|result| result.get("task")) {
        if let Some(id) = id_field(task, "id") {
            return Some(TodoStep::Created { call: call.to_string(), id, text: text_field(task, "subject") });
        }
    }
    // the same, read from the result's text: "Task #1 created successfully: Alpha step"
    let rest = text.trim().strip_prefix("Task #")?;
    let (id, rest) = rest.split_once(' ')?;
    let subject = rest.strip_prefix("created successfully")?.trim_start_matches(':').trim();
    (!id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric())).then(|| TodoStep::Created {
        call: call.to_string(),
        id: id.to_string(),
        text: (!subject.is_empty()).then(|| subject.to_string()),
    })
}

/// The step a `todo_list` item of `codex exec --json` gives: the whole list. `None` for other
/// items.
pub(crate) fn codex_item(item: &Value) -> Option<TodoStep> {
    if str_field(item, "type") != Some("todo_list") {
        return None;
    }
    let items = item.get("items")?.as_array()?;
    Some(TodoStep::Replace(
        items
            .iter()
            .filter_map(|todo| {
                let done = todo.get("completed").and_then(Value::as_bool).unwrap_or(false);
                let status = if done { TodoStatus::Completed } else { TodoStatus::Pending };
                Some(Todo { id: None, text: text_field(todo, "text")?, active: None, status })
            })
            .collect(),
    ))
}

fn status(name: &str) -> Option<TodoStatus> {
    match name {
        "pending" => Some(TodoStatus::Pending),
        "in_progress" => Some(TodoStatus::InProgress),
        "completed" => Some(TodoStatus::Completed),
        _ => None,
    }
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// A text field on one line, trimmed; `None` when it is missing or empty.
fn text_field(value: &Value, key: &str) -> Option<String> {
    let text = str_field(value, key)?.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(text)
}

/// An id, written as a string or as a number.
fn id_field(value: &Value, key: &str) -> Option<String> {
    match value.get(key)? {
        Value::String(id) => Some(id.trim().to_string()).filter(|id| !id.is_empty()),
        Value::Number(id) => Some(id.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn todo(id: &str, text: &str, status: TodoStatus) -> Todo {
        Todo { id: Some(id.into()), text: text.into(), active: None, status }
    }

    /// A list with the tasks `texts`, ids "1", "2", ...
    fn list(texts: &[&str]) -> TodoList {
        let mut list = TodoList::default();
        for (ix, text) in texts.iter().enumerate() {
            let call = format!("call{ix}");
            list.apply(TodoStep::Create { call: call.clone(), text: text.to_string(), active: None });
            assert!(list.apply(TodoStep::Created { call, id: (ix + 1).to_string(), text: None }));
        }
        list
    }

    fn set(list: &mut TodoList, id: &str, status: TodoStatus) -> bool {
        list.apply(TodoStep::Update { id: id.into(), status: Some(status), text: None, active: None, deleted: false })
    }

    // The lines below are the ones a real CLI printed (v2.1.332, 2026-12-20), shortened.
    #[test]
    fn a_task_is_listed_once_its_result_names_its_id() {
        let mut list = TodoList::default();
        let input = json!({"subject": "Alpha step", "description": "Alpha step", "activeForm": "Running Alpha step"});
        let create = claude_tool_use("TaskCreate", Some("toolu_013"), &input).unwrap();
        assert_eq!(create, TodoStep::Create { call: "toolu_013".into(), text: "Alpha step".into(), active: Some("Running Alpha step".into()) });
        assert!(!list.apply(create));
        assert!(list.is_empty());

        let line = json!({"type": "user", "tool_use_result": {"task": {"id": "1", "subject": "Alpha step", "description": "Alpha step"}}});
        let created = claude_tool_result(&line, "toolu_013", "Task #1 created successfully: Alpha step").unwrap();
        assert!(list.apply(created.clone()));
        assert_eq!(list.items(), [Todo { id: Some("1".into()), text: "Alpha step".into(), active: Some("Running Alpha step".into()), status: TodoStatus::Pending }]);
        // the same result twice adds nothing
        assert!(!list.apply(created));
        assert_eq!(list.items().len(), 1);
    }

    #[test]
    fn the_id_is_also_read_from_the_text_of_the_result() {
        let created = claude_tool_result(&json!({"type": "user"}), "c", "Task #7 created successfully: Beta step");
        assert_eq!(created, Some(TodoStep::Created { call: "c".into(), id: "7".into(), text: Some("Beta step".into()) }));
        assert_eq!(claude_tool_result(&json!({}), "c", "Updated task #1 status"), None);
        assert_eq!(claude_tool_result(&json!({}), "c", "hello\n"), None);
        assert_eq!(claude_tool_result(&json!({"tool_use_result": {"task": {"id": 3}}}), "", ""), None);
        // a result whose call was never seen still gives the task, by the CLI's copy of its subject
        let mut list = TodoList::default();
        assert!(list.apply(TodoStep::Created { call: "x".into(), id: "7".into(), text: Some("Beta step".into()) }));
        assert!(!list.apply(TodoStep::Created { call: "y".into(), id: "8".into(), text: None }));
        assert_eq!(list.items(), [todo("7", "Beta step", TodoStatus::Pending)]);
    }

    #[test]
    fn updates_change_the_task_they_name() {
        let mut list = list(&["Alpha step", "Beta step"]);
        let update = claude_tool_use("TaskUpdate", Some("t"), &json!({"taskId": "1", "status": "in_progress"})).unwrap();
        assert!(list.apply(update.clone()));
        assert!(!list.apply(update), "the same update again changes nothing");
        assert_eq!(list.current().map(|todo| todo.text.as_str()), Some("Alpha step"));
        assert!(set(&mut list, "1", TodoStatus::Completed));
        assert_eq!((list.done(), list.all_done(), list.current()), (1, false, None));
        // a task that is not on the list (made before the app started)
        assert!(!set(&mut list, "9", TodoStatus::Completed));
        // a number as id, a new subject, an unknown status
        let renamed = claude_tool_use("TaskUpdate", None, &json!({"taskId": 2, "subject": " Beta,\n again ", "status": "blocked"})).unwrap();
        assert!(list.apply(renamed));
        assert_eq!(list.items()[1], todo("2", "Beta, again", TodoStatus::Pending));
        let deleted = claude_tool_use("TaskUpdate", None, &json!({"taskId": "2", "status": "deleted"})).unwrap();
        assert!(list.apply(deleted));
        assert_eq!(list.items(), [todo("1", "Alpha step", TodoStatus::Completed)]);
        assert_eq!(claude_tool_use("TaskUpdate", None, &json!({"status": "completed"})), None);
    }

    #[test]
    fn a_task_made_after_all_were_done_starts_a_new_list() {
        let mut list = list(&["Alpha step", "Beta step"]);
        set(&mut list, "1", TodoStatus::Completed);
        list.apply(TodoStep::Create { call: "c".into(), text: "Gamma step".into(), active: None });
        list.apply(TodoStep::Created { call: "c".into(), id: "3".into(), text: None });
        assert_eq!(list.items().len(), 3, "one is still open: the list goes on");
        set(&mut list, "2", TodoStatus::Completed);
        set(&mut list, "3", TodoStatus::Completed);
        assert!(list.all_done());
        // two asked for at once: the first one starts the new list, the second joins it
        list.apply(TodoStep::Create { call: "d".into(), text: "Delta step".into(), active: None });
        list.apply(TodoStep::Create { call: "e".into(), text: "Epsilon step".into(), active: None });
        list.apply(TodoStep::Created { call: "d".into(), id: "4".into(), text: None });
        list.apply(TodoStep::Created { call: "e".into(), id: "5".into(), text: None });
        assert_eq!(list.items(), [todo("4", "Delta step", TodoStatus::Pending), todo("5", "Epsilon step", TodoStatus::Pending)]);
    }

    #[test]
    fn todo_write_replaces_the_list() {
        let input = json!({"todos": [
            {"content": "Read the code", "status": "completed", "activeForm": "Reading the code"},
            {"content": "Write the fix", "status": "in_progress", "activeForm": "Writing the fix"},
            {"content": "  ", "status": "pending"},
            {"content": "Run the tests"}
        ]});
        let mut list = list(&["Old"]);
        assert!(list.apply(claude_tool_use("TodoWrite", None, &input).unwrap()));
        let labels: Vec<&str> = list.items().iter().map(Todo::label).collect();
        assert_eq!(labels, ["Read the code", "Writing the fix", "Run the tests"]);
        assert_eq!(list.items()[2].status, TodoStatus::Pending);
        assert!(!list.apply(claude_tool_use("TodoWrite", None, &input).unwrap()));
        assert_eq!(claude_tool_use("TodoWrite", None, &json!({})), None);
        assert_eq!(claude_tool_use("Bash", Some("b"), &json!({"command": "ls"})), None);
    }

    #[test]
    fn a_codex_todo_list_replaces_the_list() {
        let item = json!({"id": "item_2", "type": "todo_list", "items": [{"text": "Alpha step", "completed": true}, {"text": "Beta step", "completed": false}]});
        let mut list = TodoList::default();
        assert!(list.apply(codex_item(&item).unwrap()));
        let plain = |text: &str, status| Todo { id: None, text: text.into(), active: None, status };
        assert_eq!(list.items(), [plain("Alpha step", TodoStatus::Completed), plain("Beta step", TodoStatus::Pending)]);
        assert_eq!(codex_item(&json!({"type": "agent_message", "text": "done"})), None);
    }

    #[test]
    fn only_the_task_list_tools_are_todo_tools() {
        assert!(["TodoWrite", "TaskCreate", "TaskUpdate", "TaskList", "TaskGet"].into_iter().all(is_todo_tool));
        // `Task` starts a subagent and `TaskStop` ends a background task
        assert!(!["Task", "TaskStop", "Agent", "Bash", ""].into_iter().any(is_todo_tool));
    }
}
