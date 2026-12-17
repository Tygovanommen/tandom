//! The main window: which workspaces exist, which tickets are open, and the layout around the
//! three panels of the active ticket. Everything that touches disk or git runs on the
//! background executor and comes back as plain data.

mod rail;
mod status_bar;
mod title_bar;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::component::notification::Notification;
use gpui_kit::component::resizable::{h_resizable, resizable_panel, ResizableState};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _};
use gpui_kit::*;
use ws_core::api::{self, AppState, RepoKind, RepoStatus, Ticket, Workspace};

use crate::claude_contract::{ClaudePanelEvent, PanelContext};
use crate::claude_panel::ClaudePanel;
use crate::editor_pane::{EditorEvent, EditorPane};
use crate::file_tree::RepoRoot;
use crate::files_panel::{FilesEvent, FilesPanel};
use crate::finish_dialog::{FinishDialog, FinishEvent};
use crate::new_ticket_dialog::{NewTicketDialog, NewTicketEvent};
use crate::theme::{self, WorkspaceAccent};
use crate::ui_state::{self, TicketUi, UiState};

/// How often git state is read again while the window has focus.
const GIT_POLL: Duration = Duration::from_secs(5);
/// How long after a change the tab and folder state is written.
const UI_SAVE_DELAY: Duration = Duration::from_millis(600);

/// Everything one open ticket keeps in memory, so switching back to it loses nothing.
struct TicketView {
    ticket: Ticket,
    files: Entity<FilesPanel>,
    editor: Entity<EditorPane>,
    claude: Entity<ClaudePanel>,
    _subscriptions: Vec<Subscription>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Menu {
    Workspaces,
    Tickets,
    /// The background tasks dropdown in the status bar.
    Background,
}

/// A subagent still running, for the status bar's background tasks dropdown.
struct BackgroundTask {
    ticket_dir: PathBuf,
    ticket_name: String,
    label: String,
    started: Instant,
}

/// Changed files and commits to push of a ticket, over its own checkouts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Summary {
    changed: u32,
    ahead: u32,
}

impl Summary {
    fn label(&self) -> String {
        match (self.changed, self.ahead) {
            (0, 0) => "clean".into(),
            (0, ahead) => format!("↑{ahead}"),
            (changed, 0) => format!("{changed} changed"),
            (changed, ahead) => format!("{changed} changed ↑{ahead}"),
        }
    }

    fn is_clean(&self) -> bool {
        self.changed == 0
    }
}

/// Commits that are not on the remote: ahead of the upstream, or on no remote at all.
fn ahead_of(status: &RepoStatus) -> u32 {
    if status.upstream.is_some() {
        status.ahead
    } else {
        status.unpushed
    }
}

pub struct Shell {
    state: AppState,
    ui_state: UiState,
    projects_dir: PathBuf,
    workspaces: Vec<Workspace>,
    /// False until the state file and the workspaces were read.
    loaded: bool,
    /// The ticket folder on screen.
    active: Option<PathBuf>,
    views: HashMap<PathBuf, TicketView>,
    /// Per workspace root, the ticket that was last shown.
    last_ticket: HashMap<PathBuf, PathBuf>,
    /// Git state per checkout folder, as last read.
    statuses: HashMap<PathBuf, RepoStatus>,
    menu: Option<Menu>,
    /// The menu a click outside just closed, so the click on its own button does not reopen it.
    menu_closed: Option<(Menu, Instant)>,
    columns: Entity<ResizableState>,
    git_busy: bool,
    git_again: bool,
    state_save: Option<Task<()>>,
    ui_save: Option<Task<()>>,
    dialog_subscription: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
    _poll: Task<()>,
}

impl Shell {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() && this.loaded {
                this.reload_workspaces(None, window, cx);
                this.refresh_git(window, cx);
                this.refresh_active_files(window, cx);
            }
        })];
        let poll = cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(GIT_POLL).await;
            let alive = this.update_in(cx, |this, window, cx| {
                if window.is_window_active() && this.loaded {
                    this.refresh_git(window, cx);
                }
                // Keeps the background tasks dropdown's elapsed times ticking.
                if !this.background_tasks(cx).is_empty() {
                    cx.notify();
                }
            });
            if alive.is_err() {
                break;
            }
        });
        let this = Shell {
            state: AppState::default(),
            ui_state: UiState::new(),
            projects_dir: PathBuf::new(),
            workspaces: Vec::new(),
            loaded: false,
            active: None,
            views: HashMap::new(),
            last_ticket: HashMap::new(),
            statuses: HashMap::new(),
            menu: None,
            menu_closed: None,
            columns: cx.new(|_| ResizableState::default()),
            git_busy: false,
            git_again: false,
            state_save: None,
            ui_save: None,
            dialog_subscription: None,
            _subscriptions: subscriptions,
            _poll: poll,
        };
        this.load(window, cx);
        this
    }

    /// Reads the saved state and finds the workspaces, then shows the ticket that was active.
    fn load(&self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let (state, ui_state, projects_dir, workspaces) = cx
                .background_spawn(async move {
                    let state = AppState::load();
                    // WS_PROJECTS_DIR points the app at another projects folder (tests, demos)
                    // without changing the saved one.
                    let projects_dir = std::env::var_os("WS_PROJECTS_DIR")
                        .filter(|dir| !dir.is_empty())
                        .map(PathBuf::from)
                        .unwrap_or_else(|| state.projects_dir.clone());
                    let workspaces = api::discover_workspaces(&projects_dir);
                    (state, ui_state::load(), projects_dir, workspaces)
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.state = state;
                this.ui_state = ui_state;
                this.projects_dir = projects_dir;
                this.workspaces = workspaces;
                this.loaded = true;

                // The last ticket per workspace: open tabs are kept in most-recently-used order.
                for dir in this.state.open_tabs.clone() {
                    if let Some((ws, _)) = this.find_ticket(&dir) {
                        this.last_ticket.insert(this.workspaces[ws].root.clone(), dir);
                    }
                }
                let wanted = this.state.active_tab.and_then(|ix| this.state.open_tabs.get(ix)).cloned();
                let first = wanted
                    .filter(|dir| this.find_ticket(dir).is_some())
                    .or_else(|| this.state.open_tabs.iter().rev().find(|dir| this.find_ticket(dir).is_some()).cloned())
                    .or_else(|| this.workspaces.first().and_then(|ws| ws.tickets.first()).map(|t| t.dir.clone()));
                if let Some(dir) = first {
                    this.activate(dir, window, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ----- lookups -------------------------------------------------------------------------

    /// The workspace index and ticket for a ticket folder.
    fn find_ticket(&self, dir: &Path) -> Option<(usize, &Ticket)> {
        self.workspaces
            .iter()
            .enumerate()
            .find_map(|(ix, ws)| ws.tickets.iter().find(|t| t.dir == dir).map(|ticket| (ix, ticket)))
    }

    fn active_workspace(&self) -> Option<(usize, &Workspace)> {
        let (ix, _) = self.find_ticket(self.active.as_deref()?)?;
        Some((ix, &self.workspaces[ix]))
    }

    fn active_ticket(&self) -> Option<&Ticket> {
        self.find_ticket(self.active.as_deref()?).map(|(_, ticket)| ticket)
    }

    fn active_view(&self) -> Option<&TicketView> {
        self.views.get(self.active.as_deref()?)
    }

    /// The repos of a ticket that have files to show, in config order.
    fn repo_roots(ticket: &Ticket) -> Vec<RepoRoot> {
        ticket
            .repos
            .iter()
            .filter(|repo| repo.kind != RepoKind::Missing)
            .map(|repo| RepoRoot { name: repo.name.clone(), dir: repo.dir.clone() })
            .collect()
    }

    /// Git state of a ticket over the checkouts that are its own (not the ones shown from
    /// main). `None` until every one of them was read.
    fn summary(&self, ticket: &Ticket) -> Option<Summary> {
        let mut summary = Summary::default();
        for repo in ticket.repos.iter().filter(|r| matches!(r.kind, RepoKind::Clone | RepoKind::Worktree)) {
            let status = self.statuses.get(&repo.dir)?;
            summary.changed += status.changed;
            summary.ahead += ahead_of(status);
        }
        Some(summary)
    }

    /// Subagents still running, over every open ticket, oldest first.
    fn background_tasks(&self, cx: &App) -> Vec<BackgroundTask> {
        let mut tasks: Vec<BackgroundTask> = self
            .views
            .values()
            .flat_map(|view| {
                let ticket_dir = view.ticket.dir.clone();
                let ticket_name = view.ticket.name.clone();
                view.claude.read(cx).running_agent_tasks().into_iter().map(move |task| BackgroundTask {
                    ticket_dir: ticket_dir.clone(),
                    ticket_name: ticket_name.clone(),
                    label: task.label,
                    started: task.started,
                })
            })
            .collect();
        tasks.sort_by_key(|task| task.started);
        tasks
    }

    // ----- switching -----------------------------------------------------------------------

    /// Shows a ticket, creating its panels the first time.
    fn activate(&mut self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some((ws_ix, ticket)) = self.find_ticket(&dir) else {
            return;
        };
        let ticket = ticket.clone();
        let ws_root = self.workspaces[ws_ix].root.clone();
        let accent = WorkspaceAccent::for_index(ws_ix);
        theme::set_active_accent(accent, cx);
        if !self.views.contains_key(&dir) {
            let view = self.build_view(&ticket, accent, window, cx);
            self.views.insert(dir.clone(), view);
        }
        self.active = Some(dir.clone());
        self.menu = None;
        self.last_ticket.insert(ws_root, dir.clone());

        // Most recently used last; the active one is the last.
        self.state.open_tabs.retain(|tab| *tab != dir);
        self.state.open_tabs.push(dir.clone());
        self.state.active_tab = Some(self.state.open_tabs.len() - 1);
        self.save_state(cx);

        if let Some(view) = self.views.get(&dir) {
            view.editor.update(cx, |editor, cx| editor.focus_active(window, cx));
        }
        self.update_title(window, cx);
        self.push_statuses(cx);
        self.refresh_git(window, cx);
        cx.notify();
    }

    fn build_view(&mut self, ticket: &Ticket, accent: WorkspaceAccent, window: &mut Window, cx: &mut Context<Self>) -> TicketView {
        let roots = Self::repo_roots(ticket);
        let saved = self.ui_state.get(&ticket.dir).cloned().unwrap_or_default();
        let dir = ticket.dir.clone();

        let files = cx.new(|cx| FilesPanel::new(roots.clone(), saved.dirs.clone(), window, cx));
        let editor = cx.new(|_| EditorPane::new(roots.clone()));
        let claude = cx.new(|cx| {
            ClaudePanel::new(
                PanelContext {
                    ticket_dir: dir.clone(),
                    add_dirs: roots.iter().map(|r| r.dir.clone()).collect(),
                    repo_names: roots.iter().map(|r| r.name.clone()).collect(),
                    accent: accent.color,
                    sessions: self.state.sessions_for(&dir).to_vec(),
                    active_session: self.state.active_session_for(&dir),
                    settings: self.state.claude.clone(),
                },
                window,
                cx,
            )
        });

        let subscriptions = vec![
            cx.subscribe_in(&files, window, {
                let dir = dir.clone();
                move |this, _, event: &FilesEvent, window, cx| this.on_files_event(&dir, event, window, cx)
            }),
            cx.subscribe_in(&editor, window, {
                let dir = dir.clone();
                move |this, _, event: &EditorEvent, window, cx| this.on_editor_event(&dir, event, window, cx)
            }),
            cx.subscribe_in(&claude, window, {
                let dir = dir.clone();
                move |this, _, event: &ClaudePanelEvent, window, cx| this.on_claude_event(&dir, event, window, cx)
            }),
        ];

        // Tabs from the last run. Files that are gone show their error in the tab; skip them.
        editor.update(cx, |pane, cx| {
            for file in &saved.files {
                pane.open(file.clone(), None, false, window, cx);
            }
            if let Some(active) = &saved.active {
                pane.activate_path(active, window, cx);
            }
        });
        TicketView { ticket: ticket.clone(), files, editor, claude, _subscriptions: subscriptions }
    }

    /// Rail and workspace menu: go to the workspace's last ticket, or its main folder.
    fn switch_workspace(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ws) = self.workspaces.get(ix) else {
            return;
        };
        let last = self.last_ticket.get(&ws.root).filter(|dir| ws.tickets.iter().any(|t| t.dir == **dir)).cloned();
        let Some(dir) = last.or_else(|| ws.tickets.first().map(|t| t.dir.clone())) else {
            return;
        };
        self.activate(dir, window, cx);
    }

    fn update_title(&self, window: &mut Window, _cx: &mut Context<Self>) {
        let title = match (self.active_workspace(), self.active_ticket()) {
            (Some((_, ws)), Some(ticket)) => format!("{} · {} — Workspaces", ws.name, ticket.name),
            _ => "Workspaces".to_string(),
        };
        window.set_window_title(&title);
    }

    // ----- refreshing ----------------------------------------------------------------------

    /// Looks for workspaces and tickets again (another program may have made or removed some),
    /// then shows `then` when given.
    fn reload_workspaces(&mut self, then: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let projects_dir = self.projects_dir.clone();
        cx.spawn_in(window, async move |this, cx| {
            let workspaces = cx.background_spawn(async move { api::discover_workspaces(&projects_dir) }).await;
            this.update_in(cx, |this, window, cx| {
                this.workspaces = workspaces;
                // Views of tickets that are gone go too (their Claude sessions stop).
                let gone: Vec<PathBuf> = this.views.keys().filter(|dir| this.find_ticket(dir).is_none()).cloned().collect();
                for dir in gone {
                    this.rescue_unsaved(&dir, window, cx);
                    this.forget_ticket(&dir, cx);
                }
                let target = then
                    .filter(|dir| this.find_ticket(dir).is_some())
                    .or_else(|| this.active.clone().filter(|dir| this.find_ticket(dir).is_some()));
                match target {
                    Some(dir) if this.active.as_ref() != Some(&dir) => this.activate(dir, window, cx),
                    Some(_) => {}
                    None => {
                        this.active = None;
                        if let Some(dir) = this.workspaces.first().and_then(|ws| ws.tickets.first()).map(|t| t.dir.clone()) {
                            this.activate(dir, window, cx);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The unsaved editor texts of a ticket folder that is gone exist only in its tabs, which
    /// are about to be dropped: writes them to a recovery folder and says where.
    fn rescue_unsaved(&mut self, dir: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.views.get(dir) else {
            return;
        };
        let unsaved = view.editor.read(cx).unsaved(cx);
        if unsaved.is_empty() {
            return;
        }
        let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        cx.spawn_in(window, async move |this, cx| {
            let label = name.clone();
            let count = unsaved.len();
            let result = cx.background_spawn(async move { api::save_recovered(&label, &unsaved) }).await;
            this.update_in(cx, |_, window, cx| {
                let note = match result {
                    Ok(folder) => Notification::warning(format!(
                        "{name} is gone from disk. Its {count} unsaved file(s) were saved to {}.",
                        folder.display()
                    )),
                    Err(message) => Notification::error(format!("{name} is gone from disk and its unsaved files could not be saved: {message}")),
                };
                window.push_notification(note.autohide(false), cx);
            })
            .ok();
        })
        .detach();
    }

    /// Drops everything kept for a ticket folder that no longer exists.
    fn forget_ticket(&mut self, dir: &Path, cx: &mut Context<Self>) {
        self.views.remove(dir);
        self.ui_state.remove(dir);
        self.last_ticket.retain(|_, last| last != dir);
        let active_dir = self.active.clone();
        self.state.open_tabs.retain(|tab| tab != dir);
        self.state.active_tab = active_dir.and_then(|active| self.state.open_tabs.iter().position(|tab| *tab == active));
        let key = AppState::key(dir);
        self.state.sessions.remove(&key);
        self.state.active_session.remove(&key);
        self.save_state(cx);
        self.save_ui_state(cx);
    }

    /// Reads git state of the active ticket's repos in the background. Calls made while one is
    /// running are folded into a single follow-up.
    fn refresh_git(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.git_busy {
            self.git_again = true;
            return;
        }
        let Some(ticket) = self.active_ticket() else {
            return;
        };
        let dirs: Vec<PathBuf> = Self::repo_roots(ticket).into_iter().map(|r| r.dir).collect();
        self.read_statuses(dirs, true, window, cx);
    }

    /// Reads git state of every ticket of the active workspace (for the ticket menu).
    fn refresh_workspace_git(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, ws)) = self.active_workspace() else {
            return;
        };
        let mut dirs: Vec<PathBuf> = ws.tickets.iter().flat_map(Self::repo_roots).map(|r| r.dir).collect();
        dirs.sort();
        dirs.dedup();
        self.read_statuses(dirs, false, window, cx);
    }

    fn read_statuses(&mut self, dirs: Vec<PathBuf>, exclusive: bool, window: &mut Window, cx: &mut Context<Self>) {
        if dirs.is_empty() {
            return;
        }
        if exclusive {
            self.git_busy = true;
        }
        cx.spawn_in(window, async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    dirs.into_iter().map(|dir| (api::repo_status(&dir), dir)).collect::<Vec<_>>()
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                let active_dirs: Vec<PathBuf> =
                    this.active_ticket().map(Self::repo_roots).unwrap_or_default().into_iter().map(|r| r.dir).collect();
                let mut changed = false;
                let mut active_changed = false;
                for (status, dir) in read {
                    if this.statuses.get(&dir) != Some(&status) {
                        // The first reading is not a change on disk.
                        active_changed |= this.statuses.contains_key(&dir) && active_dirs.contains(&dir);
                        this.statuses.insert(dir, status);
                        changed = true;
                    }
                }
                if exclusive {
                    this.git_busy = false;
                    if std::mem::take(&mut this.git_again) {
                        this.refresh_git(window, cx);
                    }
                }
                // The panel ignores a list that is the same as the one it has.
                this.push_statuses(cx);
                if active_changed {
                    // Files were added, removed or edited by another program: show that.
                    this.refresh_active_files(window, cx);
                }
                if changed {
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Hands the active ticket's git state to its Files panel (branch names, name colours).
    fn push_statuses(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.active_view() else {
            return;
        };
        let statuses: Vec<Option<RepoStatus>> =
            Self::repo_roots(&view.ticket).iter().map(|root| self.statuses.get(&root.dir).cloned()).collect();
        view.files.update(cx, |files, cx| files.set_statuses(statuses, cx));
    }

    /// Reads the open folders and the unmodified open files of the active ticket again.
    fn refresh_active_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dir) = self.active.clone() {
            self.refresh_files_of(&dir, window, cx);
        }
    }

    fn refresh_files_of(&mut self, dir: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.views.get(dir) else {
            return;
        };
        view.files.update(cx, |files, cx| files.refresh(cx));
        view.editor.update(cx, |editor, cx| editor.reload_unmodified(window, cx));
    }

    // ----- events from the panels ----------------------------------------------------------

    fn on_files_event(&mut self, dir: &Path, event: &FilesEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            FilesEvent::Open { path, at } => {
                if let Some(view) = self.views.get(dir) {
                    view.editor.update(cx, |editor, cx| editor.open(path.clone(), *at, true, window, cx));
                }
            }
            FilesEvent::TreeChanged => self.remember_ui(dir, cx),
        }
    }

    fn on_editor_event(&mut self, dir: &Path, event: &EditorEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            EditorEvent::Changed => {
                if let Some(view) = self.views.get(dir) {
                    let active = view.editor.read(cx).active_file().map(|file| file.path);
                    view.files.update(cx, |files, cx| files.set_active_file(active, cx));
                }
                self.remember_ui(dir, cx);
                cx.notify();
            }
            EditorEvent::Saved => self.refresh_git(window, cx),
        }
    }

    fn on_claude_event(&mut self, dir: &Path, event: &ClaudePanelEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            ClaudePanelEvent::SessionsChanged { sessions, active } => {
                let key = AppState::key(dir);
                if sessions.is_empty() {
                    self.state.sessions.remove(&key);
                } else {
                    self.state.sessions.insert(key.clone(), sessions.clone());
                }
                match active {
                    Some(ix) => self.state.active_session.insert(key, *ix),
                    None => self.state.active_session.remove(&key),
                };
                self.save_state(cx);
            }
            ClaudePanelEvent::SettingsChanged(settings) => {
                self.state.claude = settings.clone();
                self.save_state(cx);
                for (other, view) in &self.views {
                    if other != dir {
                        view.claude.update(cx, |panel, cx| panel.set_settings(settings.clone(), cx));
                    }
                }
            }
            ClaudePanelEvent::FilesTouched => {
                self.refresh_files_of(dir, window, cx);
                if self.active.as_deref() == Some(dir) {
                    self.refresh_git(window, cx);
                }
            }
        }
    }

    // ----- saving --------------------------------------------------------------------------

    /// Writes the app state in the background. A save that has not started yet is replaced.
    fn save_state(&mut self, cx: &mut Context<Self>) {
        let state = self.state.clone();
        let ui_state = self.ui_state.clone();
        self.state_save = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let result = state.save();
                    let _ = ui_state::save(&ui_state);
                    result
                })
                .await;
            if let Err(message) = result {
                this.update(cx, |_, _| eprintln!("workspaces: {message}")).ok();
            }
        }));
    }

    /// Notes the tabs and open folders of a ticket and writes them a little later.
    fn remember_ui(&mut self, dir: &Path, cx: &mut Context<Self>) {
        let Some(view) = self.views.get(dir) else {
            return;
        };
        let editor = view.editor.read(cx);
        let ui = TicketUi {
            files: editor.open_paths(),
            active: editor.active_file().map(|file| file.path),
            dirs: view.files.read(cx).expanded_dirs(),
        };
        if self.ui_state.get(dir) == Some(&ui) {
            return;
        }
        self.ui_state.insert(dir.to_path_buf(), ui);
        self.save_ui_state(cx);
    }

    fn save_ui_state(&mut self, cx: &mut Context<Self>) {
        self.ui_save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(UI_SAVE_DELAY).await;
            let Ok(ui_state) = this.update(cx, |this, _| this.ui_state.clone()) else {
                return;
            };
            cx.background_spawn(async move {
                let _ = ui_state::save(&ui_state);
            })
            .await;
        }));
    }

    // ----- actions (keyboard and menus) ----------------------------------------------------

    pub fn save_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.active_view() {
            view.editor.update(cx, |editor, cx| editor.save_active(window, cx));
        }
    }

    /// Names of the open files with unsaved changes, over all open tickets.
    fn unsaved_files(&self, cx: &App) -> Vec<String> {
        let mut names: Vec<String> = self
            .views
            .values()
            .flat_map(|view| view.editor.read(cx).unsaved(cx))
            .map(|(path, _)| path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
            .collect();
        names.sort();
        names
    }

    /// Quits the app; asks first when files have unsaved changes.
    pub fn request_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.may_close(window, cx) {
            cx.quit();
        }
    }

    /// True when the window may close now. With unsaved files it may not: a dialog asks, and
    /// its "Discard and quit" quits.
    pub fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let unsaved = self.unsaved_files(cx);
        if unsaved.is_empty() {
            return true;
        }
        let text = format!(
            "{} file(s) have changes that are not saved: {}. Quitting discards them.",
            unsaved.len(),
            unsaved.join(", ")
        );
        window.open_dialog(cx, move |dialog, _, _| {
            dialog.title("Unsaved changes").w(px(460.)).overlay_closable(false).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(16.))
                    .child(div().text_color(theme::text_soft()).child(text.clone()))
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                crate::ui::button("quit-cancel", "Cancel", crate::ui::ButtonKind::Secondary, false)
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                            .child(
                                crate::ui::button("quit-discard", "Discard and quit", crate::ui::ButtonKind::Danger, false)
                                    .on_click(|_, _, cx| cx.quit()),
                            ),
                    ),
            )
        });
        false
    }

    pub fn close_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.active_view() {
            view.editor.update(cx, |editor, cx| editor.close_active(window, cx));
        }
    }

    pub fn next_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.active_view() {
            view.editor.update(cx, |editor, cx| editor.next_tab(window, cx));
        }
    }

    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.active_view() {
            view.files.update(cx, |files, cx| files.focus_search(window, cx));
        }
    }

    fn toggle_menu(&mut self, menu: Menu, window: &mut Window, cx: &mut Context<Self>) {
        // The click that closed this menu (mouse down outside it) is the click on its button.
        let just_closed = self
            .menu_closed
            .take()
            .is_some_and(|(closed, at)| closed == menu && at.elapsed() < Duration::from_millis(400));
        self.menu = if self.menu == Some(menu) || just_closed { None } else { Some(menu) };
        if self.menu == Some(Menu::Tickets) {
            self.refresh_workspace_git(window, cx);
        }
        cx.notify();
    }

    fn close_menu(&mut self, cx: &mut Context<Self>) {
        if let Some(menu) = self.menu.take() {
            self.menu_closed = Some((menu, Instant::now()));
            cx.notify();
        }
    }

    pub(super) fn toggle_files_panel(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.state.files_collapsed = !self.state.files_collapsed;
        self.save_state(cx);
        cx.notify();
    }

    pub(super) fn toggle_claude_panel(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.state.claude_collapsed = !self.state.claude_collapsed;
        self.save_state(cx);
        cx.notify();
    }

    /// Shows the active ticket's browser tab, next to its file tabs in the editor.
    #[cfg(target_os = "macos")]
    pub(super) fn toggle_browser_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_view().map(|view| view.editor.clone()) else {
            return;
        };
        editor.update(cx, |editor, cx| editor.show_browser_tab(window, cx));
    }

    fn open_new_ticket(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let Some((_, workspace)) = self.active_workspace() else {
            return;
        };
        let workspace = workspace.clone();
        let title = format!("New ticket in {}", workspace.name);
        let dialog = cx.new(|cx| NewTicketDialog::new(workspace, window, cx));
        self.dialog_subscription = Some(cx.subscribe_in(&dialog, window, |this, _, event: &NewTicketEvent, window, cx| {
            let NewTicketEvent::Created(ticket) = event;
            this.reload_workspaces(Some(ticket.dir.clone()), window, cx);
        }));
        let content = dialog.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            dialog.title(SharedString::from(title.clone())).w(px(480.)).overlay_closable(false).child(content.clone())
        });
        dialog.update(cx, |dialog, cx| dialog.focus_key(window, cx));
        cx.notify();
    }

    fn open_finish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let Some(ticket) = self.active_ticket().filter(|ticket| !ticket.is_main).cloned() else {
            return;
        };
        if self.active_view().is_some_and(|view| view.editor.read(cx).has_modified()) {
            window.push_notification(
                Notification::warning(format!("{} has files with unsaved changes. Save or close them first.", ticket.name)),
                cx,
            );
            cx.notify();
            return;
        }
        let title = format!("Finish {}", ticket.name);
        let dialog = cx.new(|cx| FinishDialog::new(ticket, window, cx));
        self.dialog_subscription = Some(cx.subscribe_in(&dialog, window, |this, _, event: &FinishEvent, window, cx| {
            let FinishEvent::Finished { ticket, removed } = event;
            this.on_finished(ticket, *removed, window, cx);
        }));
        window.open_dialog(cx, move |d, _, _| {
            d.title(SharedString::from(title.clone())).w(px(500.)).overlay_closable(false).child(dialog.clone())
        });
        cx.notify();
    }

    fn on_finished(&mut self, ticket: &Ticket, removed: bool, window: &mut Window, cx: &mut Context<Self>) {
        let main = self
            .find_ticket(&ticket.dir)
            .and_then(|(ws, _)| self.workspaces[ws].tickets.first())
            .map(|main| main.dir.clone());
        if removed {
            if self.active.as_deref() == Some(ticket.dir.as_path()) {
                self.active = None;
            }
            self.forget_ticket(&ticket.dir, cx);
            for repo in &ticket.repos {
                self.statuses.remove(&repo.dir);
            }
        }
        // The folder, its worktrees or just the config changed: read the workspace again.
        self.reload_workspaces(if removed { main } else { None }, window, cx);
        cx.notify();
    }
}

impl Render for Shell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.active_view() {
            Some(view) => {
                let island = || div().size_full().bg(theme::panel()).rounded(theme::RADIUS_PANEL).overflow_hidden();
                // The panels sit 6 px apart; each half of a gap belongs to a panel so the
                // (invisible) resize handle is in the middle of it.
                let half = theme::GAP / 2.;
                let columns = h_resizable("columns")
                    .with_state(&self.columns)
                    .with_handle_appearance(std::rc::Rc::new(|_, _, _| None))
                    .child(
                        resizable_panel()
                            .visible(!self.state.files_collapsed)
                            .size(px(270.) + half)
                            .size_range(px(180.)..Pixels::MAX)
                            .child(div().size_full().pr(half).child(island().child(view.files.clone()))),
                    )
                    .child(
                        resizable_panel()
                            .size_range(px(320.)..Pixels::MAX)
                            .child(div().size_full().px(half).child(island().child(view.editor.clone()))),
                    )
                    .child(
                        resizable_panel()
                            .visible(!self.state.claude_collapsed)
                            .size(px(380.) + half)
                            .size_range(px(280.)..Pixels::MAX)
                            .child(div().size_full().pl(half).child(island().child(view.claude.clone()))),
                    );
                div().flex_1().min_w_0().h_full().child(columns).into_any_element()
            }
            None => div()
                .flex_1()
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme::RADIUS_PANEL)
                .bg(theme::panel())
                .text_color(theme::muted())
                .child(if !self.loaded {
                    "Loading workspaces…".to_string()
                } else {
                    format!("No workspaces found in {}", self.projects_dir.display())
                })
                .into_any_element(),
        };

        div()
            .id("shell")
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::ground())
            .text_color(theme::text())
            .font_family(cx.theme().font_family.clone())
            .text_size(theme::FONT_SIZE)
            .line_height(px(18.))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" && this.menu.is_some() {
                    this.close_menu(cx);
                    cx.stop_propagation();
                }
            }))
            .child(self.render_title_bar(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .gap(theme::GAP)
                    .px(theme::GAP)
                    .child(self.render_rail(cx))
                    .child(body),
            )
            .child(self.render_status_bar(cx))
    }
}
