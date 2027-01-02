//! The main window: which workspaces exist, which tickets are open, and the layout around the
//! three panels of the active ticket. Everything that touches disk or git runs on the
//! background executor and comes back as plain data.

mod all_workspaces;
mod background_tasks;
mod cards;
mod chats;
mod checks;
mod conflicts;
mod git_menu;
mod limits;
mod log_view;
mod pulls;
mod rail;
mod sessions;
pub(crate) use rail::small_badge;
mod title_bar;
mod vcs;
mod welcome;
pub(crate) mod workspace_tools;

pub(crate) use git_menu::change_word;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use crate::access;
use crate::symbols::Symbol;
use crate::toast::{Countdown as _, LONG, SHORT};
use gpui_kit::component::resizable::{h_resizable, resizable_panel, v_resizable, ResizablePanel, ResizablePanelEvent, ResizableState};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _};
use gpui_kit::*;
use gpui_kit::prelude::FluentBuilder as _;
use tandom_core::api::{self, AppState, ClaudeSettings, RepoKind, RepoStatus, SetupRun, Ticket, UiSettings, Workspace};
use tandom_core::drafts::{self, DraftPrompt, Drafts, SessionDraft};

use crate::theme::px;
use crate::claude_contract::{AgentTask, Capture, ClaudePanelEvent, PanelContext};
use crate::collapse::{PanelSlide, SidePanel};
use crate::colour_picker::ColourPicker;
use crate::claude_panel::{Beside, ClaudePanel};
use crate::diff_view::DiffView;
use crate::editor_pane::{EditorEvent, EditorPane};
use crate::file_tree::RepoRoot;
use crate::files_panel::{FilesEvent, FilesPanel};
use crate::finish_dialog::{FinishDialog, FinishEvent};
use crate::new_ticket_dialog::{NewTicketDialog, NewTicketEvent};
use crate::clone_dialog::{CloneDialog, CloneEvent};
use crate::new_workspace_dialog::{NewWorkspaceDialog, NewWorkspaceEvent};
use crate::settings_dialog::{SettingsDialog, SettingsEvent};
use crate::recent_files::{RecentFilesEvent, RecentFilesPopup};
use crate::search_modal::{SearchModal, SearchModalEvent};
use crate::git_panel::{GitPanel, GitPanelEvent};
use crate::terminal_panel::{TerminalPanel, TerminalPanelEvent};
use crate::theme::{self, WorkspaceAccent};
use crate::ui_state::{self, TicketUi, UiState};

/// How often git state is read again while the window has focus.
const GIT_POLL: Duration = Duration::from_secs(5);
/// After Update or Uninstall was clicked for an agent's CLI: how often it is looked at, and how many
/// times (ten minutes; one that takes longer, or was cancelled, is not waited for).
const CLI_UPDATE_CHECK_EVERY: Duration = Duration::from_secs(5);
const CLI_UPDATE_CHECKS: u32 = 120;
/// The first look for a newer agent CLI. A little after [`crate::updater`]'s own first check,
/// so the two do not ask the network at the same moment.
const CLI_CHECK_AFTER: Duration = Duration::from_secs(45);
/// Between those looks; the same rhythm Tandom uses for itself.
const CLI_CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// Coming back to the window sooner than this after the last time does not read everything again.
const ACTIVATION_REFRESH: Duration = Duration::from_secs(2);

/// The id, with the agent's name, of the notification that its CLI has an update.
struct CliUpdateNote;
/// How long after a change the tab and folder state is written.
const UI_SAVE_DELAY: Duration = Duration::from_millis(600);
/// The least height of the bottom panel when it shows a Git Log.
const GIT_PANEL_HEIGHT: f32 = 420.;

/// A Claude turn that ended, for [`Shell::claude_attention`].
struct ClaudeTurn<'a> {
    dir: &'a Path,
    /// The session's key in the ticket's panel.
    session: u64,
    session_title: &'a str,
    /// The user is looking at the session.
    watched: bool,
}

/// Everything one open ticket keeps in memory, so switching back to it loses nothing.
struct TicketView {
    ticket: Ticket,
    files: Entity<FilesPanel>,
    editor: Entity<EditorPane>,
    claude: Entity<ClaudePanel>,
    /// The terminal tabs of the ticket; their shells run while other tickets are shown.
    terminal: Entity<TerminalPanel>,
    /// The Git Log and Git History tabs of the ticket. Shown in the terminal's place.
    git: Entity<GitPanel>,
    _subscriptions: Vec<Subscription>,
}

/// The badge of a workspace that was just closed: drawn at its old place on the rail while it
/// shrinks away, so the badges below slide up instead of jumping.
struct ClosingBadge {
    /// Unique per close: the animation's id.
    id: usize,
    /// Where it was among the rail's badges.
    rail: usize,
    name: String,
    accent: WorkspaceAccent,
}

/// Which panel the bottom of the window shows: the terminal or the Git panel, never both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum BottomTool {
    #[default]
    Terminal,
    Git,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Menu {
    Tickets,
    /// The workspace switcher's menu: every workspace, searchable, and the workspace actions.
    AllWorkspaces,
    /// The right-click menu of a rail badge.
    RailContext { rail: usize, at: Point<Pixels> },
    /// The background tasks dropdown in the title bar.
    Background,
    /// The Git branches popup under the title bar's branch widget.
    Branches,
    /// The pull requests of the active ticket, under their chip in the title bar.
    Pulls,
    /// The usage limits, under their two circles in the title bar.
    Limits,
}

/// A subagent or background command, for the title bar's background tasks dropdown.
struct BackgroundTask {
    ticket_dir: PathBuf,
    ticket_name: String,
    task: AgentTask,
}

/// Changed files and commits to push of a ticket, over its own checkouts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Summary {
    changed: u32,
    ahead: u32,
}

impl Summary {
    /// The same in full, for the worktree menu.
    fn words(&self) -> String {
        match (self.changed, self.ahead) {
            (0, 0) => "nothing changed".to_string(),
            (0, ahead) => format!("{ahead} to push"),
            (changed, 0) => format!("{changed} changed"),
            (changed, ahead) => format!("{changed} changed, {ahead} to push"),
        }
    }

    /// Empty when there is nothing to commit or push.
    fn label(&self) -> String {
        match (self.changed, self.ahead) {
            (0, 0) => String::new(),
            (0, ahead) => format!("↑{ahead}"),
            (changed, 0) => format!("{changed} changed"),
            (changed, ahead) => format!("{changed} changed ↑{ahead}"),
        }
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

/// Whether HEAD, the branch and what it is compared with are where they were: when not, the
/// commits in a log may differ.
fn same_head(old: &RepoStatus, new: &RepoStatus) -> bool {
    (&old.oid, &old.branch, &old.upstream, old.ahead, old.behind, old.unpushed)
        == (&new.oid, &new.branch, &new.upstream, new.ahead, new.behind, new.unpushed)
}

/// The workspaces of the projects folder, then the folders opened with "Open folder…" that are
/// not one of them (in the order they were opened, so the accents of the others stay put).
/// Folders that are gone are left out (and kept in the state, in case they come back).
fn find_workspaces(projects_dir: &Path, folders: &[PathBuf]) -> Vec<Workspace> {
    let mut workspaces = api::discover_workspaces(projects_dir);
    for dir in folders {
        if workspaces.iter().any(|ws| ws.root == *dir) {
            continue;
        }
        if let Some(ws) = api::load_folder(dir) {
            workspaces.push(ws);
        }
    }
    workspaces
}

/// The readings of the workspaces that are under way. They run at the same time and can end in
/// any order: closing the folder picker activates the window, which reads them without the folder
/// just chosen, next to the reading that has it. Only the one started last counts, and it shows
/// the ticket an earlier one was asked to.
#[derive(Default)]
struct Reloads {
    latest: u64,
    then: Option<PathBuf>,
}

impl Reloads {
    /// Starts a reading that shows `then` when given; returns its number.
    fn start(&mut self, then: Option<PathBuf>) -> u64 {
        self.latest += 1;
        if then.is_some() {
            self.then = then;
        }
        self.latest
    }

    /// Reading `number` ended: the ticket to show, or `None` when a later one was started.
    fn finish(&mut self, number: u64) -> Option<Option<PathBuf>> {
        (number == self.latest).then(|| self.then.take())
    }
}

/// "Quitting stops:" with the first lines of [`Shell::running_work`], and what is kept.
pub fn stops_text(doing: &str, running: &[String]) -> String {
    const SHOWN: usize = 6;
    let mut text = format!("{doing} stops:");
    for line in running.iter().take(SHOWN) {
        text.push_str(&format!("\n•  {line}"));
    }
    if running.len() > SHOWN {
        text.push_str(&format!("\n•  and {} more", running.len() - SHOWN));
    }
    text.push_str("\n\nConversations, unsent text and queued prompts are there again when Tandom starts.");
    text
}

/// The size a zoom asked for a panel, and the size it got once that was laid out.
type ZoomSize = (Pixels, Option<Pixels>);

#[derive(Clone, Copy, PartialEq)]
enum Area {
    Files,
    Editor,
    Claude,
    Bottom,
}

/// The focus of each [`Area`]'s surface, which holds that of what is in it.
struct Areas {
    files: FocusHandle,
    editor: FocusHandle,
    claude: FocusHandle,
    bottom: FocusHandle,
}

impl Areas {
    fn new(cx: &mut App) -> Areas {
        Areas { files: cx.focus_handle(), editor: cx.focus_handle(), claude: cx.focus_handle(), bottom: cx.focus_handle() }
    }

    fn handle(&self, area: Area) -> &FocusHandle {
        match area {
            Area::Files => &self.files,
            Area::Editor => &self.editor,
            Area::Claude => &self.claude,
            Area::Bottom => &self.bottom,
        }
    }
}

pub struct Shell {
    /// The areas F6 walks through; see [`Shell::next_area`].
    areas: Areas,
    /// The last thing told to screen readers (`access::announce`).
    said: SharedString,
    state: AppState,
    /// On while an agent works, when the setting is.
    awake: crate::keep_awake::KeepAwake,
    ui_state: UiState,
    /// Unsent prompts of the last run, of the worktrees not opened yet in this one.
    drafts: Drafts,
    /// Alive while the question of [`Shell::may_close`] is open.
    quit_asked: Option<std::rc::Weak<()>>,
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
    /// Questions without a project, over whatever is shown.
    chats: chats::Chats,
    menu: Option<Menu>,
    /// The menu a click outside just closed, so the click on its own button does not reopen it.
    menu_closed: Option<(Menu, Instant)>,
    /// The colour picker folded out in the right-click menu of a rail badge.
    rail_picker: Option<(Entity<ColourPicker>, Subscription)>,
    /// The background tasks as last drawn in the title bar; see `background_tasks_changed`.
    tasks_drawn: std::cell::RefCell<Vec<background_tasks::Mark>>,
    /// Files and editor | Claude, above the terminal.
    columns: Entity<ResizableState>,
    /// Files | editor, inside the left column.
    work_columns: Entity<ResizableState>,
    /// Files, editor and Claude above, the terminal below at the full width.
    rows: Entity<ResizableState>,
    /// Agentic mode: the editor (a browser tab, a diff under review) | the conversation.
    agentic_columns: Entity<ResizableState>,
    /// For the files, Claude and terminal panels: the size the last zoom asked for and the size
    /// it got, `None` until that is laid out (see `rescale_side_panels`).
    zoom_sizes: std::rc::Rc<std::cell::Cell<[Option<ZoomSize>; 3]>>,
    /// The Files, Claude and terminal panels sliding in and out.
    files_slide: SidePanel,
    claude_slide: SidePanel,
    terminal_slide: SidePanel,
    /// What the bottom panel shows when it is open.
    bottom: BottomTool,
    git_busy: bool,
    git_again: bool,
    /// When coming back to the window last read workspaces, git and files again.
    activation_refresh: Option<Instant>,
    state_save: Option<Task<()>>,
    /// The state changed since the running (or last) write of it began.
    state_unsaved: bool,
    ui_save: Option<Task<()>>,
    dialog_subscription: Option<Subscription>,
    /// Of "Run worktrees side by side", which opens on top of Edit workspace or New worktree.
    isolate_subscription: Option<Subscription>,
    /// A ticket just created and the setup commands to run in its terminal once the reload that
    /// finds it has opened it.
    pending_setup: Option<(PathBuf, Vec<SetupRun>)>,
    /// Which reading of the workspaces counts; see [`Reloads`].
    reloads: Reloads,
    /// A pull request to show once its worktree (folder, repo, number) is there.
    pending_pull: Option<(PathBuf, String, u64)>,
    /// Ticket folders in which Claude finished (or needs the user) and that were not shown since.
    unread: HashSet<PathBuf>,
    /// Worktrees folded shut in agentic mode's list of sessions.
    sessions_folded: HashSet<PathBuf>,
    rail_scroll: ScrollHandle,
    /// The rail position of the badge under the mouse.
    rail_hover: Option<usize>,
    /// The mouse rests on the circles of the usage limits: their card shows.
    limits_hover: bool,
    /// Waits until the mouse has rested there long enough.
    limits_wait: Option<Task<()>>,
    /// Badges of workspaces just closed, shrinking away where they were on the rail.
    rail_closing: Vec<ClosingBadge>,
    /// Counts closes, so that each closing badge plays its own animation.
    rail_closes: usize,
    /// The search box and selection of the workspace switcher's list.
    all_search: Entity<InputState>,
    all_selected: usize,
    all_scroll: UniformListScrollHandle,
    cards: Vec<cards::Card>,
    next_card: u64,
    /// What git is doing right now ("Pushing backend…"); one action at a time.
    git_running: Option<SharedString>,
    /// The open settings dialog, to tell it how many workspaces a new projects folder has.
    settings_dialog: Option<WeakEntity<SettingsDialog>>,
    /// The newest version of each agent's CLI the user was told about, so the check every few
    /// hours does not say the same thing again.
    cli_offered: HashMap<api::Provider, String>,
    /// The notification card the mouse is over: its time stands still.
    hovered_card: Option<u64>,
    /// macOS: a press on the empty part of the title bar that may become a window drag.
    title_drag: bool,
    /// The recording in the title bar: its worktree, its session and how many seconds it says.
    #[cfg(target_os = "macos")]
    talking_shown: Option<(PathBuf, u64, u64)>,
    /// Agentic mode: a file of Claude's Changes card was opened, so the editor shows next to the
    /// conversation while a diff tab is open. Cleared when agentic mode is switched.
    agentic_review: bool,
    /// The git workflow: branches popup and its dialogs (`shell/vcs.rs`).
    vcs: vcs::VcsState,
    /// The pull requests of the branches checked out (`shell/pulls.rs`).
    pulls: pulls::PullsState,
    /// What is installed, for the welcome screen (`shell/welcome.rs`); `None` until checked.
    setup: Option<tandom_core::setup::SetupCheck>,
    /// The "Search files and text" popup while it is open (the dialog keeps it alive); used to
    /// put the cursor back in it when the search shortcut is pressed again.
    search_modal: Option<WeakEntity<SearchModal>>,
    recent_popup: Option<WeakEntity<RecentFilesPopup>>,
    _search_subscription: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
    _poll: Task<()>,
    /// Hands the agents' calls of Tandom's own tools (browser, terminals) to the worktrees
    /// (`app_tools.rs`); `None` when they could not be served.
    _app_tools: Option<Task<()>>,
}

impl Shell {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let all_search = cx.new(|cx| InputState::new(window, cx).placeholder("Search workspaces"));
        let rows = cx.new(|_| ResizableState::default());
        let columns = cx.new(|_| ResizableState::default());
        let work_columns = cx.new(|_| ResizableState::default());
        let agentic_columns = cx.new(|_| ResizableState::default());
        let subscriptions = vec![
            // The sizes of the panels are remembered when the user drags them.
            cx.subscribe(&rows, |this, rows, _: &ResizablePanelEvent, cx| this.terminal_resized(&rows, cx)),
            cx.subscribe(&work_columns, |this, split, _: &ResizablePanelEvent, cx| this.files_resized(&split, cx)),
            cx.subscribe(&columns, |this, split, _: &ResizablePanelEvent, cx| {
                if !this.state.claude_collapsed {
                    this.share_resized(&split, |state| &mut state.claude_share, cx);
                }
            }),
            cx.subscribe(&agentic_columns, |this, split, _: &ResizablePanelEvent, cx| {
                this.share_resized(&split, |state| &mut state.agentic_share, cx);
            }),
            // The circles of the usage limits in the title bar.
            crate::claude_panel::observe_usage(window, cx, |this, window, cx| {
                this.warn_about_limits(window, cx);
                cx.notify();
            }),
            // before the settings are loaded, `main` has set the theme
            cx.observe_window_appearance(window, |this, _, cx| {
                if this.loaded {
                    theme::set_colours(&this.state.ui, cx);
                }
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() {
                    // Autosave on leaving the app, as PhpStorm does.
                    for view in this.views.values() {
                        view.editor.update(cx, |editor, cx| editor.save_all(window, cx));
                    }
                }
                if window.is_window_active() {
                    this.claude_session_seen(window, cx);
                    // The system's own switch may have changed meanwhile.
                    cx.set_reduce_motion(this.state.ui.reduce_motion || crate::access::less_motion());
                    // Back in Tandom: the desktop notification has done its job.
                    crate::notifications::close(cx);
                    crate::updater::window_activated(cx);
                }
                let recent = this.activation_refresh.is_some_and(|at| at.elapsed() < ACTIVATION_REFRESH);
                if window.is_window_active() && this.loaded && !recent {
                    this.activation_refresh = Some(Instant::now());
                    this.reload_workspaces(None, window, cx);
                    this.refresh_git(window, cx);
                    // Git changes (a commit made in a terminal) reach the logs through refresh_git.
                    this.refresh_changed_files(window, cx, &[]);
                    // back from a terminal where the user installed or signed in to something
                    this.check_setup(cx);
                }
            }),
            cx.subscribe_in(&all_search, window, |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.all_selected = 0;
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    let selected = this.all_selected;
                    this.all_workspaces_choose(selected, window, cx);
                }
                _ => {}
            }),
        ];
        // Local history older than a week goes.
        cx.background_spawn(async {
            api::history_prune();
            // turns that were cut off when Tandom quit
            tandom_core::turn_end::settle(None);
            tandom_core::turns::prune(crate::claude_panel::now_unix());
        })
        .detach();
        let poll = cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(GIT_POLL).await;
            let alive = this.update_in(cx, |this, window, cx| {
                if window.is_window_active() && this.loaded {
                    this.refresh_git(window, cx);
                    // A file that already had changes and got more keeps its git status, so the
                    // open files are looked at here too (only their time and length, mostly).
                    if let Some(view) = this.active.as_ref().and_then(|dir| this.views.get(dir)) {
                        view.editor.update(cx, |editor, cx| editor.reload_from_disk(window, cx));
                    }
                    // for the same reason
                    this.recheck_shown(cx);
                }
                // Also for what no panel tells: it was closed, or its last command runs too long.
                this.update_awake(cx);
                // Keeps the background tasks dropdown's elapsed times ticking.
                if !this.background_tasks(cx).is_empty() {
                    cx.notify();
                }
            });
            if alive.is_err() {
                break;
            }
        });
        let app_tools = crate::app_tools::start(window, cx);
        // Every way out (Quit, an update, the Dock, logging out) keeps what was not sent, the open
        // tabs, and what it takes to undo a turn that is cut off.
        cx.on_app_quit(|this, cx| {
            this.save_drafts(cx);
            this.save_tabs(cx);
            crate::page_history::save_now(cx);
            for view in this.views.values() {
                view.claude.update(cx, |claude, _| _ = claude.cut_all_off());
            }
            async {}
        })
        .detach();
        let this = Shell {
            areas: Areas::new(cx),
            said: SharedString::default(),
            state: AppState::default(),
            awake: Default::default(),
            ui_state: UiState::new(),
            drafts: Drafts::new(),
            quit_asked: None,
            chats: chats::Chats::new(cx),
            projects_dir: PathBuf::new(),
            workspaces: Vec::new(),
            loaded: false,
            active: None,
            views: HashMap::new(),
            last_ticket: HashMap::new(),
            statuses: HashMap::new(),
            menu: None,
            menu_closed: None,
            rail_picker: None,
            tasks_drawn: Default::default(),
            columns,
            work_columns,
            agentic_columns,
            rows,
            zoom_sizes: Default::default(),
            files_slide: SidePanel::default(),
            claude_slide: SidePanel::default(),
            terminal_slide: SidePanel::default(),
            bottom: BottomTool::default(),
            git_busy: false,
            git_again: false,
            activation_refresh: None,
            state_save: None,
            state_unsaved: false,
            ui_save: None,
            dialog_subscription: None,
            isolate_subscription: None,
            pending_setup: None,
            reloads: Reloads::default(),
            pending_pull: None,
            unread: HashSet::new(),
            sessions_folded: HashSet::new(),
            rail_scroll: ScrollHandle::new(),
            rail_hover: None,
            limits_hover: false,
            limits_wait: None,
            rail_closing: Vec::new(),
            rail_closes: 0,
            all_search,
            all_selected: 0,
            all_scroll: UniformListScrollHandle::new(),
            cards: Vec::new(),
            next_card: 0,
            git_running: None,
            settings_dialog: None,
            cli_offered: HashMap::new(),
            hovered_card: None,
            title_drag: false,
            #[cfg(target_os = "macos")]
            talking_shown: None,
            agentic_review: false,
            vcs: vcs::VcsState::default(),
            pulls: pulls::PullsState::default(),
            setup: None,
            search_modal: None,
            recent_popup: None,
            _search_subscription: None,
            _subscriptions: subscriptions,
            _poll: poll,
            _app_tools: app_tools,
        };
        this.load(window, cx);
        this.watch_cli_updates(window, cx);
        this
    }

    /// Looks for newer agent CLIs a little after the start and then every few hours, and says so
    /// once per version — the rhythm [`crate::updater`] uses for Tandom itself, under the same
    /// "Check for updates" setting.
    ///
    /// Without this nothing ever looks: the Settings dialog checks when it opens, so a user who
    /// does not go there keeps a CLI that is months old until a model refuses to run on it. The
    /// check is also what keeps [`api::installed_cli_once`] (the version the model picker greys
    /// models out by) from going stale after the CLI was updated.
    ///
    /// A CLI that comes with another app (Codex inside ChatGPT.app) is skipped: it updates with
    /// that app and there is nothing to offer.
    fn watch_cli_updates(&self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(CLI_CHECK_AFTER).await;
            loop {
                // DeepSeek runs in Claude Code, which is in the list itself
                for provider in api::Provider::ALL.into_iter().filter(|p| *p != api::Provider::DeepSeek) {
                    let Ok(enabled) = this.read_with(cx, |this, _| this.state.ui.check_updates) else {
                        return; // the window is gone
                    };
                    if !enabled {
                        continue;
                    }
                    // fresh, not `installed_cli_once`: this is the one call that refreshes it
                    let installed = cx.background_spawn(async move { api::installed_cli(provider) }).await;
                    let Some(version) = installed.version.clone() else {
                        continue;
                    };
                    if matches!(installed.update, api::UpdateWay::WithApp(_)) {
                        continue;
                    }
                    let latest = match cx.background_spawn(async move { api::latest_cli(provider) }).await {
                        Ok(latest) => latest,
                        // offline, or npm did not answer: quietly try again in a few hours
                        Err(error) => {
                            tandom_core::log::warn(&format!("{} update check: {error}", provider.cli_name()));
                            continue;
                        }
                    };
                    if !api::cli_update_available(&version, &latest) {
                        // updated outside Tandom while its notification was still there
                        this.update_in(cx, |_, window, cx| window.remove_notification1::<CliUpdateNote>(provider.name(), cx)).ok();
                        continue;
                    }
                    this.update_in(cx, |this, window, cx| {
                        if this.cli_offered.get(&provider) == Some(&latest) {
                            return;
                        }
                        this.cli_offered.insert(provider, latest.clone());
                        this.offer_cli_update(provider, &installed, &version, &latest, window, cx);
                    })
                    .ok();
                }
                cx.background_executor().timer(CLI_CHECK_EVERY).await;
            }
        })
        .detach();
    }

    /// "Claude Code 2.1.353 is available", until the user answers or closes it, with Update when the way to update this copy is known
    /// (the same button the Settings dialog shows, running the same command in a terminal tab).
    fn offer_cli_update(
        &mut self,
        provider: api::Provider,
        installed: &api::InstalledCli,
        version: &str,
        latest: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = provider.cli_name();
        let title = format!("{name} {latest} is available");
        let note = match &installed.update {
            api::UpdateWay::Command(command) => {
                let shell = cx.entity().downgrade();
                let (command, version) = (command.clone(), version.to_string());
                let id = SharedString::from(format!("cli-update-{}", provider.name().to_ascii_lowercase()));
                Notification::info(format!("You have {version}. The newest models need a recent {name}."))
                    .action(move |_, _, _| {
                        let (shell, command, version) = (shell.clone(), command.clone(), version.clone());
                        Button::new(id.clone()).primary().label("Update").cursor_pointer().on_click(
                            move |_, window, cx| {
                                let (command, version) = (command.clone(), version.clone());
                                shell
                                    .update(cx, |this, cx| this.update_cli(provider, command, version, window, cx))
                                    .ok();
                            },
                        )
                    })
            }
            // installed in a way Tandom has no command for: say so, do not pretend to fix it
            _ => Notification::info(format!("You have {version}. Update it the way you installed it.")),
        };
        window.push_notification(note.title(title).id1::<CliUpdateNote>(provider.name()).stays(), cx);
    }

    /// Reads the saved state and finds the workspaces, then shows the ticket that was active.
    fn load(&self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let (first_start, state, ui_state, drafts, history, projects_dir, workspaces) = cx
                .background_spawn(async move {
                    let first_start = !AppState::file().exists();
                    let state = AppState::load();
                    // TANDOM_PROJECTS_DIR points the app at another projects folder (tests, demos)
                    // without changing the saved one.
                    let projects_dir = std::env::var_os("TANDOM_PROJECTS_DIR")
                        .filter(|dir| !dir.is_empty())
                        .map(PathBuf::from)
                        .unwrap_or_else(|| state.projects_dir.clone());
                    let workspaces = find_workspaces(&projects_dir, &state.folders);
                    (first_start, state, ui_state::load(), drafts::load(), tandom_core::browser_history::load(), projects_dir, workspaces)
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.state = state;
                this.ui_state = ui_state;
                this.drafts = drafts;
                crate::page_history::start(history, cx);
                this.projects_dir = projects_dir;
                this.workspaces = workspaces;
                this.loaded = true;
                this.apply_ui_settings(cx);
                // The rail is as it was left, or (the setting is off) starts with only the workspace
                // shown below. The last ticket per workspace is remembered either way, so opening
                // one goes back to where it was.
                let keep = this.state.ui.keep_workspaces;
                if !keep {
                    this.state.rail.clear();
                }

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
                    .or_else(|| {
                        // Who closed every workspace starts without one.
                        let rail = this.rail_workspaces().first().copied();
                        let ws = this.workspaces.get(rail.or((first_start || !keep).then_some(0))?)?;
                        ws.tickets.first().map(|t| t.dir.clone())
                    });
                match first {
                    Some(dir) => this.activate(dir, window, cx),
                    None => this.update_title(window, cx),
                }
                this.check_setup(cx);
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

    /// Subagents and background commands over every open ticket, oldest first: what runs, ended
    /// a moment ago, or failed and was not looked at yet.
    fn background_tasks(&self, cx: &App) -> Vec<BackgroundTask> {
        let mut tasks: Vec<BackgroundTask> = self
            .views
            .values()
            .flat_map(|view| {
                let ticket_dir = view.ticket.dir.clone();
                let ticket_name = view.ticket.name.clone();
                view.claude.read(cx).agent_tasks().into_iter().map(move |task| BackgroundTask {
                    ticket_dir: ticket_dir.clone(),
                    ticket_name: ticket_name.clone(),
                    task,
                })
            })
            .collect();
        tasks.sort_by_key(|task| task.task.started);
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
        let accent = self.workspace_accent(ws_ix);
        theme::set_active_accent(accent, cx);
        self.ensure_view(&ticket, &ws_root, accent, window, cx);
        self.active = Some(dir.clone());
        self.menu = None;
        self.rail_hover = None;
        self.add_to_rail(&ws_root);
        // Being shown is what clears the "Claude finished" dot (and that of the session tab).
        self.unread.remove(&dir);
        self.claude_session_seen(window, cx);
        self.last_ticket.insert(ws_root, dir.clone());

        // Most recently used last; the active one is the last.
        self.state.open_tabs.retain(|tab| *tab != dir);
        self.state.open_tabs.push(dir.clone());
        self.state.active_tab = Some(self.state.open_tabs.len() - 1);
        self.save_state(cx);

        if let Some(view) = self.views.get(&dir) {
            view.editor.update(cx, |editor, cx| editor.focus_active(window, cx));
            // The panel is open: this ticket gets a shell too.
            if self.state.terminal_open && self.bottom == BottomTool::Terminal {
                view.terminal.update(cx, |terminal, cx| terminal.ensure_tab(cx));
            }
        }
        self.update_title(window, cx);
        self.push_statuses(cx);
        self.refresh_git(window, cx);
        cx.notify();
    }

    /// Creates the panels of a ticket when it has none yet.
    fn ensure_view(&mut self, ticket: &Ticket, ws_root: &Path, accent: WorkspaceAccent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.views.contains_key(&ticket.dir) {
            let view = self.build_view(ticket, ws_root, accent, window, cx);
            self.views.insert(ticket.dir.clone(), view);
        }
    }

    fn build_view(&mut self, ticket: &Ticket, ws_root: &Path, accent: WorkspaceAccent, window: &mut Window, cx: &mut Context<Self>) -> TicketView {
        let roots = Self::repo_roots(ticket);
        let saved = self.ui_state.get(&ticket.dir).cloned().unwrap_or_default();
        let dir = ticket.dir.clone();

        let files = cx.new(|cx| FilesPanel::new(roots.clone(), saved.dirs.clone(), window, cx));
        let editor = cx.new(|_| EditorPane::new(roots.clone()).in_worktree(ws_root, &dir));
        let claude = cx.new(|cx| {
            ClaudePanel::new(
                PanelContext {
                    ticket_name: ticket.name.clone(),
                    ticket_dir: dir.clone(),
                    add_dirs: roots.iter().map(|r| r.dir.clone()).collect(),
                    repo_names: roots.iter().map(|r| r.name.clone()).collect(),
                    accent: accent.color,
                    sessions: self.state.sessions_for(&dir).to_vec(),
                    active_session: self.state.active_session_for(&dir),
                    settings: self.state.claude.clone(),
                    project_instructions: self.state.project_instructions_for(ws_root).to_string(),
                    workspace_key: AppState::key(ws_root),
                    chat: self.is_chats(&dir),
                    projects_dir: self.projects_dir.clone(),
                },
                window,
                cx,
            )
        });
        if let Some(waiting) = self.drafts.remove(&AppState::key(&dir)) {
            claude.update(cx, |claude, cx| claude.restore_drafts(waiting, window, cx));
            // Off the disk too: after a crash a prompt that was sent since must not come back.
            self.write_drafts(&self.drafts);
        }
        let terminal = cx.new(|_| TerminalPanel::new(dir.clone(), roots.clone()));
        let git = cx.new(|_| GitPanel::new());

        let subscriptions = vec![
            cx.subscribe_in(&terminal, window, {
                let dir = dir.clone();
                move |this, _, event: &TerminalPanelEvent, window, cx| match event {
                    TerminalPanelEvent::Hide => {
                        if this.active.as_deref() == Some(dir.as_path()) {
                            this.hide_terminal(window, cx);
                        }
                    }
                    TerminalPanelEvent::OpenLink(url) => this.open_link(&dir, url, window, cx),
                    TerminalPanelEvent::AddToClaude { label, dir: started_in, text, selection } => {
                        let (name, text) = crate::terminal_panel::capture_text(label, started_in, text, *selection);
                        this.add_to_claude(&dir, vec![Capture::Text { name, text }], window, cx);
                    }
                }
            }),
            cx.subscribe_in(&git, window, {
                let dir = dir.clone();
                move |this, _, event: &GitPanelEvent, window, cx| match event {
                    GitPanelEvent::Hide => {
                        if this.active.as_deref() == Some(dir.as_path()) && this.bottom == BottomTool::Git {
                            this.hide_terminal(window, cx);
                        }
                    }
                }
            }),
            cx.subscribe_in(&files, window, {
                let dir = dir.clone();
                move |this, _, event: &FilesEvent, window, cx| this.on_files_event(&dir, event, window, cx)
            }),
            cx.subscribe_in(&editor, window, {
                let dir = dir.clone();
                move |this, _, event: &EditorEvent, window, cx| this.on_editor_event(&dir, event, window, cx)
            }),
            // The list of sessions shows those of every open worktree, also of one that is not
            // on screen (the shown one draws the shell along with itself), and the title bar their
            // background tasks.
            cx.observe(&claude, {
                let dir = dir.clone();
                move |this, _, cx| {
                    this.update_awake(cx);
                    #[cfg(target_os = "macos")]
                    this.talking_changed(cx);
                    let hidden = this.active.as_deref() != Some(dir.as_path());
                    // (the button of Chats shows whether they work)
                    if hidden && (this.is_chats(&dir) || this.state.agentic_mode || this.background_tasks_changed(cx)) {
                        cx.notify();
                    }
                }
            }),
            cx.subscribe_in(&claude, window, {
                let dir = dir.clone();
                move |this, _, event: &ClaudePanelEvent, window, cx| this.on_claude_event(&dir, event, window, cx)
            }),
        ];

        // Tabs from the last run.
        editor.update(cx, |pane, cx| pane.restore(&saved, window, cx));
        TicketView { ticket: ticket.clone(), files, editor, claude, terminal, git, _subscriptions: subscriptions }
    }

    /// Rail and workspace menu: go to the ticket of the workspace in which
    /// Claude finished unseen, else its last ticket, else its main folder.
    fn switch_workspace(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ws) = self.workspaces.get(ix) else {
            return;
        };
        let unread = ws.tickets.iter().map(|t| &t.dir).find(|dir| self.unread.contains(*dir)).cloned();
        let last = self.last_ticket.get(&ws.root).filter(|dir| ws.tickets.iter().any(|t| t.dir == **dir)).cloned();
        let Some(dir) = unread.or(last).or_else(|| ws.tickets.first().map(|t| t.dir.clone())) else {
            return;
        };
        self.activate(dir, window, cx);
    }

    /// Rail > Close: asks first when closing would lose something.
    fn request_close_workspace(&mut self, ws_ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.save_open_files(cx);
        cx.notify();
        let Some(ws) = self.workspaces.get(ws_ix) else {
            return;
        };
        let name = ws.name.clone();
        let views: Vec<&TicketView> = ws.tickets.iter().filter_map(|ticket| self.views.get(&ticket.dir)).collect();
        let mut unsaved: Vec<String> = views
            .iter()
            .flat_map(|view| view.editor.read(cx).unsaved(cx))
            .map(|(path, _)| path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
            .collect();
        unsaved.sort();
        let running = views.iter().filter(|view| view.claude.read(cx).is_running()).count();
        if unsaved.is_empty() && running == 0 {
            self.close_workspace(ws_ix, window, cx);
            return;
        }
        let mut text = String::new();
        if !unsaved.is_empty() {
            text.push_str(&format!(
                "{} file(s) in {name} have changes that are not saved: {}. Closing discards them. ",
                unsaved.len(),
                unsaved.join(", ")
            ));
        }
        if running > 0 {
            text.push_str("Claude is still working there; closing stops it.");
        }
        let view = cx.entity();
        crate::ui::confirm(format!("Close {name}"), text, "close-ws-cancel")
            .action("close-ws-discard", "Discard and close", crate::ui::ButtonKind::Danger, move |window, cx| {
                view.update(cx, |this, cx| this.close_workspace(ws_ix, window, cx));
            })
            .open(window, cx);
    }

    /// Takes a workspace off the rail: its tickets' panels (editor tabs, Claude sessions in
    /// memory) are dropped and their tabs forgotten. Nothing on disk changes, and the remembered
    /// files and conversations come back when it is opened again.
    fn close_workspace(&mut self, ws_ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ws) = self.workspaces.get(ws_ix) else {
            return;
        };
        let root = ws.root.clone();
        let name = ws.name.clone();
        let dirs: Vec<PathBuf> = ws.tickets.iter().map(|t| t.dir.clone()).collect();
        let was_active = self.active.as_ref().is_some_and(|active| dirs.contains(active));
        // Its badge shrinks away in its place while the next workspace takes over.
        let on_rail = self.rail_workspaces().iter().position(|ix| *ix == ws_ix);
        if let Some(rail) = on_rail.filter(|_| !cx.reduce_motion()) {
            let id = self.rail_closes;
            self.rail_closes += 1;
            // Badges closed earlier that sit lower now count from one place higher.
            let rail = rail + self.rail_closing.iter().filter(|closing| closing.rail <= rail).count();
            let accent = self.workspace_accent(ws_ix);
            self.rail_closing.push(ClosingBadge { id, rail, name, accent });
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(rail::CLOSE_BADGE).await;
                this.update(cx, |this, cx| {
                    this.rail_closing.retain(|closing| closing.id != id);
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        for dir in &dirs {
            self.remember_ui(dir, cx);
            self.views.remove(dir);
            self.unread.remove(dir);
        }
        self.rail_hover = None;
        self.state.rail.retain(|r| *r != root);
        self.state.open_tabs.retain(|tab| !dirs.contains(tab));
        self.last_ticket.remove(&root);
        if was_active {
            self.active = None;
            // The next workspace on the rail takes over; without one the window is empty.
            match self.rail_workspaces().first().copied() {
                Some(next) => self.switch_workspace(next, window, cx),
                None => {
                    theme::set_active_accent(WorkspaceAccent::default(), cx);
                    self.state.active_tab = None;
                    self.update_title(window, cx);
                }
            }
        } else {
            let active = self.active.clone();
            self.state.active_tab = active.and_then(|active| self.state.open_tabs.iter().position(|tab| *tab == active));
        }
        self.save_state(cx);
        cx.notify();
    }

    /// Whether the workspace is listed only because it was opened with "Open folder…" and is
    /// closed now: then it can be taken off the list ([`Shell::forget_folder`]).
    fn can_forget_folder(&self, ws: &Workspace) -> bool {
        let found_anyway = !ws.folder && ws.root.parent() == Some(self.projects_dir.as_path());
        self.state.folders.contains(&ws.root) && !found_anyway && !self.state.rail.contains(&ws.root)
    }

    /// Takes a closed folder off the list of workspaces. Nothing on disk changes; "Open folder…"
    /// brings it back.
    fn forget_folder(&mut self, root: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.state.folders.retain(|f| f != root);
        self.save_state(cx);
        self.reload_workspaces(None, window, cx);
    }

    fn update_title(&self, window: &mut Window, _cx: &mut Context<Self>) {
        let title = match (self.active_workspace(), self.active_ticket()) {
            (Some((_, ws)), Some(ticket)) if ws.folder && ticket.is_main => format!("{} — Tandom", ws.name),
            (Some((_, ws)), Some(ticket)) => format!("{} · {} — Tandom", ws.name, ticket.name),
            _ => "Tandom".to_string(),
        };
        window.set_window_title(&title);
    }

    // ----- refreshing ----------------------------------------------------------------------

    /// Looks for workspaces and tickets again (another program may have made or removed some),
    /// then shows `then` when given.
    fn reload_workspaces(&mut self, then: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let projects_dir = self.projects_dir.clone();
        let folders = self.state.folders.clone();
        let number = self.reloads.start(then);
        cx.spawn_in(window, async move |this, cx| {
            let workspaces = cx.background_spawn(async move { find_workspaces(&projects_dir, &folders) }).await;
            this.update_in(cx, |this, window, cx| {
                let Some(then) = this.reloads.finish(number) else {
                    return;
                };
                // Where the user is, in case the ticket on screen turns out to be gone.
                let was_in = this.active_workspace().map(|(_, ws)| ws.root.clone());
                this.workspaces = workspaces;
                if let Some(dialog) = this.settings_dialog.as_ref().and_then(|dialog| dialog.upgrade()) {
                    let (dir, count) = (this.projects_dir.clone(), this.workspaces.len());
                    dialog.update(cx, |dialog, cx| dialog.set_workspace_count(dir, count, cx));
                }
                // Views of tickets that are gone go too (their Claude sessions stop).
                let gone: Vec<PathBuf> = this.views.keys().filter(|dir| this.find_ticket(dir).is_none() && !this.is_chats(dir)).cloned().collect();
                for dir in gone {
                    this.rescue_unsaved(&dir, window, cx);
                    this.forget_ticket(&dir, cx);
                }
                this.sync_view_repos(window, cx);
                let target = then
                    .filter(|dir| this.find_ticket(dir).is_some())
                    .or_else(|| this.active.clone().filter(|dir| this.find_ticket(dir).is_some()));
                match target {
                    Some(dir) if this.active.as_ref() != Some(&dir) => this.activate(dir, window, cx),
                    Some(_) => {}
                    None => {
                        // The ticket on screen is gone, or nothing was open: stay in its
                        // workspace when that still exists, else go to one of the rail. An
                        // empty rail stays empty (the user closed everything).
                        this.active = None;
                        let same = was_in.and_then(|root| this.workspaces.iter().position(|ws| ws.root == root));
                        match same.or_else(|| this.rail_workspaces().first().copied()) {
                            Some(next) => this.switch_workspace(next, window, cx),
                            None => this.update_title(window, cx),
                        }
                    }
                }
                this.run_pending_setup(window, cx);
                this.show_pending_pull(window, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Runs the setup commands of a ticket just created, each in a terminal tab of its repo, once
    /// the ticket has a view. Until then they wait: a reload that started before the ticket
    /// existed can end before New worktree starts the one that finds it.
    fn run_pending_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.pending_setup.as_ref().is_some_and(|(dir, _)| self.views.contains_key(dir)) {
            return;
        }
        let Some((dir, runs)) = self.pending_setup.take() else {
            return;
        };
        for run in runs {
            self.run_in_repo_terminal(&dir, &run.dir, run.repo, run.command, window, cx);
        }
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
                window.push_notification(note.closes_after(LONG), cx);
            })
            .ok();
        })
        .detach();
    }

    /// Drops everything kept for a ticket folder that no longer exists.
    fn forget_ticket(&mut self, dir: &Path, cx: &mut Context<Self>) {
        self.views.remove(dir);
        self.ui_state.remove(dir);
        self.drafts.remove(&AppState::key(dir));
        crate::page_history::change(cx, |pages| {
            pages.forget_worktree(dir);
            true
        });
        self.last_ticket.retain(|_, last| last != dir);
        self.unread.remove(dir);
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
                    let statuses = tandom_core::parallel::map(&dirs, |dir| api::repo_status(dir));
                    statuses.into_iter().zip(dirs).collect::<Vec<_>>()
                })
                .await;
            let read_dirs: Vec<PathBuf> = read.iter().map(|(_, dir)| dir.clone()).collect();
            this.update_in(cx, |this, window, cx| {
                let active_dirs: Vec<PathBuf> =
                    this.active_ticket().map(Self::repo_roots).unwrap_or_default().into_iter().map(|r| r.dir).collect();
                let mut changed = false;
                let mut active_changed = false;
                // Repos of the active ticket whose HEAD, branch or upstream moved: their logs are read again.
                let mut moved: Vec<PathBuf> = Vec::new();
                for (status, dir) in read {
                    if this.statuses.get(&dir) != Some(&status) {
                        // The first reading is not a change on disk.
                        if let Some(old) = this.statuses.get(&dir).filter(|_| active_dirs.contains(&dir)) {
                            active_changed = true;
                            if !same_head(old, &status) {
                                moved.push(dir.clone());
                            }
                        }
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
                    this.refresh_changed_files(window, cx, &moved);
                }
                if changed {
                    cx.notify();
                }
                // Their pull requests, now that the branches are known (not too often).
                this.refresh_pulls(read_dirs, false, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Hands the active ticket's git state to its Files panel (branch names, name colours), and
    /// whether it has git at all to the editor and Claude (a plain folder may not).
    fn push_statuses(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.active_view() else {
            return;
        };
        let statuses: Vec<Option<RepoStatus>> =
            Self::repo_roots(&view.ticket).iter().map(|root| self.statuses.get(&root.dir).cloned()).collect();
        let has_git = self.has_git_repo();
        view.editor.update(cx, |editor, cx| editor.set_has_git(has_git, cx));
        view.claude.update(cx, |claude, cx| claude.set_has_git(has_git, cx));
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
        view.editor.update(cx, |editor, cx| editor.reload_from_disk(window, cx));
        view.editor.update(cx, |editor, cx| editor.refresh_blame(&[], window, cx));
        self.reload_diffs(dir, cx);
        self.reload_git_logs(dir, cx);
    }

    /// The light version of `refresh_files_of` for the active ticket, for when another program may
    /// have changed files (the git poll, back in the window, Claude's edits): folders and tabs are
    /// read again only when something changed (the panels compare), diff tabs only when their file
    /// changed on disk or the HEAD of their repo moved, logs only of the repos in `moved`.
    fn refresh_changed_files(&mut self, window: &mut Window, cx: &mut Context<Self>, moved: &[PathBuf]) {
        let Some(dir) = self.active.clone() else {
            return;
        };
        self.refresh_changed_files_of(&dir, window, cx, moved);
    }

    fn refresh_changed_files_of(&mut self, dir: &Path, window: &mut Window, cx: &mut Context<Self>, moved: &[PathBuf]) {
        let Some(view) = self.views.get(dir) else {
            return;
        };
        view.files.update(cx, |files, cx| files.refresh(cx));
        view.editor.update(cx, |editor, cx| editor.reload_from_disk(window, cx));
        let editor = view.editor.clone();
        let diffs: Vec<Entity<DiffView>> = editor.read(cx).view_keys().iter().filter_map(|key| editor.read(cx).view::<DiffView>(key)).collect();
        for diff in diffs {
            diff.update(cx, |diff, cx| diff.reload_if_stale(moved, cx));
        }
        if !moved.is_empty() {
            editor.update(cx, |editor, cx| editor.refresh_blame(moved, window, cx));
            for log in view.git.read(cx).logs() {
                log.update(cx, |log, cx| {
                    if moved.contains(&log.repo_dir()) {
                        log.reload(cx);
                    }
                });
            }
        }
        self.reload_histories(dir, cx);
    }

    // ----- events from the panels ----------------------------------------------------------

    fn on_files_event(&mut self, dir: &Path, event: &FilesEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            FilesEvent::Open { path, at, focus } => {
                if let Some(view) = self.views.get(dir) {
                    view.editor.update(cx, |editor, cx| editor.open(path.clone(), *at, *focus, window, cx));
                }
            }
            FilesEvent::TreeChanged => self.remember_ui(dir, cx),
            FilesEvent::Moved(moves) => {
                if let Some(view) = self.views.get(dir) {
                    view.editor.update(cx, |editor, cx| editor.files_moved(moves, window, cx));
                }
            }
            FilesEvent::Deleted(paths) => {
                if let Some(view) = self.views.get(dir) {
                    view.editor.update(cx, |editor, cx| editor.files_deleted(paths, window, cx));
                }
            }
            // The Commit view (`shell/vcs.rs`).
            FilesEvent::OpenDiff { repo, file } => self.open_change(repo.clone(), file.clone(), window, cx),
            FilesEvent::Commit(request) => self.commit_from_panel(request.clone(), window, cx),
            FilesEvent::Rollback(files) => self.request_rollback(files.clone(), window, cx),
            FilesEvent::OpenChecks => self.open_checks(window, cx),
            FilesEvent::RefreshGit => self.refresh_git(window, cx),
            FilesEvent::Conflicts(action) => self.conflict_action(action.clone(), window, cx),
            FilesEvent::CommitMessageGenerated(result) => self.commit_message_generated(dir, result.clone(), window, cx),
            FilesEvent::Hide => {
                if !self.state.files_collapsed {
                    self.toggle_files_panel(window, cx);
                }
            }
            FilesEvent::AddToClaude(paths) => {
                if self.state.claude_collapsed {
                    self.toggle_claude_panel(window, cx);
                }
                if let Some(view) = self.views.get(dir) {
                    view.claude.update(cx, |panel, cx| panel.attach_paths(paths.clone(), cx));
                }
            }
            FilesEvent::ShowGitLog(target) => self.open_git_log(target.clone(), window, cx),
            FilesEvent::ShowLocalHistory(path) => self.open_local_history(path.clone(), window, cx),
        }
    }

    fn on_editor_event(&mut self, dir: &Path, event: &EditorEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            EditorEvent::Changed => {
                if let Some(view) = self.views.get(dir) {
                    let active = view.editor.read(cx).active_file();
                    view.files.update(cx, |files, cx| files.set_active_file(active, cx));
                }
                self.remember_ui(dir, cx);
                cx.notify();
            }
            EditorEvent::Saved => {
                self.refresh_git(window, cx);
                self.reload_diffs(dir, cx);
            }
            EditorEvent::ShowHistory(path) => self.open_local_history(path.clone(), window, cx),
            EditorEvent::RunInTerminal { cwd, title, commands } => {
                self.run_in_repo_terminal(dir, cwd, title.clone(), commands.clone(), window, cx)
            }
            EditorEvent::AddToClaude(captures) => self.add_to_claude(dir, captures.clone(), window, cx),
            EditorEvent::ShareVideo(path) => self.share_video(dir, path.clone(), window, cx),
            EditorEvent::Symbol(symbol, to) => self.follow_symbol(symbol, to.clone(), window, cx),
            EditorEvent::ShowCommit { path, hash } => self.show_commit(dir, path, hash.clone(), window, cx),
        }
    }

    fn on_claude_event(&mut self, dir: &Path, event: &ClaudePanelEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_chats(dir) && self.on_chats_event(event, window, cx) {
            return;
        }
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
            ClaudePanelEvent::AlwaysAllow { workspace, rules } => {
                let mut settings = self.state.claude.clone();
                settings.allow(workspace, rules);
                self.set_claude_settings(settings, cx);
            }
            #[cfg(target_os = "macos")]
            ClaudePanelEvent::Microphone(name) => {
                let mut settings = self.state.claude.clone();
                settings.dictation.microphone = name.clone();
                self.set_claude_settings(settings, cx);
            }
            #[cfg(target_os = "macos")]
            ClaudePanelEvent::DictationSettings => {
                self.open_settings(window, cx);
                if let Some(dialog) = self.settings_dialog.as_ref().and_then(WeakEntity::upgrade) {
                    dialog.update(cx, |dialog, cx| dialog.show_dictation(cx));
                }
            }
            ClaudePanelEvent::FilesTouched => {
                // A commit Claude made reaches the logs through refresh_git.
                self.refresh_changed_files_of(dir, window, cx, &[]);
                if self.active.as_deref() == Some(dir) {
                    self.refresh_git(window, cx);
                }
            }
            ClaudePanelEvent::TurnFinished {
                session,
                session_title,
                provider,
                ok,
                stopped,
                seconds,
                attention,
                tasks_running,
            } => {
                let watched = self.session_watched(dir, *session, window, cx);
                // Subagents or background commands run on and Claude carries on when they end, or
                // the next queued prompt goes out:
                // the sound and the notification wait for the whole session to be done.
                if *tasks_running && *ok && attention.is_none() {
                    if watched {
                        if let Some(view) = self.views.get(dir) {
                            view.claude.update(cx, |panel, cx| panel.mark_seen(cx));
                        }
                    }
                    return;
                }
                let took = Duration::from_secs(*seconds);
                if let Some(sound) = crate::claude_panel::sound_for_turn(&self.state.claude, took, attention.is_some(), *stopped, watched) {
                    api::play_sound(sound, self.state.claude.sound_name(sound));
                }
                if watched {
                    // In view: the tab needs no dot either.
                    if let Some(view) = self.views.get(dir) {
                        view.claude.update(cx, |panel, cx| panel.mark_seen(cx));
                    }
                }
                let turn = ClaudeTurn {
                    dir,
                    session: *session,
                    session_title,
                    watched,
                };
                let name = provider.name();
                self.said = match (attention, ok, stopped) {
                    (Some(reason), _, _) => format!("{name} needs you in {session_title}. {reason}"),
                    (None, _, true) => format!("{name} stopped in {session_title}"),
                    (None, true, _) => format!("{name} finished {session_title}"),
                    (None, false, _) => format!("{name} stopped with an error in {session_title}"),
                }
                .into();
                cx.notify();
                if let Some(reason) = attention {
                    self.claude_attention(
                        turn,
                        &format!("{name} needs you"),
                        Some(reason),
                        true,
                        window,
                        cx,
                    );
                } else if !*stopped {
                    // (the user pressed Stop: nothing to tell)
                    let title = if *ok {
                        format!("{name} finished")
                    } else {
                        format!("{name} stopped with an error")
                    };
                    self.claude_attention(turn, &title, None, !*ok, window, cx);
                }
            }
            ClaudePanelEvent::NeedsPermission { session, session_title, provider, summary: reason }
            | ClaudePanelEvent::AsksQuestion { session, session_title, provider, question: reason } => {
                self.said = format!("{} asks in {session_title}: {reason}", provider.name()).into();
                cx.notify();
                let watched = self.session_watched(dir, *session, window, cx);
                // The prompt is in front of a user looking at the session: no sound, card or
                // notification. Otherwise the attention sound, as a turn that needs the user.
                if !watched {
                    if let Some(sound) =
                        crate::claude_panel::sound_for_turn(&self.state.claude, Duration::ZERO, true, false, false)
                    {
                        api::play_sound(sound, self.state.claude.sound_name(sound));
                    }
                }
                let turn = ClaudeTurn { dir, session: *session, session_title, watched };
                let name = provider.name();
                let title = match event {
                    ClaudePanelEvent::AsksQuestion { .. } => format!("{name} has a question"),
                    _ => format!("{name} needs your permission"),
                };
                self.claude_attention(turn, &title, Some(reason), true, window, cx);
            }
            // macOS shows web pages in a browser tab of the ticket; elsewhere the system
            // browser opens them.
            ClaudePanelEvent::OpenServer(url) => {
                #[cfg(target_os = "macos")]
                if let Some(view) = self.views.get(dir) {
                    view.editor.update(cx, |editor, cx| editor.open_server(url.clone(), window, cx));
                }
                #[cfg(not(target_os = "macos"))]
                cx.open_url(url);
            }
            ClaudePanelEvent::OpenLink(url) => self.open_link(dir, url, window, cx),
            ClaudePanelEvent::Hide => {
                if !self.state.claude_collapsed {
                    self.toggle_claude_panel(window, cx);
                }
            }
            // (only Chats has a button for it: `on_chats_event`)
            ClaudePanelEvent::Enlarge => {}
            ClaudePanelEvent::ShowChange(path) => self.show_claude_change(dir, path, window, cx),
            ClaudePanelEvent::SaveFiles => self.save_open_files(cx),
            ClaudePanelEvent::ShowCommit => {
                if self.active.as_deref() != Some(dir) {
                    return;
                }
                self.show_commit_view(window, cx);
            }
            ClaudePanelEvent::OpenFile { path, line } => self.open_claude_file(dir, path, *line, window, cx),
            ClaudePanelEvent::RunInTerminal { title, command } => {
                self.run_in_terminal(dir, dir, title.clone(), command.clone(), window, cx);
                self.check_agents_after_setup(dir, cx);
            }
        }
    }

    /// A file name clicked in the Claude panel of ticket `dir`: open it in an editor tab. Agentic
    /// mode has no editor, so it switches back to the normal layout first.
    fn open_claude_file(&mut self, dir: &Path, path: &Path, line: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if self.active.as_deref() != Some(dir) {
            return;
        }
        if !path.is_file() {
            let text = format!("{} no longer exists.", path.display());
            self.push_card(Some(dir), "Open file", &text, cards::Tone::Info, None, cx);
            return;
        }
        self.leave_agentic_mode(window, cx);
        if let Some(view) = self.views.get(dir) {
            let at = line.map(|line| (line, 1));
            view.editor.update(cx, |editor, cx| editor.open(path.to_path_buf(), at, true, window, cx));
        }
        cx.notify();
    }

    /// The editor and terminal of the open worktree that `dir` (where an agent runs) is in, for
    /// the agents' own tools (`app_tools.rs`).
    pub(crate) fn tool_views(&self, dir: &Path) -> Option<(Entity<EditorPane>, Entity<TerminalPanel>)> {
        crate::app_tools::pick_view(self.views.iter(), dir).map(|view| (view.editor.clone(), view.terminal.clone()))
    }

    /// An agent shows the user `path` (`editor_open`): a tab in the editor of the worktree `dir` is
    /// in, without the keyboard focus. Says what the user may have to do to see it.
    pub(crate) fn show_file_for_agent(&mut self, dir: &Path, path: &Path, line: Option<usize>, window: &mut Window, cx: &mut Context<Self>) -> Option<&'static str> {
        let (editor, _) = self.tool_views(dir)?;
        editor.update(cx, |editor, cx| editor.open(path.to_path_buf(), line.map(|line| (line, 1)), false, window, cx));
        cx.notify();
        Some(if !self.active.as_deref().is_some_and(|active| crate::app_tools::owns(active, dir)) {
            " The user has another worktree on screen now; it is there when they come back to this one."
        } else if self.state.agentic_mode {
            " The user is in agentic mode, which has no editor; they see it when they leave that mode."
        } else {
            ""
        })
    }

    /// The file explorer of the open worktree that `dir` is in, for the agents' own tools.
    pub(crate) fn files_for_agent(&self, dir: &Path) -> Option<Entity<FilesPanel>> {
        crate::app_tools::pick_view(self.views.iter(), dir).map(|view| view.files.clone())
    }

    /// An agent shows the user `path` in the file explorer (`files_reveal`), which opens when it
    /// was hidden. Says what the user may have to do to see it.
    pub(crate) fn reveal_for_agent(&mut self, dir: &Path, path: &Path, is_dir: bool, cx: &mut Context<Self>) -> Option<&'static str> {
        let files = self.files_for_agent(dir)?;
        files.update(cx, |files, cx| files.reveal_for_agent(path, is_dir, cx));
        let shown = self.active.as_deref().is_some_and(|active| crate::app_tools::owns(active, dir));
        if shown && self.state.files_collapsed {
            self.state.files_collapsed = false;
            self.save_state(cx);
        }
        cx.notify();
        Some(if !shown {
            " The user has another worktree on screen now; it is there when they come back to this one."
        } else if self.state.agentic_mode {
            " The user is in agentic mode, which has no file explorer; they see it when they leave that mode."
        } else {
            ""
        })
    }

    /// "Add to Claude" in the terminal or a browser tab: what it captured goes into the Claude
    /// input of the ticket (the panel opens when it was hidden); nothing is sent.
    fn add_to_claude(&mut self, dir: &Path, captures: Vec<Capture>, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.claude_collapsed {
            self.toggle_claude_panel(window, cx);
        }
        if let Some(view) = self.views.get(dir) {
            view.claude.update(cx, |panel, cx| panel.attach_captures(captures, window, cx));
        }
    }

    /// A web address clicked in the Claude panel or a terminal of ticket `dir`: a browser tab of
    /// the ticket shows it, or the system browser when the setting says so (and always off macOS).
    fn open_link(&mut self, dir: &Path, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        if crate::ui::links_in_app_browser(cx) {
            if let Some(view) = self.views.get(dir) {
                view.editor.update(cx, |editor, cx| editor.new_browser_tab(Some(url.to_string()), window, cx));
            }
            return;
        }
        let _ = (dir, window);
        cx.open_url(url);
    }

    /// The Claude session is in front of the user: the window is active, its ticket is shown
    /// with the Claude panel open, and its tab is the one shown.
    fn session_watched(&self, dir: &Path, session: u64, window: &Window, cx: &App) -> bool {
        // (open, Chats covers the conversation of the worktree)
        let shown = if self.chats.open { self.is_chats(dir) } else { self.active.as_deref() == Some(dir) && !self.claude_hidden() };
        window.is_window_active()
            && shown
            && self.views.get(dir).is_some_and(|view| view.claude.read(cx).active_session_key() == Some(session))
    }

    /// The shown Claude session came into view (ticket shown, panel opened, window activated):
    /// its tab loses its dot.
    fn claude_session_seen(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !window.is_window_active() || (self.claude_hidden() && !self.chats.open) {
            return;
        }
        let shown = if self.chats.open { self.views.get(&self.chats.dir) } else { self.active_view() };
        if let Some(view) = shown {
            view.claude.update(cx, |panel, cx| panel.mark_seen(cx));
        }
    }

    /// A notification about a Claude session was clicked: show its ticket with the Claude panel
    /// open, and the session's tab.
    pub fn show_claude_session(&mut self, dir: &Path, session: u64, window: &mut Window, cx: &mut Context<Self>) {
        window.activate_window();
        if self.is_chats(dir) {
            self.open_chats(false, window, cx);
            if let Some(view) = self.views.get(dir) {
                view.claude.update(cx, |panel, cx| panel.show_session(session, window, cx));
            }
            return;
        }
        if self.find_ticket(dir).is_none() {
            return;
        }
        self.close_chats(window, cx);
        if self.active.as_deref() != Some(dir) {
            self.activate(dir.to_path_buf(), window, cx);
        }
        if self.state.claude_collapsed {
            self.toggle_claude_panel(window, cx);
        }
        if let Some(view) = self.views.get(dir) {
            view.claude.update(cx, |panel, cx| panel.show_session(session, window, cx));
        }
        self.claude_session_seen(window, cx);
        cx.notify();
    }

    /// Claude finished or is stuck in a session. When the user is not looking at that session:
    /// a card (when the window is active), the dot on the workspace badge (another ticket), and
    /// Tandom's desktop notification at the top right of the screen (when the window is not
    /// active). Clicking the card or the notification shows the session.
    fn claude_attention(
        &mut self,
        turn: ClaudeTurn,
        title: &str,
        reason: Option<&str>,
        sticky: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ClaudeTurn { dir, session, session_title, watched } = turn;
        if watched {
            return;
        }
        let mut parts = match self.find_ticket(dir) {
            Some((ws_ix, ticket)) => vec![self.workspaces[ws_ix].name.clone(), ticket.name.clone()],
            None if self.is_chats(dir) => vec!["Chats".to_string()],
            None => return,
        };
        if !session_title.trim().is_empty() {
            parts.push(session_title.trim().to_string());
        }
        let mut body = parts.join(" · ");
        if let Some(reason) = reason.map(str::trim).filter(|r| !r.is_empty()) {
            body = format!("{body}: {reason}");
        }
        if self.active.as_deref() != Some(dir) {
            self.unread.insert(dir.to_path_buf());
        }
        let in_front = window.is_window_active();
        if self.state.ui.notify_in_app && in_front {
            let action = Some(cards::CardAction::Session(session));
            if sticky {
                self.push_sticky_card(Some(dir), title.to_string(), &body, action, cx);
            } else {
                self.push_card(Some(dir), title.to_string(), &body, cards::Tone::Info, action, cx);
            }
        }
        // The desktop notification while Tandom is in the background (or when cards are off).
        if self.state.ui.notify_native && (!in_front || !self.state.ui.notify_in_app) {
            let notice = crate::notifications::Notice {
                badge: self.badge_for(dir),
                title: title.to_string().into(),
                body: body.into(),
                target: crate::notifications::Target { dir: dir.to_path_buf(), place: crate::notifications::Place::Session(session) },
                sticky,
            };
            let display = window.display(cx).map(|display| display.id());
            crate::notifications::show(notice, display, cx);
        }
        cx.notify();
    }

    /// Test hook: feeds the events listed in the file named by `WS_DEBUG_INJECT` to the shell as
    /// if a Claude panel had sent them. One event per line, tab separated:
    /// `finished<TAB>ticket folder<TAB>session title<TAB>ok|error|stopped` or
    /// `attention<TAB>ticket folder<TAB>session title<TAB>reason`. Bound to a key in `main.rs`
    /// only when that variable is set.
    pub fn debug_inject(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = std::env::var_os("WS_DEBUG_INJECT").map(PathBuf::from) else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let text = cx.background_spawn(async move { std::fs::read_to_string(file).unwrap_or_default() }).await;
            this.update_in(cx, |this, window, cx| {
                for line in text.lines() {
                    let fields: Vec<&str> = line.split('\t').collect();
                    // `a11y<TAB>file`: writes what a screen reader finds in the window to that file.
                    #[cfg(all(target_os = "macos", debug_assertions))]
                    if let ["a11y", file] = fields.as_slice() {
                        let (top, file) = (crate::web_access::wake(window), PathBuf::from(file));
                        window.refresh();
                        cx.spawn_in(window, async move |_, cx| {
                            cx.background_executor().timer(Duration::from_millis(700)).await;
                            cx.update(|window, _| {
                                let tree = window.debug_a11y_tree_json().unwrap_or_default();
                                std::fs::write(&file, format!("{top}\n{tree}")).ok();
                            })
                            .ok();
                        })
                        .detach();
                        continue;
                    }
                    // The session shown in that ticket's panel, if it is open (else 0).
                    let dir = Path::new(fields.get(1).copied().unwrap_or_default());
                    let session = this.views.get(dir).and_then(|view| view.claude.read(cx).active_session_key()).unwrap_or(0);
                    let event = match fields.as_slice() {
                        ["finished", _, title, outcome] => ClaudePanelEvent::TurnFinished {
                            session,
                            session_title: title.to_string(),
                            provider: Default::default(),
                            ok: *outcome == "ok",
                            stopped: *outcome == "stopped",
                            seconds: 1,
                            attention: None,
                            tasks_running: false,
                        },
                        ["attention", _, title, reason] => ClaudePanelEvent::TurnFinished {
                            session,
                            session_title: title.to_string(),
                            provider: Default::default(),
                            ok: true,
                            stopped: false,
                            seconds: 1,
                            attention: Some(reason.to_string()),
                            tasks_running: false,
                        },
                        _ => continue,
                    };
                    this.on_claude_event(Path::new(fields[1]), &event, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    // ----- settings ------------------------------------------------------------------------

    /// Pushes the saved settings into the running app: theme, zoom, editor font size, reduced motion,
    /// where links open and the keyboard shortcuts.
    fn apply_ui_settings(&mut self, cx: &mut Context<Self>) {
        theme::set_colours(&self.state.ui, cx);
        theme::set_ui_zoom(self.state.ui.zoom(), self.state.ui.font_size(), cx);
        cx.set_reduce_motion(self.state.ui.reduce_motion || crate::access::less_motion());
        crate::ui::set_links_in_app_browser(self.state.ui.links_in_app_browser, cx);
        crate::updater::set_enabled(self.state.ui.check_updates, cx);
        tandom_core::links::set_enabled(self.state.ui.site_links);
        tandom_core::app_tools::set_records(self.state.ui.pull_videos);
        crate::keys::set(&self.state.ui.keys, cx);
        self.update_awake(cx);
    }

    /// Keeps the Mac awake while an agent works in one of the open worktrees.
    fn update_awake(&mut self, cx: &App) {
        let on = self.state.ui.keep_awake && self.views.values().any(|view| view.claude.read(cx).needs_awake());
        self.awake.set(on);
    }

    /// Run worktrees side by side: the ports and databases new worktrees of `ws` get for themselves.
    /// Opens on top of the dialog it was asked from (Edit workspace, New worktree), which keeps what
    /// is typed in it; `saved` tells that dialog to read again.
    fn open_isolate(&mut self, ws: Workspace, saved: impl Fn(&mut App) + 'static, window: &mut Window, cx: &mut Context<Self>) {
        let title = format!("Run worktrees of {} side by side", ws.name);
        let dialog = cx.new(|cx| crate::isolate_dialog::IsolateDialog::new(ws, window, cx));
        self.isolate_subscription = Some(cx.subscribe(&dialog, move |_, _, event: &crate::isolate_dialog::IsolateEvent, cx| {
            let crate::isolate_dialog::IsolateEvent::Saved = event;
            saved(cx);
        }));
        window.open_dialog(cx, move |d, _, _| {
            crate::ui::dialog(d)
                .title(SharedString::from(title.clone()))
                .w(px(720.))
                .overlay_closable(false)
                // Enter is handled by the fields; the library would close the dialog on it.
                .on_ok(|_, _, _| false)
                .child(dialog.clone())
        });
        cx.notify();
    }

    pub fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // before the saved settings are read it would hold the defaults, and a change there save those
        if !self.loaded {
            return;
        }
        self.menu = None;
        let (settings, claude) = (self.state.ui.clone(), self.state.claude.clone());
        let (dir, count) = (self.projects_dir.clone(), self.workspaces.len());
        let workspace = self.active_workspace().map(|(_, ws)| {
            (ws.root.clone(), ws.name.clone(), self.state.project_instructions_for(&ws.root).to_string())
        });
        let dialog = cx.new(|cx| SettingsDialog::new(settings, claude, dir, count, workspace, window, cx));
        // what Edit workspace can change: not a plain folder that is no checkout
        let open = self.active_workspace().filter(|(_, ws)| !ws.folder || ws.has_tickets()).map(|(_, ws)| crate::settings_dialog::OpenWorkspace {
            name: ws.name.clone(),
            folder: ws.folder,
            repos: ws.tickets.iter().find(|t| t.is_main).map(|t| t.repos.iter().map(|r| r.name.clone()).collect()).unwrap_or_default(),
            issue_url: ws.issue_url.clone(),
            colour: theme::active_accent(cx),
        });
        dialog.update(cx, |dialog, cx| dialog.set_open_workspace(open, cx));
        self.settings_dialog = Some(dialog.downgrade());
        self.dialog_subscription = Some(cx.subscribe_in(&dialog, window, |this, _, event: &SettingsEvent, window, cx| match event {
            SettingsEvent::Ui(settings) => this.set_ui_settings(settings.clone(), window, cx),
            SettingsEvent::ProjectsDir(dir) => this.set_projects_dir(dir.clone(), window, cx),
            SettingsEvent::Claude(settings) => this.set_claude_settings((**settings).clone(), cx),
            SettingsEvent::ProjectInstructions { root, text } => this.set_project_instructions(root.clone(), text.clone(), cx),
            SettingsEvent::UpdateCli { provider, command, version } => this.update_cli(*provider, command.clone(), version.clone(), window, cx),
            SettingsEvent::UninstallCli { provider, command, program } => this.confirm_uninstall_cli(*provider, command.clone(), program.clone(), window, cx),
            SettingsEvent::WorkspaceColour(name) => {
                if let Some((ws_ix, _)) = this.active_workspace() {
                    this.set_workspace_colour(ws_ix, name, cx);
                }
            }
            SettingsEvent::GitAccounts => this.git_account_changed(cx),
            SettingsEvent::WorkspaceJira(site) => {
                let url = tandom_core::jira::issue_url(site);
                let Some(ws_ix) = this.active_workspace().map(|(ix, _)| ix) else {
                    return;
                };
                match api::set_issue_url(&this.workspaces[ws_ix].root, &url) {
                    Ok(()) => this.workspaces[ws_ix].issue_url = Some(url),
                    Err(error) => window.push_notification(Notification::error(error).closes_after(LONG), cx),
                }
                cx.notify();
            }
            SettingsEvent::EditWorkspace => {
                window.close_dialog(cx);
                // after this event: opening it replaces the subscription that delivers it
                cx.defer_in(window, |this, window, cx| {
                    if let Some((ws_ix, _)) = this.active_workspace() {
                        this.open_edit_workspace(ws_ix, window, cx);
                    }
                });
            }
        }));
        // `on_ok` false: Enter in the folder field applies the folder, it does not close the dialog.
        // No padding, title or close button: the dialog draws its own tree, page and footer.
        window.open_dialog(cx, move |d, _, _| {
            d.w(crate::settings_dialog::dialog_width()).p_0().close_button(false).centered().on_ok(|_, _, _| false).child(dialog.clone())
        });
        cx.notify();
    }

    /// Zoom In (`Some(true)`), Zoom Out (`Some(false)`) or Actual Size (`None`) of the whole
    /// interface: the View menu and Cmd+= / Cmd+- / Cmd+0. The Settings dialog, if open, follows.
    pub fn zoom_ui(&mut self, step: Option<bool>, window: &mut Window, cx: &mut Context<Self>) {
        let mut settings = self.state.ui.clone();
        settings.ui_zoom = step.map_or(UiSettings::DEFAULT_ZOOM, |up| settings.zoom_step(up));
        if let Some(dialog) = self.settings_dialog.as_ref().and_then(WeakEntity::upgrade) {
            dialog.update(cx, |dialog, cx| dialog.set_zoom(settings.ui_zoom, cx));
        }
        self.set_ui_settings(settings, window, cx);
    }

    fn set_ui_settings(&mut self, settings: UiSettings, window: &Window, cx: &mut Context<Self>) {
        if self.state.ui == settings {
            return;
        }
        // The default only takes hold when it is itself what changed: it is a starting point, not
        // a leash, so the title bar's own toggle keeps full say over `agentic_mode` otherwise.
        if settings.default_agentic_mode != self.state.ui.default_agentic_mode {
            self.state.agentic_mode = settings.default_agentic_mode;
            self.claude_session_seen(window, cx);
        }
        let zoom_ratio = settings.zoom() / self.state.ui.zoom();
        let links_changed = settings.site_links != self.state.ui.site_links;
        self.state.ui = settings;
        self.apply_ui_settings(cx);
        if links_changed {
            let workspaces = self.workspaces.clone();
            cx.background_spawn(async move { api::apply_links(&workspaces) }).detach();
        }
        if zoom_ratio != 1. {
            self.rescale_side_panels(zoom_ratio, window, cx);
        }
        self.save_state(cx);
        cx.notify();
    }

    /// Claude settings changed in the Settings dialog: saved, and passed to every open panel.
    fn set_claude_settings(&mut self, settings: ClaudeSettings, cx: &mut Context<Self>) {
        if self.state.claude == settings {
            return;
        }
        self.state.claude = settings.clone();
        self.save_state(cx);
        for view in self.views.values() {
            view.claude.update(cx, |panel, cx| panel.set_settings(settings.clone(), cx));
        }
    }

    /// Update was clicked for an agent's CLI in the Settings dialog. The update is the CLI's own
    /// (or its package manager's) and may ask or fail, so it runs in a terminal tab of the open
    /// ticket, without the dialog over it; with no ticket open the command goes to the clipboard.
    /// Then the CLI is asked its version now and then: once that is another than `version`, the
    /// sessions that still run the old program start the new one with their next prompt.
    fn update_cli(&mut self, provider: api::Provider, command: String, version: String, window: &mut Window, cx: &mut Context<Self>) {
        let name = provider.cli_name();
        window.remove_notification1::<CliUpdateNote>(provider.name(), cx);
        self.run_cli_command(format!("Update {name}"), command, window, cx);
        cx.spawn_in(window, async move |this, cx| {
            for _ in 0..CLI_UPDATE_CHECKS {
                cx.background_executor().timer(CLI_UPDATE_CHECK_EVERY).await;
                let now = cx.background_spawn(async move { api::installed_cli(provider).version }).await;
                let Some(now) = now.filter(|now| *now != version) else {
                    continue;
                };
                this.update_in(cx, |this, window, cx| {
                    let mut running = false;
                    for view in this.views.values() {
                        running |= view.claude.update(cx, |panel, cx| panel.cli_updated(provider, cx));
                    }
                    let note = if running {
                        format!("{name} is now {now}. Open sessions use it from their next prompt.")
                    } else {
                        format!("{name} is now {now}.")
                    };
                    window.push_notification(Notification::success(note).closes_after(SHORT), cx);
                })
                .ok();
                return;
            }
        })
        .detach();
    }

    /// Closes the Settings dialog and runs `command` in a terminal tab of the open ticket, which it
    /// returns; with no ticket open the command goes to the clipboard.
    fn run_cli_command(&mut self, title: String, command: String, window: &mut Window, cx: &mut Context<Self>) -> Option<PathBuf> {
        window.close_dialog(cx);
        let dir = self.active.clone().filter(|dir| self.views.contains_key(dir));
        match &dir {
            Some(dir) => self.run_in_terminal(dir, dir, title, command, window, cx),
            None => {
                cx.write_to_clipboard(ClipboardItem::new_string(command.clone()));
                let note = format!("No worktree is open to run it in. \"{command}\" is on the clipboard: paste it into a terminal.");
                window.push_notification(Notification::info(note).closes_after(LONG), cx);
            }
        }
        dir
    }

    /// Uninstall was clicked for an agent's CLI in the Settings dialog: asks first, over it.
    fn confirm_uninstall_cli(&mut self, provider: api::Provider, command: String, program: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let name = provider.cli_name();
        let mut text = format!("Open sessions with {name} can not go on without it. Its settings, sign-in and past sessions stay on this computer.");
        if provider == api::Provider::Claude {
            text.push_str(" DeepSeek runs in Claude Code, so it stops working too.");
        }
        let starts = self.state.claude.provider;
        if starts == provider || (provider == api::Provider::Claude && starts.runs_claude_code()) {
            text.push_str(&format!(" New sessions start with {}: choose another agent for them in Settings.", starts.cli_name()));
        }
        text.push_str(&format!("\n\nRuns in a terminal tab: {command}"));
        let view = cx.entity();
        crate::ui::confirm(format!("Uninstall {name}?"), text, "uninstall-cli-cancel")
            .action("uninstall-cli-confirm", "Uninstall", crate::ui::ButtonKind::Danger, move |window, cx| {
                view.update(cx, |this, cx| this.uninstall_cli(provider, command.clone(), program.clone(), window, cx));
            })
            .open(window, cx);
    }

    /// Removes an agent's CLI like [`Self::update_cli`] updates it: in a terminal tab. Says so once
    /// `program` is gone; when that fails, the terminal shows why.
    fn uninstall_cli(&mut self, provider: api::Provider, command: String, program: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let name = provider.cli_name();
        if let Some(dir) = self.run_cli_command(format!("Uninstall {name}"), command, window, cx) {
            self.check_agents_after_setup(&dir, cx);
        }
        cx.spawn_in(window, async move |this, cx| {
            for _ in 0..CLI_UPDATE_CHECKS {
                cx.background_executor().timer(CLI_UPDATE_CHECK_EVERY).await;
                let program = program.clone();
                // looked up again when it is gone: that is also what the model picker goes by
                let Some(left) = cx.background_spawn(async move { (!program.exists()).then(|| api::installed_cli(provider).program) }).await else {
                    continue;
                };
                let note = match left {
                    Some(other) => format!("That copy of {name} is uninstalled. There is another one, which is used now: {}", other.display()),
                    None => format!("{name} is uninstalled."),
                };
                this.update_in(cx, |_, window, cx| window.push_notification(Notification::success(note).closes_after(LONG), cx)).ok();
                return;
            }
        })
        .detach();
    }

    /// The colour of a workspace: the one picked in Settings or from its badge, else that of its place in the list.
    fn workspace_accent(&self, ws_ix: usize) -> WorkspaceAccent {
        let picked = self.workspaces.get(ws_ix).and_then(|ws| self.state.workspace_colour_for(&ws.root)).and_then(WorkspaceAccent::named);
        picked.unwrap_or_else(|| WorkspaceAccent::for_index(ws_ix))
    }

    /// Another colour for a workspace, picked in Settings or from its badge's right-click menu
    /// (`name` as in [`WorkspaceAccent::named`]): saved, and shown everywhere at once.
    fn set_workspace_colour(&mut self, ws_ix: usize, name: &str, cx: &mut Context<Self>) {
        let is_active = self.active_workspace().is_some_and(|(ix, _)| ix == ws_ix);
        let Some((accent, ws)) = WorkspaceAccent::named(name).zip(self.workspaces.get(ws_ix)) else {
            return;
        };
        let key = tandom_core::api::AppState::key(&ws.root);
        let dirs: Vec<PathBuf> = ws.tickets.iter().map(|ticket| ticket.dir.clone()).collect();
        self.state.workspace_colours.insert(key, name.to_string());
        self.save_state(cx);
        for view in dirs.iter().filter_map(|dir| self.views.get(dir)) {
            view.claude.update(cx, |panel, cx| panel.set_accent(accent.color, cx));
        }
        if is_active {
            theme::set_active_accent(accent, cx);
        }
        cx.refresh_windows();
    }

    /// A workspace's instructions changed in the Settings dialog: saved (keyed by
    /// [`tandom_core::api::AppState::key`] of `root`, empty means "none"), and passed to every open
    /// panel of that workspace's tickets.
    fn set_project_instructions(&mut self, root: PathBuf, text: String, cx: &mut Context<Self>) {
        let key = tandom_core::api::AppState::key(&root);
        let text = text.trim().to_string();
        let changed = if text.is_empty() {
            self.state.project_instructions.remove(&key).is_some()
        } else {
            self.state.project_instructions.insert(key, text.clone()) != Some(text.clone())
        };
        if !changed {
            return;
        }
        self.save_state(cx);
        if let Some(ws) = self.workspaces.iter().find(|ws| ws.root == root) {
            for ticket in &ws.tickets {
                if let Some(view) = self.views.get(&ticket.dir) {
                    view.claude.update(cx, |panel, cx| panel.set_project_instructions(text.clone(), cx));
                }
            }
        }
    }

    /// Another projects folder: saved, and the workspaces are looked for there. This also
    /// replaces a folder given with `TANDOM_PROJECTS_DIR` for the rest of this run.
    ///
    /// The open tickets leave the window but are not forgotten: their tabs, conversations and
    /// place on the rail stay in the saved state and are there again when the folder is set
    /// back. Refused while files have unsaved changes, which would be lost with the panels.
    fn set_projects_dir(&mut self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.projects_dir == dir {
            return;
        }
        self.save_open_files(cx);
        let unsaved = self.unsaved_files(cx);
        if !unsaved.is_empty() {
            let text = format!(
                "{} file(s) have unsaved changes: {}. Save or close them, then choose the folder again.",
                unsaved.len(),
                unsaved.join(", ")
            );
            self.push_card(None, "Projects folder not changed", &text, cards::Tone::Error, None, cx);
            if let Some(dialog) = self.settings_dialog.as_ref().and_then(|dialog| dialog.upgrade()) {
                let (dir, count) = (self.projects_dir.clone(), self.workspaces.len());
                dialog.update(cx, |dialog, cx| dialog.set_workspace_count(dir, count, cx));
            }
            return;
        }
        let chats = self.views.remove_entry(&self.chats.dir);
        let open: Vec<PathBuf> = self.views.keys().cloned().collect();
        for ticket in &open {
            self.remember_ui(ticket, cx);
        }
        // Dropped here, so that the reload does not take them for tickets that were deleted.
        self.views.clear();
        if let Some((_, view)) = &chats {
            view.claude.update(cx, |claude, _| claude.set_projects_dir(dir.clone()));
        }
        self.views.extend(chats);
        self.unread.clear();
        self.active = None;
        self.projects_dir = dir.clone();
        self.state.projects_dir = dir;
        self.save_state(cx);
        self.reload_workspaces(None, window, cx);
        cx.notify();
    }

    fn focus_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.active_view() {
            view.editor.update(cx, |editor, cx| editor.focus_active(window, cx));
        }
    }

    // ----- saving --------------------------------------------------------------------------

    /// Writes the app state in the background: one write at a time, so an older state never lands
    /// on top of a newer one. What changes during a write is written right after it.
    fn save_state(&mut self, cx: &mut Context<Self>) {
        self.state_unsaved = true;
        if self.state_save.is_some() {
            return;
        }
        self.state_save = Some(cx.spawn(async move |this, cx| loop {
            let next = this.update(cx, |this, _| {
                if std::mem::take(&mut this.state_unsaved) {
                    return Some((this.state.clone(), this.ui_state.clone()));
                }
                this.state_save = None;
                None
            });
            let Ok(Some((state, ui_state))) = next else {
                return;
            };
            let result = cx
                .background_spawn(async move {
                    let result = state.save();
                    let _ = ui_state::save(&ui_state);
                    result
                })
                .await;
            if let Err(message) = result {
                tandom_core::log::error(&format!("saving the app state: {message}"));
            }
        }));
    }

    /// Notes the tabs and open folders of a ticket and writes them a little later.
    fn remember_ui(&mut self, dir: &Path, cx: &mut Context<Self>) {
        let Some(view) = self.views.get(dir) else {
            return;
        };
        let ui = Self::ticket_ui(view, cx);
        if self.ui_state.get(dir) == Some(&ui) {
            return;
        }
        self.ui_state.insert(dir.to_path_buf(), ui);
        self.save_ui_state(cx);
    }

    fn ticket_ui(view: &TicketView, cx: &App) -> TicketUi {
        let editor = view.editor.read(cx);
        let (views, active_view) = editor.views_to_keep(cx);
        TicketUi {
            files: editor.open_paths(),
            active: editor.active_file(),
            views,
            active_view,
            dirs: view.files.read(cx).expanded_dirs(),
            recent: editor.recent().to_vec(),
        }
    }

    /// Writes the tabs of every worktree as they are now: [`Self::save_ui_state`] waits a moment,
    /// and the app is about to be gone. Blocks.
    fn save_tabs(&mut self, cx: &App) {
        // not read yet: what is in the file is still to be put back
        if !self.loaded {
            return;
        }
        for (dir, view) in &self.views {
            self.ui_state.insert(dir.clone(), Self::ticket_ui(view, cx));
        }
        self.ui_save = None;
        if let Err(message) = ui_state::save(&self.ui_state) {
            tandom_core::log::error(&format!("saving the open tabs: {message}"));
        }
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
    /// True when an editor tab has changes that are not saved (quitting would drop them).
    pub fn has_unsaved_files(&self, cx: &App) -> bool {
        !self.unsaved_files(cx).is_empty()
    }

    /// Autosave for just before something reads or moves the files (a commit, a merge, Finish):
    /// writes the unsaved editor tabs of every ticket. What is still unsaved afterwards could not
    /// be written (the file was changed on disk as well).
    pub(super) fn save_open_files(&mut self, cx: &mut Context<Self>) {
        for view in self.views.values() {
            view.editor.update(cx, |editor, cx| editor.save_all_now(cx));
        }
    }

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

    /// What quitting would stop, a line each: agents at work and commands in terminal tabs, over
    /// every open worktree.
    pub fn running_work(&self, cx: &App) -> Vec<String> {
        let mut lines = Vec::new();
        for (dir, view) in &self.views {
            let place = match self.find_ticket(dir) {
                Some((ws, ticket)) if self.workspaces[ws].name != ticket.name => format!("{} / {}", self.workspaces[ws].name, ticket.name),
                _ => view.ticket.name.clone(),
            };
            lines.extend(view.claude.read(cx).busy_sessions().into_iter().map(|(name, title)| format!("{name} in \"{title}\" ({place})")));
            lines.extend(view.terminal.read(cx).busy_tabs(cx).into_iter().map(|tab| format!("The command in terminal tab \"{tab}\" ({place})")));
        }
        lines.sort();
        lines
    }

    /// Keeps the unsent prompts of every worktree for the next start. Blocks: the app is about
    /// to be gone.
    fn save_drafts(&self, cx: &App) {
        // not read yet: what is in the file is still to be put back
        if !self.loaded {
            return;
        }
        let mut drafts = self.drafts.clone();
        for (dir, view) in &self.views {
            let waiting = view.claude.read(cx).drafts(cx);
            if !waiting.is_empty() {
                drafts.insert(AppState::key(dir), waiting);
            }
        }
        self.write_drafts(&drafts);
    }

    fn write_drafts(&self, drafts: &Drafts) {
        if let Err(message) = drafts::save(drafts) {
            tandom_core::log::error(&format!("saving the unsent prompts: {message}"));
        }
    }

    /// Quits the app; asks first when files have unsaved changes or something still runs.
    pub fn request_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.may_close(window, cx) {
            cx.quit();
        }
    }

    /// True when the window may close now. With unsaved files, or with an agent or a command at
    /// work, it may not: a dialog asks, and its button quits.
    pub fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.save_open_files(cx);
        let unsaved = self.unsaved_files(cx);
        let running = self.running_work(cx);
        if unsaved.is_empty() && running.is_empty() {
            // closing the window drops the shell before the app quits
            self.save_drafts(cx);
            self.save_tabs(cx);
            crate::page_history::save_now(cx);
            return true;
        }
        // Cmd+Q again while it asks
        if self.quit_asked.as_ref().is_some_and(|asked| asked.upgrade().is_some()) {
            return false;
        }
        let mut text = String::new();
        if !unsaved.is_empty() {
            text = format!("{} file(s) have changes that are not saved: {}. Quitting discards them.", unsaved.len(), unsaved.join(", "));
        }
        if !running.is_empty() {
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(&stops_text("Quitting", &running));
        }
        let (title, label) = match unsaved.is_empty() {
            true => ("Quit while work is running?", "Stop and quit"),
            false => ("Unsaved changes", "Discard and quit"),
        };
        // held by the dialog, so gone when it closes
        let asked = Rc::new(());
        self.quit_asked = Some(Rc::downgrade(&asked));
        crate::ui::confirm(title, text, "quit-cancel")
            .action("quit-discard", label, crate::ui::ButtonKind::Danger, move |_, cx| {
                let _ = &asked;
                cx.quit()
            })
            .open(window, cx);
        false
    }

    pub fn close_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_focused_chats(window, cx) {
            return;
        }
        if let Some(view) = self.active_view() {
            view.editor.update(cx, |editor, cx| editor.close_active(window, cx));
        }
    }

    pub fn reopen_closed_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.active_view() {
            view.editor.update(cx, |editor, cx| editor.reopen_closed(window, cx));
        }
    }

    pub fn next_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.active_view() {
            view.editor.update(cx, |editor, cx| editor.next_tab(window, cx));
        }
    }

    /// F6 and Shift+F6: the keyboard goes to the next or the previous area that shows.
    pub fn next_area(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.active_view().filter(|_| !window.has_active_dialog(cx)) else {
            return;
        };
        let (files, editor, claude) = (view.files.clone(), view.editor.clone(), view.claude.clone());
        let (terminal, git) = (view.terminal.clone(), view.git.clone());
        let agentic = self.state.agentic_mode;
        // In the order Tab goes through them. In agentic mode only the conversation is always there.
        let areas = [
            (Area::Files, !agentic && !self.state.files_collapsed),
            (Area::Editor, !agentic),
            (Area::Claude, agentic || !self.state.claude_collapsed),
            (Area::Bottom, !agentic && self.state.terminal_open),
        ];
        let shown: Vec<Area> = areas.into_iter().filter_map(|(area, shows)| shows.then_some(area)).collect();
        let now = shown.iter().position(|area| self.areas.handle(*area).contains_focused(window, cx));
        let next = match (now, back) {
            (None, false) => 0,
            (None, true) => shown.len() - 1,
            (Some(ix), false) => (ix + 1) % shown.len(),
            (Some(ix), true) => (ix + shown.len() - 1) % shown.len(),
        };
        let area = shown[next];
        // For an area without anything of its own to focus: Tab goes on from there.
        self.areas.handle(area).focus(window, cx);
        match area {
            Area::Files => files.update(cx, |files, cx| files.focus_active(window, cx)),
            Area::Editor => editor.update(cx, |editor, cx| editor.focus_active(window, cx)),
            Area::Claude => claude.update(cx, |claude, cx| claude.focus_input(window, cx)),
            Area::Bottom => match self.bottom {
                BottomTool::Terminal => terminal.update(cx, |terminal, cx| terminal.focus_active(window, cx)),
                BottomTool::Git => git.update(cx, |git, cx| git.focus_active(window, cx)),
            },
        }
    }

    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_search(None, window, cx);
    }

    /// Cmd+B and Alt+F7: the definition or the usages of the name at the cursor.
    pub fn look_up_symbol(&mut self, usages: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.active_view().filter(|_| !window.has_active_dialog(cx)) {
            view.editor.clone().update(cx, |editor, cx| editor.look_up_symbol(usages, window, cx));
        }
    }

    /// A name in the code was followed: opens the one place it is defined, else lists its
    /// definitions and usages.
    fn follow_symbol(&mut self, symbol: &Symbol, to: Option<(PathBuf, (usize, usize))>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, at)) = to else {
            self.open_search(Some(symbol), window, cx);
            return;
        };
        if let Some(view) = self.active_view() {
            view.editor.clone().update(cx, |editor, cx| editor.open(path, Some(at), true, window, cx));
        }
    }

    /// Cmd+E: the files that were on screen last in this worktree. Again while it is open: the next one.
    pub fn show_recent_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            if let Some(popup) = self.recent_popup.as_ref().and_then(WeakEntity::upgrade) {
                popup.update(cx, |popup, cx| popup.next(cx));
            }
            return;
        }
        let Some(view) = self.active_view() else {
            return;
        };
        let files = view.editor.read(cx).recent_elsewhere();
        let repos = self.active_repos();
        let popup = cx.new(|cx| RecentFilesPopup::new(files, &repos, window, cx));
        cx.subscribe_in(&popup, window, |this, _, event: &RecentFilesEvent, window, cx| {
            window.close_dialog(cx);
            if let (RecentFilesEvent::Open(path), Some(view)) = (event, this.active_view()) {
                view.editor.update(cx, |editor, cx| editor.open(path.clone(), None, true, window, cx));
            }
        })
        .detach();
        let content = popup.clone();
        window.open_dialog(cx, move |dialog, _, _| dialog.w(px(560.)).p_0().rounded(px(12.)).bg(theme::panel()).close_button(false).child(content.clone()));
        popup.update(cx, |popup, cx| popup.focus(window, cx));
        self.recent_popup = Some(popup.downgrade());
    }

    /// Shows or hides who changed each line of the file in the editor.
    pub fn toggle_blame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.active_view().filter(|_| !window.has_active_dialog(cx)) {
            view.editor.clone().update(cx, |editor, cx| editor.toggle_blame(window, cx));
        }
    }

    /// The search popup; with a `symbol` it opens on the list of its usages.
    fn open_search(&mut self, symbol: Option<&Symbol>, window: &mut Window, cx: &mut Context<Self>) {
        // Already open: just put the cursor back in the field.
        if let Some(modal) = self.search_modal.as_ref().and_then(WeakEntity::upgrade).filter(|_| window.has_active_dialog(cx)) {
            modal.update(cx, |modal, cx| modal.focus(window, cx));
            return;
        }
        // Nothing open to search in (the welcome screen).
        if self.active_view().is_none() {
            return;
        }
        let repos = self.active_repos();
        let roots: Vec<PathBuf> = repos.iter().map(|r| r.dir.clone()).collect();
        let names: Vec<String> = repos.iter().map(|r| r.name.clone()).collect();
        let modal = cx.new(|cx| SearchModal::new(roots, names, window, cx));
        self._search_subscription = Some(cx.subscribe_in(&modal, window, |this, _, event: &SearchModalEvent, window, cx| match event {
            SearchModalEvent::Open { path, at } => {
                window.close_dialog(cx);
                if let Some(view) = this.active_view() {
                    view.editor.update(cx, |editor, cx| editor.open(path.clone(), *at, true, window, cx));
                }
            }
            SearchModalEvent::Close => window.close_dialog(cx),
        }));
        let content = modal.clone();
        window.open_dialog(cx, move |dialog, _, _| dialog.w(px(680.)).p_0().rounded(px(12.)).bg(theme::panel()).close_button(false).child(content.clone()));
        modal.update(cx, |modal, cx| {
            if let Some(symbol) = symbol {
                modal.show_usages(symbol, window, cx);
            }
            modal.focus(window, cx);
        });
        self.search_modal = Some(modal.downgrade());
    }

    fn toggle_menu(&mut self, menu: Menu, window: &mut Window, cx: &mut Context<Self>) {
        // The click that closed this menu (mouse down outside it) is the click on its button.
        let just_closed = self
            .menu_closed
            .take()
            .is_some_and(|(closed, at)| closed == menu && at.elapsed() < Duration::from_millis(400));
        self.menu = if self.menu == Some(menu) || just_closed { None } else { Some(menu) };
        self.rail_hover = None;
        match self.menu {
            Some(Menu::Tickets) => self.refresh_workspace_git(window, cx),
            Some(Menu::AllWorkspaces) => self.open_all_workspaces(window, cx),
            _ => {}
        }
        cx.notify();
    }

    fn close_menu(&mut self, cx: &mut Context<Self>) {
        self.rail_picker = None;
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

    /// Whether the conversation is out of view. Agentic mode always shows it: a panel hidden in
    /// the normal layout stays hidden only there.
    pub(super) fn claude_hidden(&self) -> bool {
        self.state.claude_collapsed && !self.state.agentic_mode
    }

    pub(super) fn toggle_claude_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.claude_collapsed = !self.state.claude_collapsed;
        self.claude_session_seen(window, cx);
        self.save_state(cx);
        cx.notify();
    }

    /// Agentic mode: the body shows only the active ticket's Claude conversation, centered. A
    /// global toggle (top right, next to the browser toggle), not remembered per ticket.
    pub(super) fn toggle_agentic_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.agentic_mode = !self.state.agentic_mode;
        self.agentic_review = false;
        self.claude_session_seen(window, cx);
        // agentic mode is for asking: type at once
        if self.state.agentic_mode {
            if let Some(view) = self.active_view() {
                view.claude.update(cx, |panel, cx| panel.focus_input(window, cx));
            }
        }
        self.save_state(cx);
        cx.notify();
    }

    /// The terminal, Git and Commit tool windows are not part of agentic mode's layout: opening
    /// one switches back to the normal layout so it shows.
    pub(super) fn leave_agentic_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.agentic_mode {
            self.toggle_agentic_mode(window, cx);
        }
    }

    // ----- terminal ------------------------------------------------------------------------

    /// Alt+F12 / Ctrl+`, as in PhpStorm: opens the terminal panel and focuses it; when it is
    /// open but focus is elsewhere, focuses it; when it has focus, hides it.
    pub fn toggle_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(terminal) = self.active_view().map(|view| view.terminal.clone()) else {
            return;
        };
        if !self.state.agentic_mode && self.state.terminal_open && self.bottom == BottomTool::Terminal && terminal.read(cx).is_focused(window, cx) {
            self.hide_terminal(window, cx);
        } else {
            self.show_terminal(window, cx);
        }
    }

    /// The title bar button: shows or hides the panel.
    pub(super) fn toggle_terminal_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.state.agentic_mode && self.state.terminal_open && self.bottom == BottomTool::Terminal {
            self.hide_terminal(window, cx);
        } else {
            self.show_terminal(window, cx);
        }
    }

    /// Opens the panel (with a shell when it has none) and puts focus in it.
    fn show_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(terminal) = self.active_view().map(|view| view.terminal.clone()) else {
            return;
        };
        self.leave_agentic_mode(window, cx);
        self.bottom = BottomTool::Terminal;
        self.open_terminal_panel(window, cx);
        terminal.update(cx, |terminal, cx| {
            terminal.ensure_tab(cx);
            terminal.focus_active(window, cx);
        });
        cx.notify();
    }

    /// Opens the bottom panel for a Git Log at least [`GIT_PANEL_HEIGHT`] high: a log needs
    /// more room than a terminal.
    pub(super) fn open_bottom_panel_for_git(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_agentic_mode(window, cx);
        self.bottom = BottomTool::Git;
        if self.state.terminal_height() < GIT_PANEL_HEIGHT {
            self.state.terminal_height = GIT_PANEL_HEIGHT;
            if self.state.terminal_open {
                let size = px(GIT_PANEL_HEIGHT) + theme::gap() / 2.;
                self.rows.update(cx, |rows, cx| rows.resize_panel(1, size, window, cx));
            }
            self.save_state(cx);
        }
        self.open_terminal_panel(window, cx);
    }

    /// Marks the panel open. It slides in at its remembered height (`collapse::SidePanel`).
    fn open_terminal_panel(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.state.terminal_open {
            return;
        }
        self.state.terminal_open = true;
        self.save_state(cx);
    }

    /// Hides the panel; its shells keep running. Focus goes back to the editor.
    fn hide_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.terminal_open {
            self.state.terminal_open = false;
            self.save_state(cx);
        }
        self.focus_editor(window, cx);
        cx.notify();
    }

    /// Runs commands in a new terminal tab of a ticket, opening the panel when it is hidden.
    /// Used by the login of the Clone repository dialog.
    pub fn run_in_terminal(&mut self, dir: &Path, cwd: &Path, title: String, commands: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(terminal) = self.views.get(dir).map(|view| view.terminal.clone()) else {
            return;
        };
        if self.active.as_deref() == Some(dir) {
            self.bottom = BottomTool::Terminal;
            self.open_terminal_panel(window, cx);
        }
        terminal.update(cx, |terminal, cx| terminal.run(cwd, title, commands, window, cx));
        cx.notify();
    }

    /// The command of the terminal tab of `dir` that was just opened installs an agent or signs in to
    /// one: when it is done, or its tab is closed, the agent picker looks again.
    fn check_agents_after_setup(&self, dir: &Path, cx: &mut Context<Self>) {
        const LOOK_EVERY: Duration = Duration::from_secs(1);
        let Some((claude, tab)) = self.views.get(dir).and_then(|view| Some((view.claude.downgrade(), view.terminal.read(cx).shown()?.downgrade()))) else {
            return;
        };
        cx.spawn(async move |_, cx| {
            // twice in a row: between the commands of one line the shell is in front for a moment
            let mut idle = 0;
            while idle < 2 {
                cx.background_executor().timer(LOOK_EVERY).await;
                match tab.read_with(cx, |tab, _| tab.busy()) {
                    Ok(true) => idle = 0,
                    Ok(false) => idle += 1,
                    Err(_) => break,
                }
            }
            claude.update(cx, |claude, cx| claude.check_agents_again(cx)).ok();
        })
        .detach();
    }

    /// An agent started a command in a terminal tab of `dir`: the panel opens when that worktree
    /// is on screen, without taking the focus. Agentic mode and an open Git Log stay as they are.
    pub(crate) fn reveal_terminal(&mut self, dir: &Path, cx: &mut Context<Self>) {
        let shown = self.active.as_deref().is_some_and(|active| crate::app_tools::owns(active, dir));
        if !shown || self.state.agentic_mode || self.state.terminal_open {
            return;
        }
        self.bottom = BottomTool::Terminal;
        self.state.terminal_open = true;
        self.save_state(cx);
        cx.notify();
    }

    /// Runs a file's commands (the Run buttons of the Markdown preview) in the terminal of the
    /// repo the file is in, opening the panel when it is hidden.
    fn run_in_repo_terminal(&mut self, dir: &Path, cwd: &Path, title: String, commands: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(terminal) = self.views.get(dir).map(|view| view.terminal.clone()) else {
            return;
        };
        if self.active.as_deref() == Some(dir) {
            self.bottom = BottomTool::Terminal;
            self.open_terminal_panel(window, cx);
        }
        terminal.update(cx, |terminal, cx| terminal.run_in_repo(cwd, title, commands, window, cx));
        cx.notify();
    }

    /// Remembers the terminal's height after the user dragged the edge above it.
    fn terminal_resized(&mut self, rows: &Entity<ResizableState>, cx: &mut Context<Self>) {
        if !self.state.terminal_open {
            return;
        }
        let Some(bottom) = rows.read(cx).sizes().get(1).copied() else {
            return;
        };
        // The panel holds half a gap above the island. Stored at 100% zoom.
        let height = f32::from(bottom - theme::gap() / 2.) / theme::zoom();
        if (height - self.state.terminal_height).abs() >= 1. {
            self.state.terminal_height = height.round();
            self.save_state(cx);
        }
    }

    /// Remembers the width of the Files panel after the user dragged its edge.
    fn files_resized(&mut self, split: &Entity<ResizableState>, cx: &mut Context<Self>) {
        if self.state.files_collapsed {
            return;
        }
        let Some(files) = split.read(cx).sizes().first().copied() else {
            return;
        };
        // As the terminal's height: without the half gap, at 100% zoom.
        let width = f32::from(files - theme::gap() / 2.) / theme::zoom();
        if (width - self.state.files_width).abs() >= 1. {
            self.state.files_width = width.round();
            self.save_state(cx);
        }
    }

    /// Remembers which part of `split` its second panel takes after the user dragged the edge
    /// between the two.
    fn share_resized(&mut self, split: &Entity<ResizableState>, field: fn(&mut AppState) -> &mut Option<f32>, cx: &mut Context<Self>) {
        let split = split.read(cx);
        let (Some(&size), whole) = (split.sizes().get(1), split.container_size()) else {
            return;
        };
        if whole <= px(0.) {
            return;
        }
        let share = size / whole;
        let kept = field(&mut self.state);
        if kept.is_none_or(|kept| (kept - share).abs() >= 0.0005) {
            *kept = Some(share);
            self.save_state(cx);
        }
    }

    /// A new browser tab in the editor (the + next to the editor tabs, Cmd+Shift+B).
    pub fn new_browser_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        if let Some(editor) = self.active_view().map(|view| view.editor.clone()) {
            editor.update(cx, |editor, cx| editor.new_browser_tab(None, window, cx));
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (window, cx);
    }

    /// Points at an element of the page in the browser tab, for Claude (Cmd+Shift+C).
    #[cfg(target_os = "macos")]
    pub fn point_at_element(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_view().map(|view| view.editor.clone()) else {
            return;
        };
        if !editor.update(cx, |editor, cx| editor.point_at_element(window, cx)) {
            window.push_notification(Notification::info("Open a page in a browser tab first, then point at an element of it.").closes_after(SHORT), cx);
        }
    }

    /// The key of dictating: in Chats when that is open, else in the conversation of the worktree.
    #[cfg(target_os = "macos")]
    pub fn dictate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let view = if self.chats.open { self.views.get(&self.chats.dir) } else { self.active_view() };
        let Some(panel) = view.map(|view| view.claude.clone()) else { return };
        if !self.chats.open && self.claude_hidden() {
            self.toggle_claude_panel(window, cx);
        }
        panel.update(cx, |panel, cx| panel.toggle_dictation(window, cx));
    }

    /// The recording that runs where the user does not see it, with its worktree: in another session, in another worktree, or in a
    /// hidden panel.
    #[cfg(target_os = "macos")]
    fn talking_elsewhere(&self, cx: &App) -> Option<(PathBuf, crate::claude_panel::Talking)> {
        let (dir, view, talking) = self.views.iter().find_map(|(dir, view)| Some((dir, view, view.claude.read(cx).talking()?)))?;
        let shown = if self.chats.open { self.is_chats(dir) } else { self.active.as_deref() == Some(dir.as_path()) && !self.claude_hidden() };
        let in_view = shown && view.claude.read(cx).active_session_key() == Some(talking.session);
        (!in_view).then(|| (dir.clone(), talking))
    }

    /// A panel drew its recording: the title bar follows, once a second.
    #[cfg(target_os = "macos")]
    fn talking_changed(&mut self, cx: &mut Context<Self>) {
        let now = self.talking_elsewhere(cx).map(|(dir, talking)| (dir, talking.session, talking.seconds));
        if now != self.talking_shown {
            self.talking_shown = now;
            cx.notify();
        }
    }

    /// New File… (the + next to the editor tabs, Cmd+N): asks for a name, in the folder of the
    /// open file, else in the ticket's first repo.
    pub fn new_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.active_view() else {
            return;
        };
        let (files, editor) = (view.files.clone(), view.editor.clone());
        let dir = editor
            .read(cx)
            .active_file()
            .and_then(|path| path.parent().map(Path::to_path_buf))
            .or_else(|| Self::repo_roots(&view.ticket).first().map(|repo| repo.dir.clone()))
            .unwrap_or_else(|| view.ticket.dir.clone());
        files.update(cx, |files, cx| files.new_entry(crate::file_menu::NewKind::File, dir, window, cx));
    }

    fn open_new_ticket(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let Some((_, workspace)) = self.active_workspace().filter(|(_, ws)| ws.has_tickets()) else {
            return;
        };
        let workspace = workspace.clone();
        let title = format!("New worktree in {}", workspace.name);
        let dialog = cx.new(|cx| NewTicketDialog::new(workspace, self.state.ui.jira.clone(), window, cx));
        self.dialog_subscription = Some(cx.subscribe_in(&dialog, window, |this, dialog, event: &NewTicketEvent, window, cx| {
            let (ticket, setup, prompt) = match event {
                NewTicketEvent::Created(ticket, setup, prompt) => (ticket, setup, prompt),
                NewTicketEvent::Isolate => {
                    if let Some(ws) = this.active_workspace().map(|(_, ws)| ws.clone()) {
                        let below = dialog.downgrade();
                        this.open_isolate(ws, move |cx| drop(below.update(cx, |dialog, cx| dialog.isolation_changed(cx))), window, cx);
                    }
                    return;
                }
                NewTicketEvent::JiraView(view) => {
                    if let Some((_, workspace)) = this.active_workspace() {
                        let root = workspace.root.clone();
                        this.state.ui.jira.set_view(&root, view.clone());
                        this.save_state(cx);
                    }
                    return;
                }
                NewTicketEvent::JiraSettings => {
                    window.close_dialog(cx);
                    // after this event: opening it replaces the subscription that delivers it
                    cx.defer_in(window, |this, window, cx| {
                        this.open_settings(window, cx);
                        if let Some(dialog) = this.settings_dialog.as_ref().and_then(WeakEntity::upgrade) {
                            dialog.update(cx, |dialog, cx| dialog.show_jira(cx));
                        }
                    });
                    return;
                }
            };
            this.pending_setup = (!setup.is_empty()).then(|| (ticket.dir.clone(), setup.clone()));
            if let Some(text) = prompt {
                // its view takes it when it opens, like what was not sent in the last run
                let input = DraftPrompt { text: text.clone(), attachments: Vec::new() };
                this.drafts.insert(AppState::key(&ticket.dir), vec![SessionDraft { input, ..Default::default() }]);
            }
            this.reload_workspaces(Some(ticket.dir.clone()), window, cx);
        }));
        let content = dialog.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            crate::ui::dialog(dialog)
                .title(SharedString::from(title.clone()))
                .w(px(500.))
                .overlay_closable(false)
                // Enter is handled by the fields; the library would close the dialog on it.
                .on_ok(|_, _, _| false)
                .child(content.clone())
        });
        dialog.update(cx, |dialog, cx| dialog.focus_key(window, cx));
        cx.notify();
    }

    /// The New workspace dialog (workspace menu, rail). When it is done the
    /// new workspace's main folder opens.
    pub(super) fn open_new_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.rail_hover = None;
        let taken: Vec<String> = self.workspaces.iter().map(|ws| ws.name.clone()).collect();
        let projects_dir = self.projects_dir.clone();
        let dialog = cx.new(|cx| NewWorkspaceDialog::new(projects_dir, taken, window, cx));
        self.dialog_subscription = Some(cx.subscribe_in(&dialog, window, |this, _, event: &NewWorkspaceEvent, window, cx| {
            let NewWorkspaceEvent::Created(workspace) = event else {
                return;
            };
            // as discovery will name it, so the ticket is found
            let main = this.projects_dir.join(workspace.root.file_name().unwrap_or_default()).join(tandom_core::model::MAIN);
            this.reload_workspaces(Some(main), window, cx);
        }));
        let content = dialog.clone();
        window.open_dialog(cx, move |d, _, cx| {
            // Closing while it clones would leave the clone running unseen.
            let busy = content.read(cx).is_busy();
            crate::ui::dialog(d).title("New workspace")
                .w(px(670.))
                .overlay_closable(false)
                .keyboard(!busy)
                .close_button(!busy)
                // Enter is handled by the fields; the library would close the dialog on it.
                .on_ok(|_, _, _| false)
                .child(content.clone())
        });
        dialog.update(cx, |dialog, cx| dialog.focus_name(window, cx));
        cx.notify();
    }

    /// Whether a workspace has something to edit: a plain folder only when it is a checkout, for
    /// what its new worktrees get.
    fn can_edit_workspace(ws: &Workspace) -> bool {
        !ws.folder || ws.has_tickets()
    }

    /// Edit workspace (workspace menu, a badge's right-click menu, Settings): the New workspace
    /// screen for an existing workspace, to add and remove its repos. Refused while one of its tickets has unsaved files: a removed
    /// repo would take their folder away.
    pub(super) fn open_edit_workspace(&mut self, ws_ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.save_open_files(cx);
        self.rail_hover = None;
        let Some(ws) = self.workspaces.get(ws_ix).filter(|ws| Self::can_edit_workspace(ws)) else {
            return;
        };
        let ws = ws.clone();
        let unsaved: Vec<&str> = ws
            .tickets
            .iter()
            .filter(|t| self.views.get(&t.dir).is_some_and(|view| view.editor.read(cx).has_modified()))
            .map(|t| t.name.as_str())
            .collect();
        if !unsaved.is_empty() {
            let note = format!("{} has files with unsaved changes. Save or close them first.", unsaved.join(", "));
            window.push_notification(Notification::warning(note).closes_after(LONG), cx);
            cx.notify();
            return;
        }
        let title = format!("Edit workspace {}", ws.name);
        let dialog = cx.new(|cx| NewWorkspaceDialog::edit(ws.clone(), window, cx));
        self.dialog_subscription = Some(cx.subscribe_in(&dialog, window, move |this, dialog, event: &NewWorkspaceEvent, window, cx| match event {
            NewWorkspaceEvent::Edited => this.reload_workspaces(None, window, cx),
            NewWorkspaceEvent::Isolate => {
                let below = dialog.downgrade();
                this.open_isolate(ws.clone(), move |cx| drop(below.update(cx, |dialog, cx| dialog.read_isolation(cx))), window, cx);
            }
            NewWorkspaceEvent::Created(_) => {}
        }));
        let content = dialog.clone();
        window.open_dialog(cx, move |d, _, cx| {
            // Closing while it clones or moves would leave that running unseen.
            let busy = content.read(cx).is_busy();
            crate::ui::dialog(d).title(SharedString::from(title.clone()))
                .w(px(670.))
                .overlay_closable(false)
                .keyboard(!busy)
                .close_button(!busy)
                // Enter is handled by the fields; the library would close the dialog on it.
                .on_ok(|_, _, _| false)
                .child(content.clone())
        });
        cx.notify();
    }

    /// Open ticket views whose repos changed on disk (Edit workspace, Clone repository into a
    /// workspace) get the new list: a new Files panel, the editor's repos and the repos the
    /// terminal opens shells in. Shells already running and Claude sessions stay as they are.
    fn sync_view_repos(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let changed: Vec<(PathBuf, Ticket)> = self
            .views
            .iter()
            .filter_map(|(dir, view)| {
                let (_, fresh) = self.find_ticket(dir)?;
                (Self::repo_roots(fresh) != Self::repo_roots(&view.ticket)).then(|| (dir.clone(), fresh.clone()))
            })
            .collect();
        if changed.is_empty() {
            return;
        }
        for (dir, ticket) in changed {
            self.remember_ui(&dir, cx);
            let roots = Self::repo_roots(&ticket);
            let expanded = self.ui_state.get(&dir).map(|ui| ui.dirs.clone()).unwrap_or_default();
            let files = cx.new(|cx| FilesPanel::new(roots.clone(), expanded, window, cx));
            let subscription = cx.subscribe_in(&files, window, {
                let dir = dir.clone();
                move |this, _, event: &FilesEvent, window, cx| this.on_files_event(&dir, event, window, cx)
            });
            let Some(view) = self.views.get_mut(&dir) else {
                continue;
            };
            view.terminal.update(cx, |terminal, _| terminal.set_repos(roots.clone()));
            view.editor.update(cx, |editor, _| editor.set_repos(roots));
            view.files = files;
            view.ticket = ticket;
            view._subscriptions.push(subscription);
        }
        self.push_statuses(cx);
        self.refresh_git(window, cx);
    }

    /// The Clone repository dialog (workspace menu, File menu): a URL, or
    /// a repo of the GitHub, GitLab or Bitbucket account, cloned into a new workspace or added to one.
    /// When it is done the workspace's main folder opens.
    pub fn open_clone_repo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.rail_hover = None;
        let projects_dir = self.projects_dir.clone();
        let workspaces = self.workspaces.clone();
        let has_terminal = self.active.as_ref().is_some_and(|dir| self.views.contains_key(dir));
        let dialog = cx.new(|cx| CloneDialog::new(projects_dir, workspaces, has_terminal, window, cx));
        self.dialog_subscription = Some(cx.subscribe_in(&dialog, window, |this, _, event: &CloneEvent, window, cx| match event {
            CloneEvent::Cloned(workspace) => {
                // as discovery will name it, so the ticket is found
                let main = this.projects_dir.join(workspace.root.file_name().unwrap_or_default()).join(tandom_core::model::MAIN);
                this.reload_workspaces(Some(main), window, cx);
            }
            CloneEvent::AccountChanged => this.git_account_changed(cx),
            CloneEvent::Login(command) => {
                // The login asks questions: it runs in a terminal tab, without the dialog over it.
                window.close_dialog(cx);
                let Some(dir) = this.active.clone() else {
                    return;
                };
                this.run_in_terminal(&dir, &dir.clone(), "Log in".to_string(), command.clone(), window, cx);
                window.push_notification(Notification::info("Log in in the terminal, then open Clone repository again.").closes_after(SHORT), cx);
            }
        }));
        let content = dialog.clone();
        window.open_dialog(cx, move |d, _, cx| {
            // Closing while it clones would leave the clone running unseen.
            let busy = content.read(cx).is_busy();
            crate::ui::dialog(d).title("Clone repository")
                .w(px(670.))
                .overlay_closable(false)
                .keyboard(!busy)
                .close_button(!busy)
                // Enter is handled by the fields; the library would close the dialog on it.
                .on_ok(|_, _, _| false)
                .child(content.clone())
        });
        dialog.update(cx, |dialog, cx| dialog.focus_first(window, cx));
        cx.notify();
    }

    /// "Open folder…" (workspace menu, File menu): the system's folder
    /// picker, then the folder opens on its own, without a workspace around it. A folder that
    /// is a workspace or one of its tickets opens as that.
    pub fn open_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.rail_hover = None;
        cx.notify();
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let dir = match picked.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Ok(None)) | Err(_) => None,
                Ok(Err(error)) => {
                    let message = format!("The folder picker could not be opened: {error}");
                    this.update_in(cx, |_, window, cx| window.push_notification(Notification::error(message).closes_after(LONG), cx)).ok();
                    None
                }
            };
            let Some(dir) = dir else {
                return;
            };
            let found = cx.background_spawn({
                let dir = dir.clone();
                async move { api::load_folder(&dir) }
            });
            let Some(ws) = found.await else {
                let message = format!("{} is not a folder.", dir.display());
                this.update_in(cx, |_, window, cx| window.push_notification(Notification::error(message).closes_after(LONG), cx)).ok();
                return;
            };
            this.update_in(cx, |this, window, cx| this.open_loaded_folder(dir, ws, window, cx)).ok();
        })
        .detach();
    }

    fn open_loaded_folder(&mut self, dir: PathBuf, ws: Workspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.find_ticket(&dir).is_some() {
            self.activate(dir, window, cx);
            return;
        }
        if let Some(ix) = self.workspaces.iter().position(|known| known.root == ws.root) {
            self.switch_workspace(ix, window, cx);
            return;
        }
        if !self.state.folders.contains(&ws.root) {
            self.state.folders.push(ws.root.clone());
        }
        let then = ws.tickets.first().map(|t| t.dir.clone());
        self.save_state(cx);
        self.reload_workspaces(then, window, cx);
    }

    fn open_finish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.save_open_files(cx);
        let Some(ticket) = self.active_ticket().filter(|ticket| !ticket.is_main).cloned() else {
            return;
        };
        if self.active_view().is_some_and(|view| view.editor.read(cx).has_modified()) {
            window.push_notification(
                Notification::warning(format!("{} has files with unsaved changes. Save or close them first.", ticket.name)).closes_after(LONG),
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
            crate::ui::dialog(d).title(SharedString::from(title.clone())).w(px(460.)).overlay_closable(false).child(dialog.clone())
        });
        cx.notify();
    }

    fn on_finished(&mut self, ticket: &Ticket, removed: bool, window: &mut Window, cx: &mut Context<Self>) {
        let main = self
            .find_ticket(&ticket.dir)
            .and_then(|(ws, _)| self.workspaces[ws].tickets.first())
            .map(|main| main.dir.clone());
        // an agent can finish one that is not on screen: the user then stays where they are
        let was_active = self.active.as_deref() == Some(ticket.dir.as_path());
        if removed {
            if was_active {
                self.active = None;
            }
            self.forget_ticket(&ticket.dir, cx);
            for repo in &ticket.repos {
                self.statuses.remove(&repo.dir);
            }
        }
        // The folder, its worktrees or just the config changed: read the workspace again.
        self.reload_workspaces(if removed && was_active { main } else { None }, window, cx);
        cx.notify();
    }
}

/// The side panels that slide in and out.
#[derive(Debug, Clone, Copy)]
enum Side {
    Files,
    Claude,
    Terminal,
}

/// A side panel of a split as it slides: hidden once it is out, held at its full size while it
/// moves, between `min` and `max` otherwise. The caller adds the margin on the
/// panel's outer edge (`PanelSlide::margin`).
fn slid(panel: ResizablePanel, slide: &PanelSlide, min: Pixels, max: Pixels) -> ResizablePanel {
    panel
        .visible(slide.visible())
        .size_range(if slide.hold { slide.full..slide.full } else { min..max.max(min) })
}

/// A ticket's panel, drawn again only when it (or something it reads) changes, or its size does.
/// Without this every notify anywhere in the window (a toast's countdown, a terminal's output)
/// rebuilds every panel, the whole Claude conversation included. A panel whose look depends on
/// something the shell sets must notify itself when that changes (`ClaudePanel::set_layout` does).
///
/// Not while assistive technology reads the window: GPUI leaves the elements of a panel it did not
/// draw again out of the accessibility tree, so the panel would be gone for a screen reader.
fn cached<V: Render>(view: &Entity<V>, window: &Window) -> AnyElement {
    if window.is_a11y_active() {
        return div().size_full().child(view.clone()).into_any_element();
    }
    view.clone().cached(StyleRefinement::default().size_full()).into_any_element()
}

/// What the minimum sizes of panels that need `needed` together are multiplied with to fit in
/// `room`: 1 when they fit. A high zoom or a small window leaves less than that, and a split
/// does not go below its minimums: the last panel would stick out of the window.
fn fit(room: Pixels, needed: Pixels) -> f32 {
    (room / needed).clamp(0.1, 1.)
}

impl Shell {
    fn side_panel(&mut self, side: Side) -> &mut SidePanel {
        match side {
            Side::Files => &mut self.files_slide,
            Side::Claude => &mut self.claude_slide,
            Side::Terminal => &mut self.terminal_slide,
        }
    }

    /// The zoom changed by `ratio`: the files, Claude and terminal panels grow or shrink along
    /// with their contents (the splits keep pixel sizes, which do not follow the zoom). A window
    /// without room for that gives them less; what they should have had is kept in
    /// `zoom_sizes`, so that zooming back out gives them the size they started with.
    fn rescale_side_panels(&self, ratio: f32, window: &Window, cx: &App) {
        let splits = [(self.work_columns.clone(), 0), (self.columns.clone(), 1), (self.rows.clone(), 1)];
        let mut zoomed = self.zoom_sizes.get();
        // Read before the new zoom is laid out: its limits already change the sizes.
        for ((split, ix), kept) in splits.iter().zip(&mut zoomed) {
            let Some(&size) = split.read(cx).sizes().get(*ix) else { continue };
            let wanted = match *kept {
                // Still on its way to the size of the previous zoom step.
                Some((wanted, None)) => wanted,
                Some((wanted, Some(got))) if (got - size).abs() < px(1.) => wanted,
                // Resized by hand since the last zoom: that is the size to go by.
                _ => size,
            };
            *kept = Some((wanted * ratio, None));
        }
        self.zoom_sizes.set(zoomed);

        let kept = self.zoom_sizes.clone();
        let resize = move |window: &mut Window, cx: &mut App| {
            // Another zoom step came after this one, and does the work.
            if kept.get() != zoomed {
                return;
            }
            for ((split, ix), size) in splits.iter().zip(&zoomed) {
                if let Some((wanted, _)) = *size {
                    split.update(cx, |split, cx| split.resize_panel(*ix, wanted, window, cx));
                }
            }
            let measure = move |_: &mut Window, cx: &mut App| {
                if kept.get() != zoomed {
                    return;
                }
                let mut measured = zoomed;
                for ((split, ix), size) in splits.iter().zip(&mut measured) {
                    if let Some((_, got)) = size {
                        *got = split.read(cx).sizes().get(*ix).copied();
                    }
                }
                kept.set(measured);
            };
            window.on_next_frame(move |window, _| window.on_next_frame(measure));
        };
        // The splits hold a panel to the limits of their last layout. The next frame lays them
        // out with those of the new zoom, so the panels get their size in the one after it.
        window.on_next_frame(move |window, _| window.on_next_frame(resize));
    }

    /// Tells a split the size of a panel that has just slid fully open, on the next frame (when
    /// it has been laid out at that size). See `collapse::SidePanel`.
    fn settle_panel(&self, side: Side, size: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        let (split, ix) = match side {
            Side::Files => (self.work_columns.clone(), 0),
            Side::Claude => (self.columns.clone(), 1),
            Side::Terminal => (self.rows.clone(), 1),
        };
        let shell = cx.entity().downgrade();
        window.on_next_frame(move |window, cx| {
            let Some(shell) = shell.upgrade() else { return };
            // Closed again in the meantime.
            if !shell.update(cx, |shell, _| shell.side_panel(side).settling()) {
                return;
            }
            split.update(cx, |split, cx| split.resize_panel(ix, size, window, cx));
            shell.update(cx, |shell, cx| {
                shell.side_panel(side).settled();
                cx.notify();
            });
        });
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        theme::apply_rem_size(window);
        // The panels sit 6 px apart; each half of a gap belongs to a panel so the
        // (invisible) resize handle is in the middle of it.
        let half = theme::gap() / 2.;
        // The minimum sizes, smaller when the window has no room for them (see `fit`).
        let room = window.viewport_size();
        let across = fit(room.width - theme::rail_width() - theme::gap() * 3., px(800.));
        let (files_min, editor_min, claude_min) = (px(180.) * across, px(320.) * across, px(280.) * across);
        let down = fit(
            room.height - theme::title_bar_height() - theme::gap(),
            px(160.) + px(AppState::MIN_TERMINAL_HEIGHT) + half,
        );
        // Files keeps its width when the column it shares with the editor gets narrower, but
        // never at the cost of the editor's minimum.
        let work_width = self.work_columns.read(cx).container_size();
        let files_max = if work_width > px(0.) { work_width - editor_min } else { Pixels::MAX };
        // What the splits start with; after that they keep their sizes themselves.
        let body_width = room.width - theme::rail_width() - theme::gap() * 3.;
        let files_width = px(self.state.files_width()) + half;
        let claude_width = self.state.claude_share().map_or(px(380.) + half, |share| body_width * share);
        // How far each side panel is open; they slide in and out (`collapse.rs`).
        let slides = if self.active_view().is_some() {
            let files = self.files_slide.frame("files-panel-slide", !self.state.files_collapsed, files_width, window, cx);
            let claude = self.claude_slide.frame("claude-panel-slide", !self.state.claude_collapsed, claude_width, window, cx);
            let terminal_height = px(self.state.terminal_height()) + half;
            let terminal = self.terminal_slide.frame("terminal-panel-slide", self.state.terminal_open, terminal_height, window, cx);
            for (side, slide) in [(Side::Files, &files), (Side::Claude, &claude), (Side::Terminal, &terminal)] {
                if slide.settle {
                    self.settle_panel(side, slide.full, window, cx);
                }
            }
            Some((files, claude, terminal))
        } else {
            None
        };
        let body = match self.active_view().zip(slides) {
            // Agentic mode: the sessions, the conversation (the panel itself centres and narrows
            // its content; see `ClaudePanel::wide`) and the changes. No files or terminal; a browser tab Claude or the user opened still shows, to the
            // conversation's left as it would in the normal layout. The slides above still
            // animate (unused here) so the panels are back at the right width the moment agentic
            // mode is turned off.
            //
            // The conversation always shows here, also when its panel is hidden in the normal
            // layout: there is nothing else to show in its place (so no Hide button either).
            Some((view, _)) if self.state.agentic_mode => {
                #[cfg(target_os = "macos")]
                let browser_open = view.editor.read(cx).browser_tab_open();
                #[cfg(not(target_os = "macos"))]
                let browser_open = false;
                // A diff opened from the Changes card shows there too, until its tab is closed.
                let reviewing = self.agentic_review && view.editor.read(cx).diff_tab_open();
                // The side panels go when the window has no room for them next to a readable
                // conversation: first the changes, which also make way for the editor.
                let beside = browser_open || reviewing;
                let room = room.width - theme::rail_width() - theme::gap() * 3.;
                let needed = if beside { px(700.) } else { px(420.) } + sessions::sessions_width() + theme::gap();
                let show_sessions = room >= needed;
                let show_changes = !beside
                    && self.has_git_repo()
                    && view.claude.read(cx).started()
                    && room >= needed + sessions::changes_width() + theme::gap();
                let branches = self
                    .active_ticket()
                    .map(|ticket| ticket.repos.iter().filter_map(|repo| Some((repo.name.clone().into(), self.statuses.get(&repo.dir)?.branch.clone()?.into()))).collect())
                    .unwrap_or_default();
                let layout = Beside { sessions: show_sessions, changes: show_changes, branches };
                view.claude.update(cx, |panel, cx| panel.set_layout(true, layout, cx));
                view.files.read(cx).commit_panel().update(cx, |commit, cx| commit.set_beside(Some(view.claude.clone()), cx));
                let content = if beside {
                    // Editor | conversation, half each until the (invisible) handle in the gap
                    // between them is dragged; the split then keeps its proportions as the
                    // window resizes, and for the next time the editor shows here (also after a restart).
                    let split_width = if show_sessions { body_width - sessions::sessions_width() - theme::gap() } else { body_width };
                    let conversation_width = self.state.agentic_share().map(|share| split_width * share);
                    let island = div().size_full().bg(theme::panel()).rounded(theme::radius_panel()).overflow_hidden();
                    let no_handle = std::rc::Rc::new(|_: &_, _: &mut Window, _: &mut App| Some(div().into_any_element()));
                    let columns = h_resizable("agentic-columns")
                        .with_state(&self.agentic_columns)
                        .with_handle_appearance(no_handle)
                        .child(
                            resizable_panel()
                                .size_range(px(360.) * across..Pixels::MAX)
                                .child(div().size_full().pr(half).child(island.child(cached(&view.editor, window)))),
                        )
                        .child(
                            resizable_panel()
                                .size_range(px(320.) * across + half..Pixels::MAX)
                                .when_some(conversation_width, |panel, width| panel.size(width))
                                .child(div().size_full().pl(half).child(cached(&view.claude, window))),
                        );
                    div().flex_1().min_w_0().h_full().overflow_hidden().child(columns)
                } else {
                    div().flex_1().min_w_0().h_full().child(cached(&view.claude, window))
                };
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .gap(theme::gap())
                    .when(show_sessions, |row| row.child(self.render_sessions(window, cx)))
                    .child(content)
                    .when(show_changes, |row| row.children(self.render_changes(cx)))
                    .into_any_element()
            }
            Some((view, (files, claude, terminal))) => {
                view.claude.update(cx, |panel, cx| panel.set_layout(false, Beside::default(), cx));
                view.files.read(cx).commit_panel().update(cx, |commit, cx| commit.set_beside(None, cx));
                let island = || div().size_full().bg(theme::panel()).rounded(theme::radius_panel()).overflow_hidden();
                // The appearance paints an empty element: returning `None` would fall back to
                // base's built-in hairline. The drag band itself stays.
                let no_handle = || std::rc::Rc::new(|_: &_, _: &mut Window, _: &mut App| Some(div().into_any_element()));
                // Files | editor | Claude, with the terminal under all three at the full width.
                // Files is fixed: resizing Claude (or the window) gives or takes the width from
                // the editor alone, and only its own handle changes it.
                let work_columns = h_resizable("work-columns")
                    .with_state(&self.work_columns)
                    .with_handle_appearance(no_handle())
                    .child(
                        slid(resizable_panel().size(files_width).fixed(), &files, files_min, files_max)
                            .ml(files.margin())
                            .child(div().relative().size_full().pr(half).child(access::area("area-files", "Files and changes", &self.areas.files, island().child(cached(&view.files, window)), window)).child(files.measure(false))),
                    )
                    .child(
                        resizable_panel()
                            .size_range(editor_min..Pixels::MAX)
                            .child(div().size_full().pl(half).child(access::area("area-editor", "Editor", &self.areas.editor, island().child(cached(&view.editor, window)), window))),
                    );
                // The containers of the splits clip: a sliding panel moves out over their edge.
                let columns = h_resizable("columns")
                    .with_state(&self.columns)
                    .with_handle_appearance(no_handle())
                    .child(resizable_panel().size_range(px(520.) * across..Pixels::MAX).child(div().size_full().pr(half).overflow_hidden().child(work_columns)))
                    .child(
                        slid(resizable_panel().size(claude_width), &claude, claude_min, Pixels::MAX)
                            .mr(claude.margin())
                            .child(div().relative().size_full().pl(half).child(access::area("area-claude", "Conversation", &self.areas.claude, island().child(cached(&view.claude, window)), window)).child(claude.measure(false))),
                    );
                let rows = v_resizable("rows")
                    .with_state(&self.rows)
                    .with_handle_appearance(no_handle())
                    .child(
                        resizable_panel()
                            .size_range(px(160.) * down..Pixels::MAX)
                            .child(div().size_full().overflow_hidden().when(terminal.visible(), |top| top.pb(half)).child(columns)),
                    )
                    .child(
                        slid(resizable_panel().size(px(self.state.terminal_height()) + half), &terminal, (px(AppState::MIN_TERMINAL_HEIGHT) + half) * down, Pixels::MAX)
                            .mb(terminal.margin())
                            .child(
                                div()
                                    .relative()
                                    .size_full()
                                    .pt(half)
                                    .child(match self.bottom {
                                        BottomTool::Terminal => access::area("area-bottom", "Terminal", &self.areas.bottom, island().child(cached(&view.terminal, window)), window),
                                        BottomTool::Git => access::area("area-bottom", "Git log", &self.areas.bottom, island().child(cached(&view.git, window)), window),
                                    })
                                    .child(terminal.measure(true)),
                            ),
                    );
                div().flex_1().min_w_0().h_full().overflow_hidden().child(rows).into_any_element()
            }
            None if self.loaded => self.render_welcome(cx),
            None => crate::ui::loading_area("Loading workspaces…").h_full().rounded(theme::radius_panel()).bg(theme::panel()).into_any_element(),
        };

        div()
            .id("shell")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::ground())
            .text_color(theme::text())
            .font_family(cx.theme().font_family.clone())
            .text_size(theme::font_size())
            .line_height(px(18.))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" && this.menu.is_some() {
                    this.close_menu(cx);
                    cx.stop_propagation();
                }
            }))
            .on_key_down(|event: &KeyDownEvent, window, cx| {
                let keys = &event.keystroke;
                if keys.key == "f10" && keys.modifiers == Modifiers::shift() && access::open_menu(window, cx) {
                    cx.stop_propagation();
                }
            })
            .child(self.render_title_bar(window, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .gap(theme::gap())
                    .px(theme::gap())
                    .pb(theme::gap())
                    .child(self.render_rail(cx))
                    .child(body),
            )
            .children(self.render_rail_card(cx))
            .children(self.render_chats(window, cx))
            .when(self.menu == Some(Menu::AllWorkspaces), |shell| shell.child(self.render_all_workspaces(window, cx)))
            .when_some(self.menu, |shell, menu| match menu {
                Menu::RailContext { rail, at } => shell.children(self.render_rail_menu(rail, at, cx)),
                _ => shell,
            })
            .children(self.render_cards(window, cx))
            .when(access::screen_reader(window), |shell| shell.child(access::announce("shell-said", self.said.clone())))
    }
}

#[cfg(test)]
mod tests {
    use super::Reloads;
    use std::path::PathBuf;

    #[test]
    fn an_older_reload_that_ends_last_does_not_count() {
        let folder = PathBuf::from("/elsewhere/notes");
        let mut reloads = Reloads::default();
        let activated = reloads.start(None);
        let opened = reloads.start(Some(folder.clone()));
        assert_eq!(reloads.finish(opened), Some(Some(folder)));
        assert_eq!(reloads.finish(activated), None);
    }

    #[test]
    fn a_later_reload_shows_the_folder_an_earlier_one_was_for() {
        let folder = PathBuf::from("/elsewhere/notes");
        let mut reloads = Reloads::default();
        let opened = reloads.start(Some(folder.clone()));
        let activated = reloads.start(None);
        assert_eq!(reloads.finish(opened), None);
        assert_eq!(reloads.finish(activated), Some(Some(folder)));
        // only once: the next reload leaves the user where they are
        let next = reloads.start(None);
        assert_eq!(reloads.finish(next), Some(None));
    }
}
