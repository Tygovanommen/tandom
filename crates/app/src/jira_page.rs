//! Jira in Settings → Extensions: its row in the list, and its own page, with the sites the user is signed in to, and what New worktree does with their issues
//! (`tandom_core::jira::Settings`). The only place to sign in: the New worktree dialog just lists.

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::jira::{self, Naming, Settings, StartWork};

use crate::settings_dialog::{hint, line, picker, setting_row, titled};
use crate::jira_picker::PAUSE;
use crate::theme::px;
use crate::{assets, theme, ui};

pub enum JiraPageEvent {
    /// Its row in the list of extensions was clicked, or it was just installed: show its page.
    Open,
    /// A setting changed, or a site was added or removed: apply and save it.
    Changed(Settings),
    /// The open workspace's issues are on this site.
    WorkspaceSite(String),
}

/// The open workspace, as far as this page is about it.
struct OpenWorkspace {
    name: String,
    issue_url: Option<String>,
    /// A plain folder has no config to keep a site in.
    folder: bool,
}

/// The sign-in form, while it is open.
struct Form {
    checking: bool,
    error: Option<SharedString>,
}

pub struct JiraPage {
    settings: Settings,
    /// Who is signed in to each site; not in here while that is asked.
    accounts: Vec<(String, Result<String, jira::Error>)>,
    asked: bool,
    form: Option<Form>,
    address: Entity<InputState>,
    email: Entity<InputState>,
    token: Entity<InputState>,
    jql: Entity<InputState>,
    /// About how many issues the own filter finds, or what is wrong with it; `None` while that is asked.
    found: Option<Result<u64, jira::Error>>,
    _count: Task<()>,
    workspace: Option<OpenWorkspace>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<JiraPageEvent> for JiraPage {}

impl JiraPage {
    pub fn new(settings: Settings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut field = |placeholder: &'static str, masked: bool| cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).masked(masked));
        let (address, email, token) = (field("acme.atlassian.net", false), field("you@example.com", false), field("API token", true));
        let jql = field("project = SHOP AND status = \"To Do\"", false);
        jql.update(cx, |input, cx| input.set_value(settings.jql.clone(), window, cx));
        let mut subscriptions = vec![cx.subscribe(&jql, |this, input, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                let jql = input.read(cx).value().trim().to_string();
                if jql != this.settings.jql {
                    this.change(|s| s.jql = jql, cx);
                    this.count(cx);
                }
            }
        })];
        for input in [&address, &email, &token] {
            subscriptions.push(cx.subscribe_in(input, window, |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.sign_in(window, cx);
                }
            }));
        }
        JiraPage { settings, accounts: Vec::new(), asked: false, form: None, address, email, token, jql, found: None, _count: Task::ready(()), workspace: None, _subscriptions: subscriptions }
    }

    /// The page is shown: asks each site who is signed in, once.
    pub fn shown(&mut self, cx: &mut Context<Self>) {
        if !std::mem::replace(&mut self.asked, true) {
            for site in self.settings.sites.clone() {
                self.ask_account(site, cx);
            }
            self.count(cx);
        }
    }

    pub fn set_workspace(&mut self, name: String, issue_url: Option<String>, folder: bool, cx: &mut Context<Self>) {
        self.workspace = Some(OpenWorkspace { name, issue_url, folder });
        cx.notify();
    }

    fn change(&mut self, edit: impl FnOnce(&mut Settings), cx: &mut Context<Self>) {
        edit(&mut self.settings);
        cx.emit(JiraPageEvent::Changed(self.settings.clone()));
        cx.notify();
    }

    /// The site to try the own filter on: the open workspace's, or else the first.
    fn site_to_try(&self) -> Option<String> {
        let of_workspace = self.workspace.as_ref().and_then(|workspace| self.settings.site_for(workspace.issue_url.as_deref()));
        of_workspace.or_else(|| self.settings.sites.first().cloned())
    }

    /// Tries the own filter, once typing pauses.
    fn count(&mut self, cx: &mut Context<Self>) {
        self.found = None;
        self._count = Task::ready(());
        cx.notify();
        let (jql, Some(site)) = (self.settings.jql.clone(), self.site_to_try()) else {
            return;
        };
        if jql.is_empty() {
            return;
        }
        self._count = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            let found = cx.background_spawn(async move { jira::count(&site, &jql) }).await;
            this.update(cx, |this, cx| {
                this.found = Some(found);
                cx.notify();
            })
            .ok();
        });
    }

    fn install(&mut self, cx: &mut Context<Self>) {
        self.change(|s| (s.installed, s.enabled) = (true, true), cx);
        // it does nothing before the user signs in there
        cx.emit(JiraPageEvent::Open);
    }

    /// Signs out everywhere and forgets the settings.
    fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sites = std::mem::take(&mut self.settings.sites);
        self.accounts.clear();
        self.form = None;
        self.change(|s| *s = Settings::default(), cx);
        self.jql.update(cx, |input, cx| input.set_value("", window, cx));
        cx.background_spawn(async move { sites.iter().for_each(|site| jira::sign_out(site)) }).detach();
    }

    /// Install, or Remove and the on/off switch.
    fn control(&self, cx: &mut Context<Self>) -> AnyElement {
        if !self.settings.installed {
            return ui::button("jira-install", "Install", ui::ButtonKind::Secondary, false)
                .on_click(cx.listener(|this, _, _, cx| {
                    // not a click on the row under it too
                    cx.stop_propagation();
                    this.install(cx);
                }))
                .into_any_element();
        }
        // a sign-in that is under way would come back after removing
        let signing_in = self.form.as_ref().is_some_and(|form| form.checking);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(12.))
            .when(!signing_in, |row| {
                row.child(ui::ghost_button("jira-remove", "Remove").on_click(cx.listener(|this, _, window, cx| {
                    cx.stop_propagation();
                    this.remove(window, cx);
                })))
            })
            .child(ui::toggle("jira-on", self.settings.enabled).aria_label("Use Jira").on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.change(|s| s.enabled = !s.enabled, cx);
            })))
            .into_any_element()
    }

    /// Its row in the list of extensions, like those of the browser's (`extensions_page.rs`).
    pub fn extension_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let off = self.settings.installed && !self.settings.enabled;
        ui::fade_row("extension-row-jira", theme::hover())
            .aria_label("Jira")
            .aria_description("Atlassian")
            .flex()
            .items_center()
            .gap(px(12.))
            .min_h(px(56.))
            .px(px(14.))
            .py(px(8.))
            .rounded(theme::radius_panel())
            .cursor_pointer()
            .child(img(assets::LOGO_JIRA).size(px(30.)).flex_none().when(off, |logo| logo.opacity(0.4)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().font_weight(FontWeight::MEDIUM).child("Jira"))
                    .child(hint("Atlassian", theme::muted())),
            )
            .child(self.control(cx))
            .on_click(cx.listener(|_, _, _, cx| cx.emit(JiraPageEvent::Open)))
            .into_any_element()
    }

    fn ask_account(&mut self, site: String, cx: &mut Context<Self>) {
        self.accounts.retain(|(of, _)| *of != site);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let asked = site.clone();
            let account = cx.background_spawn(async move { jira::account(&asked) }).await;
            this.update(cx, |this, cx| {
                this.accounts.retain(|(of, _)| *of != site);
                this.accounts.push((site, account));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Opens the sign-in form, for `site` when it is known.
    fn open_form(&mut self, site: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let first = if site.is_some() { &self.email } else { &self.address };
        first.update(cx, |input, cx| input.focus(window, cx));
        self.address.update(cx, |input, cx| input.set_value(site.unwrap_or_default(), window, cx));
        self.token.update(cx, |input, cx| input.set_value("", window, cx));
        self.form = Some(Form { checking: false, error: None });
        cx.notify();
    }

    fn sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_string();
        let (site, email, token) = (jira::site(&text(&self.address)), text(&self.email), text(&self.token));
        let Some(form) = self.form.as_mut().filter(|form| !form.checking) else {
            return;
        };
        cx.notify();
        let Some(site) = site else {
            form.error = Some("Fill in the address of your Jira, such as acme.atlassian.net.".into());
            return;
        };
        *form = Form { checking: true, error: None };
        cx.spawn_in(window, async move |this, cx| {
            let asked = site.clone();
            let result = cx.background_spawn(async move { jira::sign_in(&asked, &email, &token) }).await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(name) => {
                        this.form = None;
                        this.token.update(cx, |input, cx| input.set_value("", window, cx));
                        this.accounts.retain(|(of, _)| *of != site);
                        this.accounts.push((site.clone(), Ok(name)));
                        this.change(
                            |s| {
                                if !s.sites.contains(&site) {
                                    s.sites.push(site);
                                }
                            },
                            cx,
                        );
                        this.count(cx);
                    }
                    Err(why) => this.form = Some(Form { checking: false, error: Some(why.into()) }),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn sign_out(&mut self, site: String, cx: &mut Context<Self>) {
        self.accounts.retain(|(of, _)| *of != site);
        self.change(|s| s.sites.retain(|of| *of != site), cx);
        cx.background_spawn(async move { jira::sign_out(&site) }).detach();
    }

    fn site_row(&self, ix: usize, site: &str, cx: &mut Context<Self>) -> AnyElement {
        let account = self.accounts.iter().find(|(of, _)| of == site).map(|(_, account)| account);
        let (about, again) = match account {
            None => (hint("Looking who is signed in…", theme::muted()), false),
            Some(Ok(name)) => (hint(format!("Signed in as {name}"), theme::muted()), false),
            Some(Err(jira::Error::SignIn)) => (hint("Jira does not accept the login any more.", theme::amber_text()), true),
            Some(Err(jira::Error::Other(why))) => (hint(why.clone(), theme::amber_text()), false),
        };
        let (sign_in, leave) = (site.to_string(), site.to_string());
        let buttons = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .when(again, |buttons| {
                buttons.child(
                    ui::button(ui::eid("jira-sign-in-again", ix), "Sign in again", ui::ButtonKind::Secondary, false)
                        .on_click(cx.listener(move |this, _, window, cx| this.open_form(Some(sign_in.clone()), window, cx))),
                )
            })
            .child(ui::ghost_button(ui::eid("jira-sign-out", ix), "Sign out").on_click(cx.listener(move |this, _, _, cx| this.sign_out(leave.clone(), cx))));
        line(site.to_string(), about, buttons)
    }

    fn render_form(&self, form: &Form, cx: &mut Context<Self>) -> AnyElement {
        let checking = form.checking;
        let field = |label: &'static str, input: &Entity<InputState>, id: &'static str| {
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .child(div().w(px(110.)).flex_none().text_color(theme::text_soft()).child(label))
                .child(div().flex_1().min_w_0().child(Input::new(input).text_size(theme::font_size()).bg(theme::input_bg()).id(id).aria_label(label).disabled(checking)))
        };
        let sign_in = if checking {
            ui::busy_button("jira-sign-in", "Checking…", ui::ButtonKind::Secondary)
        } else {
            ui::button("jira-sign-in", "Sign in", ui::ButtonKind::Secondary, false).on_click(cx.listener(|this, _, window, cx| this.sign_in(window, cx)))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(14.))
            .child(field("Jira address", &self.address, "jira-address"))
            .child(field("Email address", &self.email, "jira-email"))
            .child(field("API token", &self.token, "jira-token"))
            .child(hint("Make the token without scopes. Tandom hands it to git's credential helper, on a Mac the Keychain.", theme::muted()))
            .children(form.error.clone().map(|why| hint(why, theme::red_text())))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(sign_in)
                    .child(
                        ui::button_with_icon("jira-token-page", assets::ICON_EXTERNAL, "Create API token", ui::ButtonKind::Secondary)
                            .on_click(|_, _, cx| cx.open_url(jira::TOKEN_PAGE)),
                    )
                    .child(ui::ghost_button("jira-cancel", "Cancel").on_click(cx.listener(|this, _, _, cx| {
                        this.form = None;
                        cx.notify();
                    }))),
            )
            .into_any_element()
    }

    /// A dropdown for one of the settings.
    fn choice<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        name: &'static str,
        current: T,
        choices: &'static [(T, &'static str)],
        set: fn(&mut Settings, T),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let view = cx.entity();
        let label = choices.iter().find(|(value, _)| *value == current).map_or("", |(_, label)| label);
        picker(id, name, label.to_string()).dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
            choices.iter().fold(menu, |menu, &(value, label)| {
                let pick = window.listener_for(&view, move |this: &mut JiraPage, _, _, cx| this.change(|s| set(s, value), cx));
                menu.item(PopupMenuItem::new(label).checked(value == current).on_click(pick))
            })
        })
    }

    /// A setting that is on or off, as a row.
    fn switch(&self, id: &'static str, label: &'static str, about: &'static str, on: bool, flip: fn(&mut Settings), cx: &mut Context<Self>) -> AnyElement {
        ui::toggle(id, on)
            .aria_label(label)
            .gap(px(16.))
            .min_h(px(56.))
            .px(px(14.))
            .py(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().font_weight(FontWeight::MEDIUM).child(label))
                    .child(hint(about, theme::muted())),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.change(flip, cx)))
            .into_any_element()
    }

    fn options(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let naming = self.choice(
            "jira-naming",
            "Name of the worktree",
            self.settings.naming,
            &[(Naming::Key, "LOGIN-42"), (Naming::KeyAndTitle, "LOGIN-42-login-form")],
            |s, value| s.naming = value,
            cx,
        );
        let start = self.choice(
            "jira-start-work",
            "Move to in progress",
            self.settings.start_work,
            &[(StartWork::Ask, "When I tick it"), (StartWork::Always, "Unless I untick it"), (StartWork::Never, "Never")],
            |s, value| s.start_work = value,
            cx,
        );
        let mut rows = vec![setting_row("Name of the worktree", "What picking an issue fills in. You can still change it.", naming)];
        rows.push(setting_row("Move to in progress", "When the worktree is made and nobody works on the issue yet.", start));
        rows.push(self.switch("jira-text-in-prompt", "Issue in the prompt", "A new worktree starts with the issue's description in the agent's input. You send it yourself.", self.settings.text_in_prompt, |s| s.text_in_prompt = !s.text_in_prompt, cx));
        rows.push(self.switch("jira-title-in-pulls", "Title of pull requests", "Start with the issue's title when there is more than one commit.", self.settings.title_in_pulls, |s| s.title_in_pulls = !s.title_in_pulls, cx));
        rows.push(self.switch("jira-review-on-pull", "Move to in review", "When you open the worktree's pull requests, unless they are drafts.", self.settings.review_on_pull, |s| s.review_on_pull = !s.review_on_pull, cx));
        let result = match (&self.found, self.site_to_try().filter(|_| !self.settings.jql.is_empty())) {
            (_, None) => hint("With a filter here, \u{201c}Own filter\u{201d} is one of the choices in the list of issues.", theme::muted()),
            (None, Some(_)) => hint("Trying it\u{2026}", theme::muted()),
            (Some(Ok(0)), Some(site)) => hint(format!("Finds no issues on {site}."), theme::amber_text()),
            (Some(Ok(1)), Some(site)) => hint(format!("Finds 1 issue on {site}."), theme::muted()),
            (Some(Ok(count)), Some(site)) => hint(format!("Finds about {count} issues on {site}."), theme::muted()),
            (Some(Err(jira::Error::SignIn)), Some(site)) => hint(format!("Sign in to {site} again to try it."), theme::amber_text()),
            (Some(Err(jira::Error::Other(why))), Some(_)) => hint(why.clone(), theme::red_text()),
        };
        rows.push(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .px(px(14.))
                .py(px(10.))
                .child(div().font_weight(FontWeight::MEDIUM).child("Own filter (JQL)"))
                .child(Input::new(&self.jql).text_size(theme::font_size()).bg(theme::input_bg()).id("jira-jql").aria_label("Own filter (JQL)"))
                .child(div().id("jira-jql-result").child(result))
                .into_any_element(),
        );
        rows
    }

    /// Where the open workspace's issues are.
    fn workspace_row(&self, workspace: &OpenWorkspace, cx: &mut Context<Self>) -> AnyElement {
        let current = self.settings.site_for(workspace.issue_url.as_deref());
        let about = match (&workspace.issue_url, &current) {
            (_, Some(_)) => "New worktree lists the issues of this site.".to_string(),
            (Some(url), None) if jira::site(url).is_none() => format!("Uses another issue tracker: {url}"),
            (Some(url), None) => format!("Its issues are on {}. Sign in to it above.", jira::site(url).unwrap_or_default()),
            (None, None) => "Choose which site its issues are on.".into(),
        };
        if workspace.folder {
            return setting_row("Site", about, div().text_color(theme::muted()).children(current));
        }
        let (view, sites) = (cx.entity(), self.settings.sites.clone());
        let label = current.clone().unwrap_or_else(|| "Choose…".into());
        let control = picker("jira-workspace-site", "Site", label).dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
            sites.iter().fold(menu, |menu, site| {
                let chosen = site.clone();
                let pick = window.listener_for(&view, move |this: &mut JiraPage, _, _, cx| {
                    if let Some(workspace) = &mut this.workspace {
                        workspace.issue_url = Some(jira::issue_url(&chosen));
                    }
                    cx.emit(JiraPageEvent::WorkspaceSite(chosen.clone()));
                    cx.notify();
                });
                menu.item(PopupMenuItem::new(site.clone()).checked(current.as_ref() == Some(site)).on_click(pick))
            })
        });
        setting_row("Site", about, control)
    }
}

impl Render for JiraPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let about = match (self.settings.installed, self.settings.enabled) {
            (false, _) => "Pick your Jira issues in New worktree. It is part of Tandom, so nothing is downloaded.",
            (true, true) => "Removing it signs you out and forgets these settings.",
            (true, false) => "Turned off. Your sites and settings are kept.",
        };
        let page = div().flex().flex_col().gap(px(24.)).child(ui::rows_box([setting_row("Use Jira", about, self.control(cx))]));
        if !self.settings.active() {
            return page;
        }
        let connected = !self.settings.sites.is_empty();
        let mut sites: Vec<AnyElement> = self.settings.sites.iter().enumerate().map(|(ix, site)| self.site_row(ix, site, cx)).collect();
        match &self.form {
            Some(form) => sites.push(self.render_form(form, cx)),
            None => {
                let (title, about) = match connected {
                    true => ("Another site", "For a client with a Jira of its own."),
                    false => ("Not connected", "Connect Jira Cloud to name worktrees after your issues."),
                };
                let add = ui::button("jira-connect", if connected { "Add site" } else { "Connect Jira" }, ui::ButtonKind::Secondary, false)
                    .on_click(cx.listener(|this, _, window, cx| this.open_form(None, window, cx)));
                sites.push(setting_row(title, about, add));
            }
        }
        page.child(titled("Sites", sites))
            .when(connected, |page| {
                let options = self.options(cx);
                page.child(titled("New worktree", options)).children(
                    self.workspace.as_ref().map(|workspace| titled(format!("This workspace, {}", workspace.name), vec![self.workspace_row(workspace, cx)])),
                )
            })
    }
}
