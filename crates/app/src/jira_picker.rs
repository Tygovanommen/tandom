//! The Jira issues in the New worktree dialog, to name a worktree after one; it sits under the Name
//! field. It lists the issues of a [`View`] (whose, which project, …), which the user sets right here and
//! which is kept per workspace. What is typed narrows that list down, and after a moment also searches
//! the rest of Jira ("Other issues"). Signing in is for Settings → Extensions → Jira (`jira_page.rs`).

use std::time::Duration;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::Sizable as _;
use gpui_kit::*;
use tandom_core::jira::{self, Error, Found, Issue, Project, Settings, View, Who};

use crate::settings_dialog::picker;
use crate::theme::px;
use crate::{theme, ui};

pub enum JiraPickerEvent {
    Picked(Issue),
    /// The user lists other issues: remember it for this workspace.
    View(View),
    /// "Open settings": the login does not work any more.
    OpenSettings,
}

/// How long typing has to pause before Jira is asked.
pub const PAUSE: Duration = Duration::from_millis(350);

/// Something asked of Jira.
enum Asked<T> {
    Waiting,
    Got(T),
    Failed(Error),
}

impl<T> From<Result<T, Error>> for Asked<T> {
    fn from(answer: Result<T, Error>) -> Self {
        match answer {
            Ok(answer) => Asked::Got(answer),
            Err(error) => Asked::Failed(error),
        }
    }
}

pub struct JiraPicker {
    /// `acme.atlassian.net`
    site: String,
    settings: Settings,
    view: View,
    issues: Asked<Found>,
    _load: Task<()>,
    /// What the rest of Jira has for the typed text; `None` when there is nothing to search for.
    others: Option<Asked<Vec<Issue>>>,
    _search: Task<()>,
    /// The projects, once they were asked for.
    projects: Option<Asked<Vec<Project>>>,
    _projects: Task<()>,
    /// The list shows the projects to choose from instead of issues.
    choosing_project: bool,
    typed: Entity<InputState>,
    scroll: ScrollHandle,
    _typing: Subscription,
}

impl EventEmitter<JiraPickerEvent> for JiraPicker {}

/// Whether `text` has all words of `filter`.
fn has_words(text: &str, filter: &str) -> bool {
    let text = text.to_lowercase();
    filter.to_lowercase().split_whitespace().all(|word| text.contains(word))
}

fn matches(issue: &Issue, filter: &str) -> bool {
    has_words(&format!("{} {} {}", issue.key, issue.title, issue.status), filter)
}

/// Puts the issue with the typed `key` first, wherever it was found: `SHOP-12` comes before `SHOP-123`.
fn key_first<'a>(key: Option<&str>, mine: &mut Vec<&'a Issue>, others: &mut Vec<&'a Issue>) {
    let Some(key) = key else { return };
    let is_it = |issue: &&Issue| issue.key.eq_ignore_ascii_case(key);
    let found = mine.iter().position(is_it).map(|ix| mine.remove(ix)).or_else(|| others.iter().position(is_it).map(|ix| others.remove(ix)));
    if let Some(issue) = found {
        mine.insert(0, issue);
    }
}

/// The issue Enter takes: the first. While Jira is still `searching` for a typed `key` only that one will do.
fn on_enter<'a>(first: Option<&'a Issue>, key: Option<&str>, searching: bool) -> Option<&'a Issue> {
    first.filter(|issue| !searching || key.is_none_or(|key| issue.key.eq_ignore_ascii_case(key)))
}

fn small(text: impl Into<SharedString>, colour: Hsla) -> Div {
    div().text_size(theme::font_small()).text_color(colour).child(text.into())
}

fn waiting(text: &'static str) -> Div {
    div().flex().items_center().gap(px(8.)).px(px(10.)).py(px(8.)).child(Spinner::new().with_size(px(12.)).color(theme::muted())).child(small(text, theme::muted()))
}

fn note(text: impl Into<SharedString>) -> Div {
    small(text, theme::muted()).px(px(10.)).py(px(8.))
}

impl JiraPicker {
    pub fn new(site: String, settings: Settings, view: View, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let typed = cx.new(|cx| InputState::new(window, cx).placeholder("Search all issues by key or title"));
        typed.update(cx, |input, cx| input.focus(window, cx));
        let typing = cx.subscribe_in(&typed, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                this.scroll.set_offset(Point::default());
                this.search(cx);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => this.enter(window, cx),
            _ => {}
        });
        let mut this = JiraPicker {
            site,
            settings,
            view,
            issues: Asked::Waiting,
            _load: Task::ready(()),
            others: None,
            _search: Task::ready(()),
            projects: None,
            _projects: Task::ready(()),
            choosing_project: false,
            typed,
            scroll: ScrollHandle::new(),
            _typing: typing,
        };
        this.load(cx);
        this
    }

    fn text(&self, cx: &App) -> String {
        self.typed.read(cx).value().trim().to_string()
    }

    /// The only project to search in; the user's own filter has none.
    fn project(&self) -> &str {
        if self.view.who == Who::Filter { "" } else { &self.view.project }
    }

    /// The key that is typed, if it is one.
    fn key(&self, cx: &App) -> Option<String> {
        jira::typed_key(&self.text(cx), self.project())
    }

    /// Asks Jira for the issues of the view.
    fn load(&mut self, cx: &mut Context<Self>) {
        let (site, query) = (self.site.clone(), self.settings.query(&self.view));
        self.issues = Asked::Waiting;
        cx.notify();
        self._load = cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async move { jira::issues(&site, &query) }).await;
            this.update(cx, |this, cx| {
                this.issues = found.into();
                cx.notify();
            })
            .ok();
        });
    }

    /// Searches all of Jira for what is typed, once typing pauses.
    fn search(&mut self, cx: &mut Context<Self>) {
        let text = self.text(cx);
        // dropping the old task forgets its answer
        self._search = Task::ready(());
        if self.choosing_project || text.is_empty() {
            self.others = None;
            return;
        }
        self.others = Some(Asked::Waiting);
        let (site, project) = (self.site.clone(), self.project().to_string());
        self._search = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            let found = cx.background_spawn(async move { jira::search(&site, &text, &project) }).await;
            this.update(cx, |this, cx| {
                this.others = Some(found.into());
                cx.notify();
            })
            .ok();
        });
    }

    fn change(&mut self, edit: impl FnOnce(&mut View), cx: &mut Context<Self>) {
        edit(&mut self.view);
        self.scroll.set_offset(Point::default());
        cx.emit(JiraPickerEvent::View(self.view.clone()));
        self.load(cx);
        self.search(cx);
    }

    /// Shows the projects instead of the issues, or goes back to those.
    fn choose_project(&mut self, choosing: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.choosing_project = choosing;
        self.scroll.set_offset(Point::default());
        self.typed.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.set_placeholder(if choosing { "Search projects" } else { "Search all issues by key or title" }, window, cx);
            input.focus(window, cx);
        });
        self.search(cx);
        cx.notify();
        if !choosing || matches!(self.projects, Some(Asked::Waiting | Asked::Got(_))) {
            return;
        }
        self.projects = Some(Asked::Waiting);
        let site = self.site.clone();
        self._projects = cx.spawn(async move |this, cx| {
            let found = cx.background_spawn(async move { jira::projects(&site) }).await;
            this.update(cx, |this, cx| {
                this.projects = Some(found.into());
                cx.notify();
            })
            .ok();
        });
    }

    fn set_project(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        self.choose_project(false, window, cx);
        self.change(|view| view.project = key, cx);
    }

    /// The issues of the view that match what is typed, and the others Jira found.
    fn shown(&self, cx: &App) -> (Vec<&Issue>, Vec<&Issue>) {
        let text = self.text(cx);
        let mut mine: Vec<&Issue> = match &self.issues {
            Asked::Got(found) => found.issues.iter().filter(|issue| matches(issue, &text)).collect(),
            _ => Vec::new(),
        };
        let mut others: Vec<&Issue> = match &self.others {
            Some(Asked::Got(found)) => found.iter().filter(|issue| !mine.iter().any(|shown| shown.key == issue.key)).collect(),
            _ => Vec::new(),
        };
        key_first(self.key(cx).as_deref(), &mut mine, &mut others);
        (mine, others)
    }

    fn shown_projects(&self, cx: &App) -> Vec<&Project> {
        let text = self.text(cx);
        match &self.projects {
            Some(Asked::Got(projects)) => projects.iter().filter(|project| has_words(&format!("{} {}", project.key, project.name), &text)).collect(),
            _ => Vec::new(),
        }
    }

    fn enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.choosing_project {
            // with nothing typed the first row is "All projects"
            let first = if self.text(cx).is_empty() { None } else { self.shown_projects(cx).first().map(|project| project.key.clone()) };
            if let Some(key) = first {
                self.set_project(key, window, cx);
            }
            return;
        }
        let searching = matches!(self.others, Some(Asked::Waiting));
        let (mine, others) = self.shown(cx);
        let picked = on_enter(mine.first().or(others.first()).copied(), self.key(cx).as_deref(), searching).cloned();
        if let Some(issue) = picked {
            cx.emit(JiraPickerEvent::Picked(issue));
        }
    }

    /// Why Jira gave no answer, with what the user can do about it.
    fn failure(&self, error: &Error, id: &'static str, again: fn(&mut Self, &mut Window, &mut Context<Self>), cx: &mut Context<Self>) -> Div {
        let row = div().flex().items_center().gap(px(8.)).px(px(10.)).py(px(8.));
        match error {
            Error::SignIn => row
                .child(small(format!("{} does not accept the login any more.", self.site), theme::amber_text()).flex_1().min_w_0())
                .child(ui::small_button("jira-open-settings", "Open settings").on_click(cx.listener(|_, _, _, cx| cx.emit(JiraPickerEvent::OpenSettings)))),
            Error::Other(why) => row
                .child(ui::error_text(why.clone()).flex_1().min_w_0())
                .child(ui::small_button(id, "Try again").on_click(cx.listener(move |this, _, window, cx| again(this, window, cx)))),
        }
    }

    /// Whose issues, of which project, and the two boxes.
    fn render_view(&self, cx: &mut Context<Self>) -> Div {
        let mut choices = vec![(Who::Me, "Assigned to me"), (Who::Nobody, "Unassigned"), (Who::Everyone, "Everyone's")];
        if !self.settings.jql.trim().is_empty() {
            choices.push((Who::Filter, "Own filter"));
        }
        let current = self.view.who;
        let label = choices.iter().find(|(who, _)| *who == current).map_or("", |(_, label)| label);
        let entity = cx.entity();
        let who = picker("jira-who", "Issues", label.into()).h(px(26.)).w(px(132.)).dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, window, _| {
            choices.iter().fold(menu, |menu, &(who, label)| {
                let pick = window.listener_for(&entity, move |this: &mut JiraPicker, _, _, cx| this.change(|view| view.who = who, cx));
                menu.item(PopupMenuItem::new(label).checked(who == current).on_click(pick))
            })
        });
        let row = div().flex().flex_wrap().items_center().gap_x(px(10.)).gap_y(px(2.)).px(px(6.)).pb(px(6.)).child(who);
        if current == Who::Filter {
            return row;
        }
        let project = if self.view.project.is_empty() { "All projects".to_string() } else { format!("Project {}", self.view.project) };
        let tick = |id: &'static str, on: bool, label: &'static str| ui::checkbox(id, on, label, small(label, theme::text_soft())).h(px(26.)).flex_none();
        row.child(
            ui::small_button("jira-project", if self.choosing_project { "Back to issues".to_string() } else { project })
                .h(px(26.))
                .text_size(theme::font_small())
                .on_click(cx.listener(|this, _, window, cx| this.choose_project(!this.choosing_project, window, cx))),
        )
        .child(tick("jira-sprint", self.view.sprint, "In sprint").on_click(cx.listener(|this, _, _, cx| this.change(|view| view.sprint = !view.sprint, cx))))
        .child(tick("jira-to-do", self.view.to_do, "Not started").on_click(cx.listener(|this, _, _, cx| this.change(|view| view.to_do = !view.to_do, cx))))
    }

    fn issue_row(&self, id: &'static str, ix: usize, issue: &Issue, cx: &mut Context<Self>) -> AnyElement {
        let picked = issue.clone();
        ui::menu_row(ui::eid(id, ix), false)
            .aria_label(format!("{} {}, {}", issue.key, issue.title, issue.status))
            .child(div().flex_none().font_weight(FontWeight::MEDIUM).child(issue.key.clone()))
            .child(div().flex_1().min_w_0().truncate().text_color(theme::text_soft()).child(issue.title.clone()))
            .child(small(issue.status.clone(), theme::muted()).flex_none().max_w(px(110.)).truncate())
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(JiraPickerEvent::Picked(picked.clone()))))
            .into_any_element()
    }

    fn issue_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let typing = !self.text(cx).is_empty();
        let everywhere = if self.project().is_empty() { "all of Jira" } else { self.project() };
        let (mine, others) = self.shown(cx);
        let mut rows: Vec<AnyElement> = mine.iter().enumerate().map(|(ix, issue)| self.issue_row("jira-issue", ix, issue, cx)).collect();
        match &self.issues {
            Asked::Waiting => rows.push(waiting("Asking Jira for the issues…").into_any_element()),
            Asked::Failed(error) => rows.push(self.failure(error, "jira-retry", |this, _, cx| this.load(cx), cx).into_any_element()),
            Asked::Got(found) if found.issues.is_empty() && !typing => {
                let none = if self.view == View::default() { "No open issues are assigned to you." } else { "No issue matches these filters." };
                rows.push(note(format!("{none} Type to search {everywhere}.")).into_any_element());
            }
            Asked::Got(found) if found.more && !typing => {
                rows.push(note(format!("These are the {} that changed last. Type to search {everywhere}.", found.issues.len())).into_any_element());
            }
            Asked::Got(_) => {}
        }
        match &self.others {
            None => {}
            Some(Asked::Waiting) => rows.push(waiting("Searching all issues…").into_any_element()),
            // the login is asked for once
            Some(Asked::Failed(Error::SignIn)) if matches!(self.issues, Asked::Failed(Error::SignIn)) => {}
            Some(Asked::Failed(error)) => rows.push(self.failure(error, "jira-search-retry", |this, _, cx| this.search(cx), cx).into_any_element()),
            Some(Asked::Got(_)) if !others.is_empty() => {
                let title = if self.project().is_empty() { "Other issues".to_string() } else { format!("Other issues in {}", self.project()) };
                rows.push(small(title, theme::muted()).font_weight(FontWeight::SEMIBOLD).px(px(10.)).pt(px(8.)).pb(px(4.)).into_any_element());
                rows.extend(others.iter().enumerate().map(|(ix, issue)| self.issue_row("jira-other", ix, issue, cx)));
            }
            Some(Asked::Got(_)) if mine.is_empty() && matches!(self.issues, Asked::Got(_)) => {
                let none = if self.project().is_empty() { "No issue has that key or those words in its title.".to_string() } else { format!("No issue in {} has that key or those words in its title.", self.project()) };
                rows.push(note(none).into_any_element());
            }
            Some(Asked::Got(_)) => {}
        }
        rows
    }

    fn project_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let row = |id: ElementId, key: &str, name: &str, cx: &mut Context<Self>| {
            let chosen = key.to_string();
            ui::menu_row(id, self.view.project == key)
                .aria_label(format!("{name} {key}"))
                .child(div().flex_1().min_w_0().truncate().child(name.to_string()))
                .child(small(key.to_string(), theme::muted()).flex_none())
                .on_click(cx.listener(move |this, _, window, cx| this.set_project(chosen.clone(), window, cx)))
                .into_any_element()
        };
        let mut rows = Vec::new();
        if self.text(cx).is_empty() {
            rows.push(row("jira-all-projects".into(), "", "All projects", cx));
        }
        let shown = self.shown_projects(cx);
        rows.extend(shown.iter().enumerate().map(|(ix, project)| row(ui::eid("jira-project", ix), &project.key, &project.name, cx)));
        match &self.projects {
            None | Some(Asked::Waiting) => rows.push(waiting("Asking Jira for the projects…").into_any_element()),
            Some(Asked::Failed(error)) => rows.push(self.failure(error, "jira-projects-retry", |this, window, cx| this.choose_project(true, window, cx), cx).into_any_element()),
            Some(Asked::Got(_)) if rows.is_empty() => rows.push(note("No project matches that.").into_any_element()),
            Some(Asked::Got(_)) => {}
        }
        rows
    }
}

impl Render for JiraPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = if self.choosing_project { self.project_rows(cx) } else { self.issue_rows(cx) };
        let name = if self.choosing_project { "Search projects" } else { "Search issues" };
        ui::well()
            .flex()
            .flex_col()
            .child(div().p(px(6.)).child(Input::new(&self.typed).text_size(theme::font_size()).bg(theme::input_bg()).id("jira-search").aria_label(name).small()))
            .child(self.render_view(cx))
            .child(
                div()
                    .relative()
                    .border_t_1()
                    .border_color(theme::border())
                    .child(div().id("jira-issues").flex().flex_col().p(px(6.)).max_h(px(228.)).overflow_y_scroll().track_scroll(&self.scroll).children(rows))
                    .child(ui::scrollbar(&self.scroll, true)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{key_first, matches, on_enter, Issue};

    fn issue(key: &str) -> Issue {
        Issue { key: key.into(), title: "Login form".into(), status: "To Do".into(), to_do: true, done: false }
    }

    #[test]
    fn issues_are_found_by_key_title_and_status() {
        for filter in ["", "login-4", "form log", "to do", "42 FORM"] {
            assert!(matches(&issue("LOGIN-42"), filter), "{filter}");
        }
        assert!(!matches(&issue("LOGIN-42"), "login api"));
    }

    #[test]
    fn enter_takes_the_typed_key_and_not_a_longer_one() {
        let (long, short) = (issue("SHOP-123"), issue("SHOP-12"));
        let (mut mine, mut others) = (vec![&long], vec![&short]);
        key_first(Some("shop-12"), &mut mine, &mut others);
        assert_eq!((mine, others.len()), (vec![&short, &long], 0));
        assert_eq!(on_enter(Some(&short), Some("shop-12"), true), Some(&short));
        assert_eq!(on_enter(Some(&long), Some("shop-12"), true), None, "it may still be found");
        assert_eq!(on_enter(Some(&long), Some("shop-12"), false), Some(&long));
        assert_eq!(on_enter(Some(&long), None, true), Some(&long));
    }
}
