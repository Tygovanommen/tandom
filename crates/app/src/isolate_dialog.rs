//! Run worktrees side by side: the ports and databases new worktrees of a workspace get instead of
//! main's, so that they can run at the same time. Opened from Edit workspace and New worktree. Opens with a proposal made from the repos' files; nothing is used until
//! it is saved. See `tandom_core::isolate`.

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api::{self, Isolation, Plans, Workspace};
use tandom_core::config::{DatabaseConfig, DatabaseMode};

use crate::theme::px;
use crate::{access, assets, theme, ui};

pub enum IsolateEvent {
    Saved,
}

struct SettingRow {
    /// What it is called; for a row the user added, `key` is what they typed.
    name: SharedString,
    key: Option<Entity<InputState>>,
    value: Entity<InputState>,
    main: Option<SharedString>,
    on: bool,
}

/// Whether a database of its own can be made on main's server.
#[derive(Clone)]
enum Tried {
    No,
    Trying,
    Fine(Option<u64>),
    Not(SharedString),
}

struct DatabaseRow {
    server: SharedString,
    main: SharedString,
    file: bool,
    mode: Option<DatabaseMode>,
    name: Entity<InputState>,
    tried: Tried,
}

struct RepoRows {
    repo: String,
    settings: Vec<SettingRow>,
    database: Option<DatabaseRow>,
    teardown: Entity<InputState>,
    notes: Vec<SharedString>,
}

enum Phase {
    Reading,
    Editing,
    Saving,
    Failed(SharedString),
}

pub struct IsolateDialog {
    workspace: Workspace,
    repos: Vec<RepoRows>,
    /// Something was saved before: what is shown is that, not a proposal.
    saved: bool,
    phase: Phase,
    scroll: ScrollHandle,
    subscriptions: Vec<Subscription>,
}

impl EventEmitter<IsolateEvent> for IsolateDialog {}

impl IsolateDialog {
    pub fn new(workspace: Workspace, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let read = workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let plans = cx.background_spawn(async move { api::plans(&read) }).await;
            this.update_in(cx, |this, window, cx| this.fill(plans, window, cx)).ok();
        })
        .detach();
        IsolateDialog { workspace, repos: Vec::new(), saved: false, phase: Phase::Reading, scroll: ScrollHandle::new(), subscriptions: Vec::new() }
    }

    /// An input that has `text`; typing in it clears an old error.
    fn input(&mut self, text: &str, placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        input.update(cx, |input, cx| input.set_value(text.to_string(), window, cx));
        self.subscriptions.push(cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => this.edited(cx),
            InputEvent::PressEnter { .. } => this.save(window, cx),
            _ => {}
        }));
        input
    }

    fn fill(&mut self, plans: Plans, window: &mut Window, cx: &mut Context<Self>) {
        self.saved = plans.saved;
        for plan in plans.repos {
            let settings = plan
                .settings
                .into_iter()
                .map(|setting| SettingRow {
                    name: setting.key.into(),
                    key: None,
                    value: self.input(&setting.value, "Empty", window, cx),
                    main: setting.main.map(Into::into),
                    on: setting.on,
                })
                .collect();
            let database = plan.database.map(|database| {
                let name = database.saved.as_ref().and_then(|saved| saved.name.clone()).unwrap_or(database.name);
                DatabaseRow {
                    server: database.server.into(),
                    main: database.main.into(),
                    file: database.file,
                    mode: database.saved.map(|saved| saved.mode),
                    name: self.input(&name, "acme_{name}", window, cx),
                    tried: Tried::No,
                }
            });
            let teardown = self.input(&plan.teardown, "Nothing", window, cx);
            self.repos.push(RepoRows { repo: plan.repo, settings, database, teardown, notes: plan.notes.into_iter().map(Into::into).collect() });
        }
        self.phase = Phase::Editing;
        for ix in 0..self.repos.len() {
            self.try_database(ix, cx);
        }
        cx.notify();
    }

    fn edited(&mut self, cx: &mut Context<Self>) {
        if matches!(self.phase, Phase::Failed(_)) {
            self.phase = Phase::Editing;
        }
        cx.notify();
    }

    fn set_mode(&mut self, ix: usize, mode: Option<DatabaseMode>, cx: &mut Context<Self>) {
        if let Some(database) = self.repos.get_mut(ix).and_then(|repo| repo.database.as_mut()) {
            if database.mode != mode {
                database.mode = mode;
                self.try_database(ix, cx);
            }
        }
        self.edited(cx);
    }

    /// Asks main's server whether it works, before a worktree depends on it.
    fn try_database(&mut self, ix: usize, cx: &mut Context<Self>) {
        let ws = self.workspace.clone();
        let Some((repo, database)) = self.repos.get_mut(ix).and_then(|repo| Some((repo.repo.clone(), repo.database.as_mut()?))) else {
            return;
        };
        let Some(mode) = database.mode else {
            database.tried = Tried::No;
            return;
        };
        database.tried = Tried::Trying;
        cx.spawn(async move |this, cx| {
            let answer = cx.background_spawn(async move { api::try_database(&ws, &repo, mode == DatabaseMode::Copy) }).await;
            this.update(cx, |this, cx| {
                // not when another one was chosen meanwhile
                if let Some(database) = this.repos.get_mut(ix).and_then(|repo| repo.database.as_mut()).filter(|database| database.mode == Some(mode)) {
                    database.tried = match answer {
                        Ok(size) => Tried::Fine(size),
                        Err(why) => Tried::Not(why.into()),
                    };
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn add_setting(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.input("", "NAME", window, cx);
        let value = self.input("", "http://localhost:{port}", window, cx);
        key.update(cx, |key, cx| key.focus(window, cx));
        if let Some(repo) = self.repos.get_mut(ix) {
            repo.settings.push(SettingRow { name: "".into(), key: Some(key), value, main: None, on: true });
        }
        self.edited(cx);
    }

    /// What is on the screen, as it is saved.
    fn isolations(&self, cx: &App) -> Vec<(String, Isolation)> {
        self.repos
            .iter()
            .map(|repo| {
                let env = repo
                    .settings
                    .iter()
                    .filter(|row| row.on)
                    .map(|row| {
                        let key = row.key.as_ref().map_or_else(|| row.name.to_string(), |key| key.read(cx).value().trim().to_string());
                        (key, row.value.read(cx).value().trim().to_string())
                    })
                    // a row that was added and left empty
                    .filter(|(key, value)| !(key.is_empty() && value.is_empty()))
                    .collect();
                let database = repo.database.as_ref().and_then(|database| {
                    let name = (!database.file).then(|| database.name.read(cx).value().trim().to_string());
                    Some(DatabaseConfig { mode: database.mode?, name })
                });
                (repo.repo.clone(), Isolation { env, database, teardown: repo.teardown.read(cx).value().trim().to_string() })
            })
            .collect()
    }

    fn problem(&self, cx: &App) -> Option<String> {
        let names: Vec<String> = self.repos.iter().map(|repo| repo.repo.clone()).collect();
        self.isolations(cx).iter().find_map(|(repo, isolation)| {
            let settings = isolation.env.iter().find_map(|(key, value)| api::check_setting(key, value, &names).err());
            let twice = || isolation.env.iter().enumerate().find(|(ix, (key, _))| isolation.env[..*ix].iter().any(|(other, _)| other == key)).map(|(_, (key, _))| format!("{key} is there twice."));
            let name = || api::check_database_name(isolation.database.as_ref()?.name.as_deref()?).err();
            settings.or_else(twice).or_else(name).map(|problem| if names.len() > 1 { format!("{repo}: {problem}") } else { problem })
        })
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.phase, Phase::Editing | Phase::Failed(_)) || self.problem(cx).is_some() {
            return;
        }
        self.phase = Phase::Saving;
        cx.notify();
        let (ws, changes) = (self.workspace.clone(), self.isolations(cx));
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { api::set_isolation(&ws, &changes) }).await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(()) => {
                        cx.emit(IsolateEvent::Saved);
                        window.close_dialog(cx);
                    }
                    Err(message) => this.phase = Phase::Failed(message.into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn setting_row(&self, repo_ix: usize, ix: usize, row: &SettingRow, busy: bool, cx: &mut Context<Self>) -> AnyElement {
        let id = |name: &str| SharedString::from(format!("isolate-{name}-{repo_ix}-{ix}"));
        let mono = cx.theme().mono_font_family.clone();
        let label = if row.key.is_some() { SharedString::from("Added setting") } else { row.name.clone() };
        let toggle = cx.listener(move |this, _, _, cx| {
            if let Some(row) = this.repos.get_mut(repo_ix).and_then(|repo| repo.settings.get_mut(ix)) {
                row.on = !row.on;
            }
            this.edited(cx);
        });
        let name = match &row.key {
            Some(key) => div().flex_1().min_w_0().child(Input::new(key).text_size(theme::font_small()).bg(theme::input_bg()).font_family(mono.clone()).id(id("key")).aria_label("Name").disabled(busy)),
            None => div().truncate().font_family(mono.clone()).text_size(theme::font_small()).child(row.name.clone()),
        };
        let tick = ui::checkbox(id("on"), row.on, label.clone(), div()).flex_none().when(!busy, |tick| tick.on_click(toggle));
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .when(!row.on, |line| line.opacity(0.55))
            .child(div().flex().items_center().w(px(250.)).flex_none().child(tick).child(name))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&row.value).text_size(theme::font_small()).bg(theme::input_bg()).font_family(mono).id(id("value")).aria_label(format!("Value of {label}")).disabled(busy || !row.on)),
            )
            .into_any_element()
    }

    fn database_rows(&self, ix: usize, database: &DatabaseRow, busy: bool, cx: &mut Context<Self>) -> Div {
        let small = || div().text_size(theme::font_small());
        let choice = |n: usize, mode: Option<DatabaseMode>, label: &'static str, cx: &mut Context<Self>| {
            let on = database.mode == mode;
            ui::clickable(SharedString::from(format!("isolate-db-{ix}-{n}")))
                .role(Role::RadioButton)
                .aria_label(label)
                .aria_toggled(on.into())
                .flex()
                .items_center()
                .gap(px(7.))
                .h(theme::row_height())
                .cursor_pointer()
                .child(ui::radio_mark(on))
                .child(label)
                .when(!busy, |row| row.on_click(cx.listener(move |this, _, _, cx| this.set_mode(ix, mode, cx))))
        };
        let answer = match &database.tried {
            Tried::No => None,
            Tried::Trying => Some(
                small().flex().items_center().gap(px(6.)).text_color(theme::muted()).child(Spinner::new().with_size(px(12.)).color(theme::muted())).child("Asking the server…"),
            ),
            Tried::Fine(size) => {
                let copy = database.mode == Some(DatabaseMode::Copy);
                let text = match size {
                    Some(size) if copy => format!("Works. Each new worktree copies {}.", size_label(*size)),
                    _ => "Works.".to_string(),
                };
                Some(small().flex().items_center().gap(px(6.)).text_color(theme::green_text()).child(ui::glyph(assets::ICON_CHECK, px(12.), theme::green_text())).child(text))
            }
            Tried::Not(why) => Some(small().text_color(theme::amber_text()).child(access::prose(format!("This will not work now: {why}.")))),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(small().text_color(theme::muted()).child(format!("Database: {} ({})", database.main, database.server)))
            .child(
                div()
                    .flex()
                    .gap(px(18.))
                    .child(choice(0, None, "Share main's", cx))
                    .child(choice(1, Some(DatabaseMode::New), "New and empty", cx))
                    .child(choice(2, Some(DatabaseMode::Copy), "Copy of main's", cx)),
            )
            .when(database.mode.is_some() && !database.file, |col| {
                col.child(
                    Input::new(&database.name)
                        .text_size(theme::font_small())
                        .bg(theme::input_bg())
                        .font_family(cx.theme().mono_font_family.clone())
                        .id(ui::eid("isolate-db-name", ix))
                        .aria_label("Name of the database")
                        .disabled(busy),
                )
            })
            .children(answer)
    }

    fn repo_box(&self, ix: usize, repo: &RepoRows, busy: bool, cx: &mut Context<Self>) -> AnyElement {
        let small = || div().text_size(theme::font_small()).text_color(theme::muted());
        let settings: Vec<AnyElement> = repo.settings.iter().enumerate().map(|(row_ix, row)| self.setting_row(ix, row_ix, row, busy, cx)).collect();
        let mains: Vec<String> =
            repo.settings.iter().filter(|row| row.on).filter_map(|row| Some(format!("{}={}", row.name, row.main.as_ref()?))).collect();
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(ui::glyph(assets::ICON_BRANCH, px(14.), theme::muted()))
                    .child(div().flex_1().font_weight(FontWeight::MEDIUM).child(repo.repo.clone()))
                    .child(ui::small_button(ui::eid("isolate-add", ix), "Add setting").when(!busy, |b| b.on_click(cx.listener(move |this, _, window, cx| this.add_setting(ix, window, cx))))),
            )
            .when(settings.is_empty() && repo.database.is_none(), |col| col.child(small().child("Nothing found in its files that worktrees would share.")))
            .children(settings)
            .when(!mains.is_empty(), |col| col.child(small().id(ui::eid("isolate-main", ix)).truncate().child(format!("In main: {}", mains.join("  ")))))
            .children(repo.database.as_ref().map(|database| self.database_rows(ix, database, busy, cx)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(small().w(px(250.)).flex_none().child("Runs before the worktree is removed"))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&repo.teardown)
                                .text_size(theme::font_small())
                                .bg(theme::input_bg())
                                .font_family(cx.theme().mono_font_family.clone())
                                .id(ui::eid("isolate-teardown", ix))
                                .aria_label("Runs before the worktree is removed")
                                .disabled(busy),
                        ),
                    ),
            )
            .children(repo.notes.iter().map(|note| {
                div()
                    .flex()
                    .gap(px(6.))
                    .child(div().pt(px(2.)).flex_none().child(ui::glyph(assets::ICON_ALERT_TRIANGLE, px(12.), theme::amber_text())))
                    .child(small().flex_1().min_w_0().child(access::prose(note.clone())))
            }))
            .into_any_element()
    }
}

/// "850 kB", "240 MB", "1.4 GB".
fn size_label(bytes: u64) -> String {
    match bytes as f64 {
        b if b >= 1e9 => format!("{:.1} GB", b / 1e9),
        b if b >= 1e6 => format!("{:.0} MB", b / 1e6),
        b => format!("{:.0} kB", (b / 1e3).ceil()),
    }
}

impl Render for IsolateDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let busy = matches!(self.phase, Phase::Saving);
        let soft = |text: &'static str| div().text_color(theme::text_soft()).child(access::prose(text));
        if matches!(self.phase, Phase::Reading) {
            return ui::dialog_body().child(ui::loading("Reading the settings of the repos…")).into_any_element();
        }
        let problem = self.problem(cx);
        let boxes: Vec<AnyElement> = self.repos.iter().enumerate().map(|(ix, repo)| self.repo_box(ix, repo, busy, cx)).collect();
        // the rest: title, texts and buttons
        let most = (window.viewport_size().height - px(330.)).max(px(180.));
        ui::dialog_body()
            .child(soft("New worktrees get a copy of main's .env, and so main's ports and database. With these changes in that copy, they can run at the same time. Main and the worktrees you have stay as they are."))
            .when(!self.saved, |col| {
                col.child(div().id("isolate-proposal").text_size(theme::font_small()).text_color(theme::muted()).child("Proposed from the files of the repos. Nothing is used until you save."))
            })
            .child(
                div()
                    .relative()
                    .child(div().id("isolate-repos").max_h(most).overflow_y_scroll().track_scroll(&self.scroll).child(ui::rows_box(boxes)))
                    .child(ui::scrollbar(&self.scroll, true)),
            )
            .child(div().text_size(theme::font_small()).text_color(theme::muted()).child(access::prose(
                "{port} is the worktree's port, {port+1} the next one, {port:repo} that of another repo. {name} is its name as login_42, {host} its folder name for Herd and Valet.",
            )))
            .child(match (&self.phase, &problem) {
                (Phase::Failed(message), _) => ui::error_text(message.clone()),
                (_, Some(problem)) => div().text_size(theme::font_small()).text_color(theme::amber_text()).child(access::prose(problem.clone())),
                _ => div().hidden(),
            })
            .child(ui::dialog_footer(ui::cancel_button("isolate-cancel", "Cancel", busy)).child(if busy {
                ui::busy_button("isolate-save", "Saving…", ui::ButtonKind::Primary(accent))
            } else {
                let disabled = problem.is_some();
                ui::button("isolate-save", "Save", ui::ButtonKind::Primary(accent), disabled).when(!disabled, |b| b.on_click(cx.listener(|this, _, window, cx| this.save(window, cx))))
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::size_label;

    #[test]
    fn sizes() {
        assert_eq!(size_label(0), "0 kB");
        assert_eq!(size_label(16_384), "17 kB");
        assert_eq!(size_label(240_000_000), "240 MB");
        assert_eq!(size_label(1_440_000_000), "1.4 GB");
    }
}
