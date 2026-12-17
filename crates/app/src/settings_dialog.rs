//! App settings, opened with the gear at the bottom of the rail.
//!
//! A sidebar of pages (with a search field that narrows them down) and the chosen page on the
//! right: a title, a line about what it is for, and its settings in rounded cards, each row with
//! its explanation on the left and its control on the right.
//!
//! The pages: Appearance (font size, reduced motion), Workspaces (the projects folder),
//! Notifications (cards, system notifications, sounds), AI agents (which agent new sessions
//! use, and per agent in `Provider::ALL` a card with its mark: sign-in and what a new session
//! starts with; dev servers) and Updates. Every change is applied and saved at once by the shell
//! (`SettingsEvent`), so there is nothing to confirm: Escape or the cross closes the dialog.

use std::path::PathBuf;

use gpui_kit::base::Side;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::Icon;
use gpui_kit::component::{Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ws_core::api::{self, ClaudeConnection, ClaudeSettings, ModelChoice, Provider, UiSettings};

use crate::claude_panel::{logic, provider_mark, provider_mark_colour, provider_mark_path};
use crate::{assets, theme, ui};

pub enum SettingsEvent {
    /// A setting changed: apply and save it.
    Ui(UiSettings),
    /// Another projects folder was chosen (it exists): save it and look for workspaces there.
    ProjectsDir(PathBuf),
    /// A Claude setting changed: save it and pass it to every open Claude panel.
    Claude(ClaudeSettings),
}

/// The dialog's size; it shrinks with a small window.
pub const WIDTH: Pixels = px(800.);
const HEIGHT: Pixels = px(540.);
const SIDEBAR_WIDTH: Pixels = px(200.);

/// A page of the settings, in the order of the sidebar.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Page {
    Appearance,
    Workspaces,
    Notifications,
    Agents,
    Updates,
}

impl Page {
    const ALL: [Page; 5] = [
        Page::Appearance,
        Page::Workspaces,
        Page::Notifications,
        Page::Agents,
        Page::Updates,
    ];

    fn title(self) -> &'static str {
        match self {
            Page::Appearance => "Appearance",
            Page::Workspaces => "Workspaces",
            Page::Notifications => "Notifications",
            Page::Agents => "AI agents",
            Page::Updates => "Updates",
        }
    }

    /// The line under the page's title.
    fn intro(self) -> &'static str {
        match self {
            Page::Appearance => "How Tandom looks and moves.",
            Page::Workspaces => "Where Tandom finds your workspaces.",
            Page::Notifications => "How you hear that a ticket is done or waiting for you.",
            Page::Agents => "The coding agents that work in your tickets: how each signs in, and what a new session starts with.",
            Page::Updates => "Stay on the latest Tandom.",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Page::Appearance => "icons/palette.svg",
            Page::Workspaces => assets::ICON_FOLDER,
            Page::Notifications => "icons/bell.svg",
            Page::Agents => assets::ICON_SPARKLES,
            Page::Updates => "icons/refresh-cw.svg",
        }
    }

    /// The driver id of its row in the sidebar: `click id:settings-page-agents`.
    fn id(self) -> &'static str {
        match self {
            Page::Appearance => "settings-page-appearance",
            Page::Workspaces => "settings-page-workspaces",
            Page::Notifications => "settings-page-notifications",
            Page::Agents => "settings-page-agents",
            Page::Updates => "settings-page-updates",
        }
    }

    /// What the search field finds the page by, besides its title: the words on it.
    fn keywords(self) -> &'static [&'static str] {
        match self {
            Page::Appearance => &["Font size", "Editor", "Reduce motion", "animation", "Motion"],
            Page::Workspaces => &["Projects folder", "directory", "workspace.json"],
            Page::Notifications => &[
                "Cards in the window",
                "System notifications",
                "Sounds",
                "Sound when done",
                "Sound on a question",
            ],
            // the agents' own names are found as well, see `matches`
            Page::Agents => &[
                "Agent",
                "AI",
                "Sign in with",
                "API key",
                "login",
                "Model",
                "Effort",
                "Permissions",
                "Sandbox",
                "New sessions",
                "Start with",
                "Provider",
                "Dev servers",
                "browser",
                "ChatGPT",
            ],
            Page::Updates => &["Check automatically", "Check now", "version", "GitHub"],
        }
    }

    /// Whether the (lower-case, non-empty) search text is in its title or its words.
    fn matches(self, query: &str) -> bool {
        let has = |text: &str| text.to_ascii_lowercase().contains(query);
        has(self.title())
            || self.keywords().iter().any(|k| has(k))
            || (self == Page::Agents
                && Provider::ALL
                    .iter()
                    .any(|p| has(p.cli_name()) || has(p.vendor())))
    }
}

/// The page that was open last, so the dialog opens there again.
struct LastPage(Page);

impl Global for LastPage {}

pub struct SettingsDialog {
    settings: UiSettings,
    claude: ClaudeSettings,
    projects_dir: PathBuf,
    /// How many workspaces the current projects folder has.
    workspace_count: usize,
    dir_input: Entity<InputState>,
    error: Option<SharedString>,
    page: Page,
    search: Entity<InputState>,
    /// The search text in lower case, trimmed.
    query: String,
    /// The page's scroll position; a new page starts at the top.
    scroll: ScrollHandle,
    /// Every agent's models (Codex's as its CLI lists them for the account), read when the
    /// dialog opens.
    agent_models: Vec<(Provider, Vec<ModelChoice>)>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for SettingsDialog {}

/// `~/x` and `~` mean the home folder, as in a terminal.
pub fn expand_home(text: &str, home: Option<PathBuf>) -> PathBuf {
    let text = text.trim();
    match (text.strip_prefix('~'), home) {
        (Some(""), Some(home)) => home,
        (Some(rest), Some(home)) if rest.starts_with('/') || rest.starts_with('\\') => home.join(&rest[1..]),
        _ => PathBuf::from(text),
    }
}

impl SettingsDialog {
    pub fn new(
        settings: UiSettings,
        claude: ClaudeSettings,
        projects_dir: PathBuf,
        workspace_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let dir_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Folder that holds your workspaces");
            input.set_value(projects_dir.to_string_lossy().into_owned(), window, cx);
            input
        });
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Find a setting"));
        // Typing goes to the search field at once.
        search.update(cx, |input, cx| input.focus(window, cx));
        let subscriptions = vec![
            cx.subscribe_in(&dir_input, window, |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.error = None;
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.apply_dir(window, cx),
                _ => {}
            }),
            cx.subscribe_in(&search, window, |this, search, event: &InputEvent, _, cx| {
                if let InputEvent::Change = event {
                    this.query = search.read(cx).value().trim().to_ascii_lowercase();
                    // The open page stays if it matches; otherwise the first page that does.
                    if !this.query.is_empty() && !this.page.matches(&this.query) {
                        if let Some(page) = Page::ALL.into_iter().find(|page| page.matches(&this.query)) {
                            this.select(page, cx);
                        }
                    }
                    cx.notify();
                }
            }),
        ];
        let page = cx.try_global::<LastPage>().map_or(Page::Appearance, |last| last.0);
        SettingsDialog {
            settings,
            claude,
            projects_dir,
            workspace_count,
            dir_input,
            error: None,
            page,
            search,
            query: String::new(),
            scroll: ScrollHandle::new(),
            // a small file of the Codex CLI
            agent_models: Provider::ALL
                .into_iter()
                .map(|p| (p, api::models_for(p)))
                .collect(),
            _subscriptions: subscriptions,
        }
    }

    /// The shell found the workspaces of a new projects folder.
    pub fn set_workspace_count(&mut self, projects_dir: PathBuf, count: usize, cx: &mut Context<Self>) {
        self.projects_dir = projects_dir;
        self.workspace_count = count;
        cx.notify();
    }

    fn select(&mut self, page: Page, cx: &mut Context<Self>) {
        if self.page != page {
            self.scroll = ScrollHandle::new();
        }
        self.page = page;
        cx.set_global(LastPage(page));
        cx.notify();
    }

    fn typed_dir(&self, cx: &App) -> PathBuf {
        expand_home(self.dir_input.read(cx).value().as_ref(), std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from))
    }

    fn apply_dir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.typed_dir(cx);
        if dir.as_os_str().is_empty() || dir == self.projects_dir {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let check = dir.clone();
            let exists = cx.background_spawn(async move { check.is_dir() }).await;
            this.update(cx, |this, cx| {
                if exists {
                    this.error = None;
                    this.projects_dir = dir.clone();
                    cx.emit(SettingsEvent::ProjectsDir(dir));
                } else {
                    this.error = Some(format!("{} is not a folder.", dir.display()).into());
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The system's folder picker; what it returns goes into the field and is applied.
    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose the projects folder".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let answer = picked.await;
            this.update_in(cx, |this, window, cx| match answer {
                Ok(Ok(Some(paths))) => {
                    if let Some(dir) = paths.into_iter().next() {
                        this.dir_input.update(cx, |input, cx| input.set_value(dir.to_string_lossy().into_owned(), window, cx));
                        this.apply_dir(window, cx);
                    }
                }
                Ok(Ok(None)) => {}
                Ok(Err(error)) => {
                    this.error = Some(format!("The folder picker could not be opened ({error}). Type the path instead.").into());
                    cx.notify();
                }
                Err(_) => {}
            })
            .ok();
        })
        .detach();
    }

    fn change(&mut self, edit: impl FnOnce(&mut UiSettings), cx: &mut Context<Self>) {
        edit(&mut self.settings);
        cx.emit(SettingsEvent::Ui(self.settings.clone()));
        cx.notify();
    }

    fn change_claude(&mut self, edit: impl FnOnce(&mut ClaudeSettings), cx: &mut Context<Self>) {
        let before = self.claude.clone();
        edit(&mut self.claude);
        if self.claude != before {
            cx.emit(SettingsEvent::Claude(self.claude.clone()));
            cx.notify();
        }
    }
}

// ----- building blocks of a page -----------------------------------------------------------------

/// `text` with the search text in it drawn in the accent colour.
fn marked(text: &'static str, query: &str, accent: Hsla) -> StyledText {
    let mark = HighlightStyle { color: Some(accent), font_weight: Some(FontWeight::SEMIBOLD), ..Default::default() };
    let ranges: Vec<_> = if query.is_empty() {
        Vec::new()
    } else {
        text.to_ascii_lowercase().match_indices(query).map(|(at, _)| (at..at + query.len(), mark)).collect()
    };
    StyledText::new(text).with_highlights(ranges)
}

/// Small text under a setting.
fn hint(text: impl Into<SharedString>, colour: Hsla) -> Div {
    div().text_size(theme::FONT_SMALL).text_color(colour).child(text.into())
}

/// The button of a choice on a page: the current value and a caret.
fn picker(id: impl Into<ElementId>, label: String) -> Button {
    Button::new(id).small().label(label).dropdown_caret(true)
}

/// The rounded box of a card, with a line between its rows.
fn rows_box(rows: Vec<AnyElement>) -> Div {
    div()
        .flex()
        .flex_col()
        .rounded(theme::RADIUS_PANEL)
        .border_1()
        .border_color(theme::border())
        .bg(theme::hover())
        .children(rows.into_iter().enumerate().map(|(ix, row)| {
            div()
                .when(ix > 0, |d| d.border_t_1().border_color(theme::border()))
                .child(row)
        }))
}

/// A rounded card holding rows, with a line between the rows and `title` above it.
fn card(title: &'static str, query: &str, accent: Hsla, rows: Vec<AnyElement>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            div()
                .px(px(2.))
                .text_size(theme::FONT_SMALL)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_soft())
                .child(marked(title, query, accent)),
        )
        .child(rows_box(rows))
}

impl Render for SettingsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let height = (window.viewport_size().height - px(96.)).clamp(px(320.), HEIGHT);
        let page = self.render_page(cx);
        let content = div()
            .flex()
            .w_full()
            .h(height)
            .child(self.render_sidebar(cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(self.render_header())
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .child(
                                div()
                                    .id(SharedString::from(format!("settings-body-{}", self.page.id())))
                                    .size_full()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.scroll)
                                    .px(px(24.))
                                    .pb(px(24.))
                                    .child(page),
                            )
                            .child(ui::scrollbar(&self.scroll, true)),
                    ),
            );
        ui::fade_in("settings-dialog", content)
    }
}

impl SettingsDialog {
    /// "Settings", the search field and the pages (while searching, those that match), with the
    /// version at the bottom.
    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let pages: Vec<Page> = Page::ALL.into_iter().filter(|page| self.query.is_empty() || page.matches(&self.query)).collect();
        let rows: Vec<AnyElement> = if pages.is_empty() {
            vec![div().px(px(8.)).py(px(6.)).text_size(theme::FONT_SMALL).text_color(theme::muted()).child("No setting matches that.").into_any_element()]
        } else {
            pages
                .into_iter()
                .map(|page| {
                    let selected = page == self.page;
                    ui::menu_row(page.id(), selected)
                        .child(ui::glyph(page.icon(), px(14.), if selected { theme::white() } else { theme::text_soft() }))
                        .child(div().truncate().child(marked(page.title(), &self.query, accent)))
                        .on_click(cx.listener(move |this, _, _, cx| this.select(page, cx)))
                        .into_any_element()
                })
                .collect()
        };

        div()
            .flex_none()
            .w(SIDEBAR_WIDTH)
            .h_full()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(10.))
            .bg(theme::ground())
            .rounded_l(theme::RADIUS_PANEL)
            .border_r_1()
            .border_color(theme::border())
            .child(div().px(px(6.)).pt(px(6.)).font_weight(FontWeight::SEMIBOLD).child("Settings"))
            .child(Input::new(&self.search).id("settings-search").small().prefix(ui::glyph(assets::ICON_SEARCH, px(12.), theme::muted())))
            .child(div().id("settings-pages").flex_1().min_h_0().overflow_y_scroll().flex().flex_col().gap(px(2.)).children(rows))
            .child(div().px(px(6.)).text_size(theme::FONT_TINY).text_color(theme::muted()).child(format!("Tandom {}", ws_core::update::CURRENT)))
    }

    /// The page's title and what it is for, with the cross that closes the dialog.
    fn render_header(&self) -> impl IntoElement {
        div()
            .flex_none()
            .flex()
            .items_start()
            .gap(px(12.))
            .px(px(24.))
            .pt(px(20.))
            .pb(px(16.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child(self.page.title()))
                    .child(hint(self.page.intro(), theme::muted())),
            )
            .child(
                ui::fade_row("settings-close", theme::border_input())
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(24.))
                    .rounded(theme::RADIUS_ROW)
                    .cursor_pointer()
                    .child(ui::glyph(assets::ICON_CLOSE, px(11.), theme::muted()))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
    }

    fn render_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let cards = match self.page {
            Page::Appearance => self.render_appearance(cx),
            Page::Workspaces => self.render_workspaces(cx),
            Page::Notifications => self.render_notifications(cx),
            Page::Agents => self.render_agents(cx),
            Page::Updates => self.render_updates(cx),
        };
        div().flex().flex_col().gap(px(20.)).children(cards).into_any_element()
    }

    /// The title and the explanation of a setting.
    fn label(&self, title: &'static str, text: &'static str, cx: &App) -> Div {
        let accent = theme::active_accent(cx).color();
        div().flex_1().min_w_0().flex().flex_col().gap(px(1.)).child(marked(title, &self.query, accent)).child(hint(text, theme::muted()))
    }

    /// A row with the setting on the left and its control on the right.
    fn row(&self, title: &'static str, text: &'static str, control: impl IntoElement, cx: &App) -> AnyElement {
        self.row_with_note(title, text, None, control, cx)
    }

    /// A row with one more line under its explanation (a warning, what a choice means).
    fn row_with_note(&self, title: &'static str, text: &'static str, note: Option<Div>, control: impl IntoElement, cx: &App) -> AnyElement {
        div()
            .flex()
            .items_center()
            .gap(px(16.))
            .px(px(14.))
            .py(px(10.))
            .child(self.label(title, text, cx).children(note.map(|note| note.pt(px(4.)))))
            .child(div().flex_none().child(control))
            .into_any_element()
    }

    /// A row with a switch on the right; a click anywhere on it flips the setting.
    fn switch(&self, id: &'static str, on: bool, title: &'static str, text: &'static str, flip: impl Fn(&mut Self, &mut Context<Self>) + 'static, cx: &mut Context<Self>) -> AnyElement {
        ui::toggle(id, on, theme::active_accent(cx).color())
            .gap(px(16.))
            .px(px(14.))
            .py(px(10.))
            .child(self.label(title, text, cx))
            .on_click(cx.listener(move |this, _, _, cx| flip(this, cx)))
            .into_any_element()
    }

    fn ui_switch(&self, id: &'static str, on: bool, title: &'static str, text: &'static str, edit: fn(&mut UiSettings), cx: &mut Context<Self>) -> AnyElement {
        self.switch(id, on, title, text, move |this, cx| this.change(edit, cx), cx)
    }

    fn claude_switch(&self, id: &'static str, on: bool, title: &'static str, text: &'static str, edit: fn(&mut ClaudeSettings), cx: &mut Context<Self>) -> AnyElement {
        self.switch(id, on, title, text, move |this, cx| this.change_claude(edit, cx), cx)
    }

    fn render_appearance(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let accent = theme::active_accent(cx).color();
        let card = |title, rows| card(title, &self.query, accent, rows);
        let size = self.settings.font_size();
        let step = |id: &'static str, label: &'static str, delta: f32, enabled: bool, cx: &mut Context<Self>| {
            ui::small_button(id, label)
                .w(px(28.))
                .px(px(0.))
                .when(!enabled, |b| b.opacity(0.4))
                .when(enabled, |b| {
                    b.on_click(cx.listener(move |this, _, _, cx| {
                        let next = (this.settings.font_size() + delta).clamp(UiSettings::MIN_FONT_SIZE, UiSettings::MAX_FONT_SIZE);
                        this.change(|s| s.editor_font_size = next, cx);
                    }))
                })
        };
        let stepper = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(step("settings-font-minus", "−", -1., size > UiSettings::MIN_FONT_SIZE, cx))
            .child(div().id("settings-font-size").test_support().w(px(44.)).text_center().child(format!("{size:.0} px")))
            .child(step("settings-font-plus", "+", 1., size < UiSettings::MAX_FONT_SIZE, cx));
        vec![
            card("Editor", vec![self.row("Font size", "Used by every editor tab; changes show right away.", stepper, cx)]),
            card(
                "Motion",
                vec![self.ui_switch(
                    "settings-reduce-motion",
                    self.settings.reduce_motion,
                    "Reduce motion",
                    "Skip fades and slides: menus, cards and colours switch instantly.",
                    |s| s.reduce_motion = !s.reduce_motion,
                    cx,
                )],
            ),
        ]
    }

    fn render_workspaces(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let accent = theme::active_accent(cx).color();
        let card = |title, rows| card(title, &self.query, accent, rows);
        let dir_changed = {
            let typed = self.typed_dir(cx);
            !typed.as_os_str().is_empty() && typed != self.projects_dir
        };
        let found = match self.workspace_count {
            0 => "No workspaces in this folder yet.".to_string(),
            1 => "1 workspace in this folder.".to_string(),
            n => format!("{n} workspaces in this folder."),
        };
        let status = match &self.error {
            Some(error) => hint(error.clone(), theme::red_text()),
            None => hint(found, theme::muted()),
        };
        let folder = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(14.))
            .py(px(12.))
            .child(self.label("Projects folder", "Tandom looks here for workspaces: folders with a .workspace.json.", cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().child(Input::new(&self.dir_input).id("settings-dir").prefix(ui::glyph(assets::ICON_FOLDER, px(13.), theme::muted()))))
                    .child(ui::button("settings-browse", "Browse…", ui::ButtonKind::Secondary, false).on_click(cx.listener(|this, _, window, cx| this.browse(window, cx))))
                    .child(
                        ui::button("settings-apply-dir", "Switch", ui::ButtonKind::Primary(accent), !dir_changed)
                            .when(dir_changed, |b| b.on_click(cx.listener(|this, _, window, cx| this.apply_dir(window, cx)))),
                    ),
            )
            .child(status);
        vec![card("Location", vec![folder.into_any_element()])]
    }

    fn render_notifications(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let accent = theme::active_accent(cx).color();
        let card = |title, rows| card(title, &self.query, accent, rows);
        vec![
            card(
                "Alerts",
                vec![
                    self.ui_switch(
                        "settings-notify-in-app",
                        self.settings.notify_in_app,
                        "Cards in the window",
                        "A card slides in at the top right when another ticket finishes or needs input.",
                        |s| s.notify_in_app = !s.notify_in_app,
                        cx,
                    ),
                    self.ui_switch(
                        "settings-notify-native",
                        self.settings.notify_native,
                        "System notifications",
                        "Pops up at the top right of the screen while Tandom is in the background.",
                        |s| s.notify_native = !s.notify_native,
                        cx,
                    ),
                ],
            ),
            card(
                "Sounds",
                vec![
                    self.claude_switch(
                        "settings-claude-sound-done",
                        self.claude.sound_done,
                        "Sound when done",
                        "A chime when Claude finishes a turn.",
                        |s| s.sound_done = !s.sound_done,
                        cx,
                    ),
                    self.claude_switch(
                        "settings-claude-sound-question",
                        self.claude.sound_question,
                        "Sound on a question",
                        "A chime when Claude waits for an answer or a permission.",
                        |s| s.sound_question = !s.sound_question,
                        cx,
                    ),
                ],
            ),
        ]
    }

    /// The AI agents page: which agent new sessions use, a card per agent (its mark, how it
    /// signs in, what a new session starts with) and dev servers. Every agent in
    /// [`Provider::ALL`] gets its card.
    fn render_agents(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let accent = theme::active_accent(cx).color();
        let view = cx.entity();
        let claude = &self.claude;

        let start_with = {
            let view = view.clone();
            let current = claude.provider;
            picker("settings-provider", current.cli_name().to_string())
                .icon(
                    Icon::empty()
                        .path(provider_mark_path(current))
                        .text_color(provider_mark_colour(current)),
                )
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
                    Provider::ALL
                        .into_iter()
                        .fold(menu.check_side(Side::Right), |menu, value| {
                            let icon = Icon::empty()
                                .path(provider_mark_path(value))
                                .text_color(provider_mark_colour(value));
                            menu.item(
                                PopupMenuItem::new(value.cli_name())
                                    .icon(icon)
                                    .checked(current == value)
                                    .on_click(window.listener_for(
                                        &view,
                                        move |this: &mut SettingsDialog, _, _, cx| {
                                            this.change_claude(|s| s.provider = value, cx)
                                        },
                                    )),
                            )
                        })
                })
        };
        let mut cards = vec![card(
            "New sessions",
            &self.query,
            accent,
            vec![self.row("Start with", "The agent a new session talks to. A session can switch with the agent button under its input.", start_with, cx)],
        )
        .child(
            div().px(px(2.)).child(hint("Each session can still pick its own agent, model, effort and permissions under its input.", theme::muted())),
        )];
        for provider in Provider::ALL {
            cards.push(self.agent_card(provider, accent, cx));
        }
        cards.push(card(
            "Dev servers",
            &self.query,
            accent,
            vec![self.claude_switch(
                "settings-claude-open-dev-servers",
                claude.open_dev_servers,
                "Open in a browser tab",
                "When an agent starts a dev server (npm run dev, php artisan serve, …) its page opens next to your files.",
                |s| s.open_dev_servers = !s.open_dev_servers,
                cx,
            )],
        ));
        cards
    }

    /// One agent's card: its mark and name above, then how it signs in and what a new session
    /// of it starts with.
    fn agent_card(&self, provider: Provider, accent: Hsla, cx: &mut Context<Self>) -> Div {
        let view = cx.entity();
        let defaults = self.claude.defaults_for(provider);
        let models = self
            .agent_models
            .iter()
            .find(|(p, _)| *p == provider)
            .map(|(_, models)| models.clone())
            .unwrap_or_default();
        // driver ids: settings-claude-model, settings-codex-effort, ...
        let id = |what: &str| {
            SharedString::from(format!(
                "settings-{}-{what}",
                provider.name().to_ascii_lowercase()
            ))
        };

        let model = {
            let view = view.clone();
            let current = defaults.default_model.clone();
            picker(id("model"), logic::model_label(&models, current.as_deref()))
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
                    models.iter().cloned().fold(menu, |menu, choice| {
                        let chosen = choice.id.clone();
                        menu.item(
                            PopupMenuItem::new(choice.label)
                                .checked(current == choice.id)
                                .on_click(window.listener_for(
                                    &view,
                                    move |this: &mut SettingsDialog, _, _, cx| {
                                        let chosen = chosen.clone();
                                        this.change_claude(
                                            |s| s.set_default_model(provider, chosen),
                                            cx,
                                        )
                                    },
                                )),
                        )
                    })
                })
        };
        let effort =
            {
                let view = view.clone();
                let current = defaults.default_effort.clone();
                picker(id("effort"), logic::effort_label(current.as_deref()))
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
                        api::efforts_for(provider)
                            .into_iter()
                            .fold(menu, |menu, choice| {
                                let chosen = choice.id.clone();
                                menu.item(
                                    PopupMenuItem::new(choice.label)
                                        .checked(current == choice.id)
                                        .on_click(window.listener_for(
                                            &view,
                                            move |this: &mut SettingsDialog, _, _, cx| {
                                                let chosen = chosen.clone();
                                                this.change_claude(
                                                    |s| s.set_default_effort(provider, chosen),
                                                    cx,
                                                )
                                            },
                                        )),
                                )
                            })
                    })
            };
        let mode = self.claude.permission_mode_for(provider);
        let permissions = {
            let view = view.clone();
            let current = mode.clone();
            picker(id("permissions"), logic::permission_label(&current)).dropdown_menu_with_anchor(
                Anchor::TopRight,
                move |menu, window, _| {
                    api::permission_modes_for(provider)
                        .into_iter()
                        .fold(menu, |menu, choice| {
                            menu.item(
                                PopupMenuItem::new(choice.label)
                                    .checked(current == choice.id)
                                    .on_click(window.listener_for(
                                        &view,
                                        move |this: &mut SettingsDialog, _, _, cx| {
                                            this.change_claude(
                                                |s| {
                                                    s.set_permission_mode(
                                                        provider,
                                                        choice.id.to_string(),
                                                    )
                                                },
                                                cx,
                                            )
                                        },
                                    )),
                            )
                        })
                },
            )
        };
        let hint_text = logic::permission_hint(&mode);
        let colour = if api::is_full_access(&mode) {
            theme::red_text()
        } else {
            theme::muted()
        };
        let permission_note = (!hint_text.is_empty()).then(|| hint(hint_text, colour));

        let mut rows = Vec::new();
        if provider == Provider::Claude {
            rows.push(self.claude_sign_in(cx));
        }
        rows.push(self.row("Model", "The model a new session starts on.", model, cx));
        rows.push(self.row("Effort", provider.effort_about(), effort, cx));
        rows.push(self.row_with_note(
            provider.permission_title(),
            provider.permission_about(),
            permission_note,
            permissions,
            cx,
        ));

        let title = div()
            .flex()
            .items_center()
            .gap(px(7.))
            .px(px(2.))
            .child(provider_mark(provider, px(14.)))
            .child(
                div()
                    .text_size(theme::FONT_SMALL)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_soft())
                    .child(marked(provider.cli_name(), &self.query, accent)),
            )
            .child(
                div()
                    .text_size(theme::FONT_SMALL)
                    .text_color(theme::muted())
                    .child(provider.vendor()),
            );
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(title)
            .child(rows_box(rows))
            .child(div().px(px(2.)).child(hint(
                format!("{} {}", provider.about(), provider.sign_in_hint()),
                theme::muted(),
            )))
    }

    /// Claude Code's sign-in: its own login or an API key.
    fn claude_sign_in(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let current = self.claude.connection;
        let label = match current {
            ClaudeConnection::Login => "Claude Code login",
            ClaudeConnection::ApiKeyEnv => "API key from environment",
        };
        let connection = picker("settings-claude-connection", label.to_string())
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
                let choices = [
                    (ClaudeConnection::Login, "Claude Code login"),
                    (ClaudeConnection::ApiKeyEnv, "API key from environment"),
                ];
                choices.into_iter().fold(menu, |menu, (value, label)| {
                    menu.item(
                        PopupMenuItem::new(label)
                            .checked(current == value)
                            .on_click(window.listener_for(
                                &view,
                                move |this: &mut SettingsDialog, _, _, cx| {
                                    this.change_claude(|s| s.connection = value, cx)
                                },
                            )),
                    )
                })
            });
        let key_missing = current == ClaudeConnection::ApiKeyEnv && !api::api_key_in_env();
        let key_note = key_missing.then(|| {
            hint(
                "ANTHROPIC_API_KEY isn't set where Tandom was started. Start it with the key set, or sign in with Claude Code instead.",
                theme::amber_text(),
            )
        });
        self.row_with_note(
            "Sign in with",
            "How the Claude Code CLI gets access.",
            key_note,
            connection,
            cx,
        )
    }

    fn render_updates(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let accent = theme::active_accent(cx).color();
        let card = |title, rows| card(title, &self.query, accent, rows);
        let version = div()
            .flex()
            .items_center()
            .gap(px(16.))
            .px(px(14.))
            .py(px(10.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(format!("Tandom {}", ws_core::update::CURRENT))
                    .child(hint("The version you're running.", theme::muted())),
            )
            .child(ui::button("settings-check-now", "Check now", ui::ButtonKind::Secondary, false).on_click(|_, _, cx| crate::updater::check_now(cx)))
            .into_any_element();
        vec![card(
            "Version",
            vec![
                version,
                self.ui_switch(
                    "settings-check-updates",
                    self.settings.check_updates,
                    "Check automatically",
                    "Looks on GitHub at launch and every few hours.",
                    |s| s.check_updates = !s.check_updates,
                    cx,
                ),
            ],
        )]
    }
}

#[cfg(test)]
mod tests {
    use super::{expand_home, Page};
    use std::path::PathBuf;

    #[test]
    fn tilde_means_home() {
        let home = || Some(PathBuf::from("/home/u"));
        assert_eq!(expand_home("~", home()), PathBuf::from("/home/u"));
        assert_eq!(expand_home(" ~/Projects ", home()), PathBuf::from("/home/u/Projects"));
        assert_eq!(expand_home("/abs/path", home()), PathBuf::from("/abs/path"));
        assert_eq!(expand_home("~other/x", home()), PathBuf::from("~other/x"));
        assert_eq!(expand_home("~/x", None), PathBuf::from("~/x"));
    }

    #[test]
    fn search_finds_pages_by_title_and_words() {
        let found = |query: &str| Page::ALL.into_iter().filter(|page| page.matches(query)).collect::<Vec<_>>();
        assert_eq!(found("font"), vec![Page::Appearance]);
        assert_eq!(found("sound"), vec![Page::Notifications]);
        assert_eq!(found("projects"), vec![Page::Workspaces]);
        assert_eq!(found("model"), vec![Page::Agents]);
        assert_eq!(found("version"), vec![Page::Updates]);
        assert!(found("nothing like this").is_empty());
    }
}
