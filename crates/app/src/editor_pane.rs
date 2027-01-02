//! The editor panel of one ticket: a row of tabs and one code editor per open file, so unsaved
//! edits, the cursor and undo history survive switching tabs, tickets and workspaces.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::base::input::InputContextMenuCapabilities;
use gpui_kit::base::motion::{transition, Transition};
use gpui_kit::component::input::{
    Copy, Cut, Editor, EditorState, InputEvent, Paste, Position, SelectAll,
    ToggleCodeActions,
};
use gpui_kit::component::notification::Notification;
use crate::symbols::{self, Leads, Symbol};
use crate::toast::{Countdown as _, LONG, SHORT};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api;
use tandom_core::blame::{self, Blame};

use crate::theme::px;
use crate::file_tree::{moved_path, RepoRoot};
#[cfg(target_os = "macos")]
use crate::browser_panel::{BrowserEvent, BrowserPanel, FocusAddress};
use crate::image_view::ImageView;
use crate::markdown_preview::{self, MarkdownDoc, MdMode, PreviewAction, PREVIEW_DELAY};
use crate::scripts_bar::{self, ManifestScripts};
use crate::{assets, blame_column, file_icons, keys, theme, ui};
use crate::ui_state::{SavedView, TicketUi};

/// Which tab is shown: an open file, or a view tab (browser, preview, diff), which come after
/// the files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    File(usize),
    View(usize),
}

/// A tab by what it shows rather than by position, so it can be found again after other tabs
/// were closed.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TabId {
    File(PathBuf),
    View(SharedString),
}

/// Which tabs a "Close ..." row of a tab menu closes (here and in the terminal panel).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseWhich {
    Others,
    Left,
    Right,
    All,
}

impl CloseWhich {
    /// Whether the tab at `ix` closes when the tab at `anchor` was right-clicked.
    pub fn closes(self, ix: usize, anchor: usize) -> bool {
        match self {
            CloseWhich::Others => ix != anchor,
            CloseWhich::Left => ix < anchor,
            CloseWhich::Right => ix > anchor,
            CloseWhich::All => true,
        }
    }
}

/// The icon of a view tab.
#[derive(Clone)]
#[allow(dead_code)] // `File` is for previews of a file
pub enum TabIcon {
    /// A one-colour interface icon (`assets::ICON_*`).
    Glyph(&'static str),
    /// The file-type icon for this file name.
    File(SharedString),
    /// A picture the view supplies (a web page's favicon), read on every render; the glyph
    /// while it has none or it cannot be drawn.
    Image(TabImage, &'static str),
}

/// Reads a [`TabIcon::Image`]'s picture from its view.
pub type TabImage = Rc<dyn Fn(&App) -> Option<Arc<Image>>>;

impl TabIcon {
    fn render(&self, cx: &App) -> AnyElement {
        match self {
            TabIcon::Glyph(path) => ui::glyph(path, theme::icon_size(), theme::muted()).into_any_element(),
            TabIcon::File(name) => ui::file_icon(file_icons::for_file(name)).into_any_element(),
            TabIcon::Image(image, fallback) => match image(cx) {
                Some(image) => {
                    let fallback = *fallback;
                    img(image)
                        .size(theme::icon_size())
                        .flex_none()
                        .object_fit(ObjectFit::Contain)
                        .with_fallback(move || ui::glyph(fallback, theme::icon_size(), theme::muted()).into_any_element())
                        .into_any_element()
                }
                None => ui::glyph(fallback, theme::icon_size(), theme::muted()).into_any_element(),
            },
        }
    }
}

/// A tab that shows something other than a file editor: the in-app browser, a Markdown
/// preview, a diff. Made with [`EditorPane::open_view`].
struct ViewTab {
    /// Unique in the pane; opening the same key again shows the existing tab.
    key: SharedString,
    title: Box<dyn Fn(&App) -> SharedString>,
    icon: TabIcon,
    view: AnyView,
    focus: Option<FocusHandle>,
    _observe: Subscription,
}

pub enum EditorEvent {
    /// The set of tabs, the active tab or a modified mark changed.
    Changed,
    /// A file was written to disk.
    Saved,
    /// "Local History" in a tab's menu: the earlier versions of this file.
    ShowHistory(PathBuf),
    /// A Run button of a Markdown preview: type `commands` into a new terminal tab named
    /// `title`, started in `cwd`.
    RunInTerminal { cwd: PathBuf, title: String, commands: String },
    /// "Add to Claude" in a browser tab: attach these to the Claude input.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))] // the browser panel is macOS only
    AddToClaude(Vec<crate::claude_contract::Capture>),
    /// A name in the code was followed: to the one place it is defined, or to the list.
    Symbol(Symbol, Option<(PathBuf, (usize, usize))>),
    /// "Add to pull request…" above a recording.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))] // the browser panel is macOS only
    ShareVideo(PathBuf),
    /// A line of the blame column was clicked: its commit, and the file it is a line of.
    ShowCommit { path: PathBuf, hash: String },
}

/// When a file was last changed and how long it is: a refresh that finds the same skips reading it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    modified: std::time::SystemTime,
    len: u64,
}

impl FileStamp {
    /// `None` when the file is not there (or the system has no modification times).
    pub fn of(path: &Path) -> Option<FileStamp> {
        let meta = std::fs::metadata(path).ok()?;
        Some(FileStamp { modified: meta.modified().ok()?, len: meta.len() })
    }
}

/// The file of a tab with unsaved text was changed by another program: the tab keeps its text
/// and a bar above it asks what to do.
struct DiskChange {
    /// What the file holds now.
    text: String,
    /// The two sets of changes are on different lines, so one text can have both.
    mergeable: bool,
}

/// An answer to the bar of a [`DiskChange`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiskAnswer {
    /// The unsaved text with the changes from disk worked in.
    Merge,
    /// The text from disk; the unsaved text is dropped.
    Load,
    /// The unsaved text; saving it replaces what is on disk.
    Keep,
}

/// The blame column of a tab.
struct Blamed {
    /// `None` until it was read.
    blame: Option<Blame>,
    /// The text `blame` is of.
    text: SharedString,
    /// The read under way; another one replaces it.
    _read: Task<()>,
}

struct OpenFile {
    path: PathBuf,
    name: SharedString,
    repo: SharedString,
    rel: String,
    editor: Entity<EditorState>,
    modified: bool,
    /// The text as last read from or written to disk. Saving first checks that the file still
    /// holds it, so changes another program made meanwhile are not replaced unseen.
    on_disk: String,
    /// The file when `on_disk` was read; `None` until then and after a save (the next refresh reads it).
    stamp: Option<FileStamp>,
    /// The file was changed on disk while this tab has unsaved text.
    disk_change: Option<DiskChange>,
    /// The text is still being read from disk.
    loading: bool,
    /// The text is being written to disk; a second save waits for the next edit.
    saving: bool,
    /// Counts the saves, so a read of the file that began before one is not taken for news.
    saves: usize,
    /// Close the tab once the save that is under way is done.
    close_when_saved: bool,
    /// Why the file could not be read.
    error: Option<SharedString>,
    /// Where to put the cursor once the text is there (0-based line and column).
    jump: Option<(u32, u32)>,
    /// Markdown files: the preview and how the tab is shown.
    markdown: Option<MarkdownDoc>,
    /// `package.json` and `composer.json`: the scripts, for the row of Run buttons.
    scripts: Option<ManifestScripts>,
    /// Who changed each line, when that is shown.
    blamed: Option<Blamed>,
    _subscriptions: [Subscription; 3],
}

impl OpenFile {
    /// Nothing is lost when the tab goes with its file, and the file was there when it was opened.
    fn closes_when_deleted(&self) -> bool {
        !self.loading && !self.saving && !self.modified && (self.error.is_none() || self.stamp.is_some())
    }
}

pub struct EditorPane {
    repos: Vec<RepoRoot>,
    /// Some repo is a git repo (a plain folder may not be): the empty editor offers Commit.
    has_git: bool,
    tabs: Vec<OpenFile>,
    views: Vec<ViewTab>,
    active: Option<Tab>,
    tab_scroll: ScrollHandle,
    /// Where each tab was drawn in the last frame (window coordinates), for the underline that
    /// slides to the active tab.
    tab_bounds: Rc<RefCell<Vec<Bounds<Pixels>>>>,
    /// The list of every tab, opened from the chevron at the end of an overflowing tab row.
    tab_list_open: bool,
    /// The menu of the + after the tabs (New File, New Browser Tab).
    add_menu_open: bool,
    /// The right-click menu of a tab, and where it was opened.
    tab_menu: Option<(TabId, Point<Pixels>)>,
    /// The right-click menu inside an editor, drawn like the other menus instead of the
    /// platform's own (which follows the system appearance, not Tandom's).
    text_menu: Option<TextMenu>,
    /// The right-click menu of a web link in a Markdown preview: the address, and where.
    link_menu: Option<(String, Point<Pixels>)>,
    /// Files whose tabs were closed, most recent last, for "Reopen Closed Tab".
    closed: Vec<PathBuf>,
    /// The files that were on screen, the last one first, open or not ("Recent Files").
    recent: Vec<PathBuf>,
    /// Numbers the browser tabs, so each gets its own key.
    #[cfg(target_os = "macos")]
    next_browser: u32,
    /// The workspace folder and the worktree, for the history of the browser tabs.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    place: Option<(PathBuf, PathBuf)>,
    /// The browser tabs an agent opened, by number: the only ones it may close.
    #[cfg(target_os = "macos")]
    agent_browsers: Vec<u32>,
    /// Editor / Split / Preview per Markdown file, for this session (kept when its tab closes).
    md_modes: HashMap<PathBuf, MdMode>,
    /// Where the Markdown previews put their clicks; made with the first Markdown tab.
    preview_actions: Option<async_channel::Sender<PreviewAction>>,
    _preview_actions: Option<Task<()>>,
    /// Saves the edited tabs once nothing was typed for [`AUTOSAVE_IDLE`]; every edit starts it over.
    autosave: Option<Task<()>>,
    /// The definition of a name being looked up.
    lookup: Option<Task<()>>,
}

/// The right-click menu inside an editor: which editor, where, and what it can do then.
struct TextMenu {
    editor: Entity<EditorState>,
    at: Point<Pixels>,
    can: InputContextMenuCapabilities,
}

/// Edited tabs are saved once nothing was typed for this long, as in PhpStorm. They are also
/// saved when the editor loses the keyboard (a click in the terminal or the Claude panel),
/// when the window is left, when their tab closes, and before git works with the files.
const AUTOSAVE_IDLE: Duration = Duration::from_secs(15);

/// A file that is gone is looked for again after this long, before its tab closes.
const DELETED_RECHECK: Duration = Duration::from_millis(500);

/// Who asked for a save.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SaveBy {
    /// The user (⌘S, a tab that closes): a file that changed on disk meanwhile is asked about.
    User,
    /// The user, after being asked: replace what is on disk.
    Overwrite,
    /// Autosave: a file that changed on disk meanwhile is left alone, and the tab gets the bar
    /// of a [`DiskChange`].
    Auto,
}

/// How many closed files "Reopen Closed Tab" remembers.
const CLOSED_HISTORY: usize = 30;

/// How many files "Recent Files" lists.
const RECENT_FILES: usize = 50;

/// The blame is read again once nothing was typed for this long.
const BLAME_DELAY: Duration = Duration::from_millis(400);

/// How long the active tab's underline takes to slide to another tab.
const UNDERLINE_SLIDE: Duration = Duration::from_millis(180);

impl EventEmitter<EditorEvent> for EditorPane {}

/// Only one of the pane's menus is open at a time: closing closes whichever it is.
impl ui::MenuOwner for EditorPane {
    fn close_menu(&mut self) {
        self.add_menu_open = false;
        self.tab_menu = None;
        self.text_menu = None;
        self.link_menu = None;
    }
}

impl EditorPane {
    pub fn set_has_git(&mut self, has_git: bool, cx: &mut Context<Self>) {
        if self.has_git != has_git {
            self.has_git = has_git;
            cx.notify();
        }
    }

    pub fn new(repos: Vec<RepoRoot>) -> Self {
        EditorPane {
            repos,
            has_git: true,
            tabs: Vec::new(),
            views: Vec::new(),
            active: None,
            tab_scroll: ScrollHandle::new(),
            tab_bounds: Rc::default(),
            tab_list_open: false,
            add_menu_open: false,
            tab_menu: None,
            text_menu: None,
            link_menu: None,
            closed: Vec::new(),
            recent: Vec::new(),
            #[cfg(target_os = "macos")]
            next_browser: 0,
            place: None,
            #[cfg(target_os = "macos")]
            agent_browsers: Vec::new(),
            md_modes: HashMap::new(),
            preview_actions: None,
            _preview_actions: None,
            autosave: None,
            lookup: None,
        }
    }

    /// Whose browser tabs these are: they note and offer the pages of the workspace at `root`.
    pub fn in_worktree(mut self, root: &Path, worktree: &Path) -> Self {
        self.place = Some((root.to_path_buf(), worktree.to_path_buf()));
        self
    }

    /// The ticket's repos changed (Edit workspace): tabs opened from now on are placed in these.
    pub fn set_repos(&mut self, repos: Vec<RepoRoot>) {
        self.repos = repos;
    }

    fn roots(&self) -> Vec<PathBuf> {
        self.repos.iter().map(|repo| repo.dir.clone()).collect()
    }

    fn follow(&mut self, symbol: Symbol, leads: Leads, cx: &mut Context<Self>) {
        let to = match leads {
            Leads::To(path, at) => Some((path, at)),
            Leads::ToList => None,
        };
        cx.emit(EditorEvent::Symbol(symbol, to));
    }

    /// Go to Definition, or Find Usages, of the name at the cursor of the active tab: a file, or
    /// a diff with the keyboard.
    pub fn look_up_symbol(&mut self, usages: bool, window: &Window, cx: &mut Context<Self>) {
        let symbol = match self.active {
            Some(Tab::File(ix)) => self.tabs.get(ix).and_then(|tab| Symbol::at_cursor(&tab.editor, &tab.path, cx)),
            Some(Tab::View(ix)) => self
                .views
                .get(ix)
                .and_then(|tab| tab.view.clone().downcast::<crate::diff_view::DiffView>().ok())
                .and_then(|diff| diff.read(cx).symbol_at_cursor(window, cx)),
            None => None,
        };
        let Some(symbol) = symbol else {
            return;
        };
        if usages {
            self.follow(symbol, Leads::ToList, cx);
            return;
        }
        let found = symbols::definitions(symbol.clone(), self.roots(), cx);
        self.lookup = Some(cx.spawn(async move |this, cx| {
            let leads = symbol.leads(&found.await);
            this.update(cx, |this, cx| this.follow(symbol, leads, cx)).ok();
        }));
    }

    /// The file of the active tab; `None` when it shows something else.
    pub fn active_file(&self) -> Option<PathBuf> {
        let Some(Tab::File(ix)) = self.active else { return None };
        self.tabs.get(ix).map(|tab| tab.path.clone())
    }

    /// The tab in front, in words: the path of its file, else its title.
    pub fn active_in_words(&self, cx: &App) -> Option<String> {
        match self.active? {
            Tab::File(ix) => self.tabs.get(ix).map(|tab| tab.path.display().to_string()),
            Tab::View(ix) => self.views.get(ix).map(|view| format!("\"{}\"", (view.title)(cx))),
        }
    }

    /// The tabs after the files that come back at the next start (web pages, pictures, PDFs and videos;
    /// not diffs and the like, which are of the moment), and which of them is shown.
    pub fn views_to_keep(&self, cx: &App) -> (Vec<SavedView>, Option<usize>) {
        let (mut views, mut shown) = (Vec::new(), None);
        for (ix, tab) in self.views.iter().enumerate() {
            let Some(view) = Self::view_to_keep(tab, cx) else {
                continue;
            };
            if self.active == Some(Tab::View(ix)) {
                shown = Some(views.len());
            }
            views.push(view);
        }
        (views, shown)
    }

    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))] // the browser panel is macOS only
    fn view_to_keep(tab: &ViewTab, cx: &App) -> Option<SavedView> {
        if let Some(path) = file_of_view(&tab.key) {
            return Some(SavedView::File(path.into()));
        }
        #[cfg(target_os = "macos")]
        if tab.key.starts_with("browser-") {
            let browser = tab.view.clone().downcast::<BrowserPanel>().ok()?;
            return browser.read(cx).url_to_keep(cx).map(SavedView::Page);
        }
        None
    }

    /// Opens the tabs of the last run. The keyboard focus stays where it is. Pages load when
    /// their tab is first shown; files that are gone are skipped.
    pub fn restore(&mut self, saved: &TicketUi, window: &mut Window, cx: &mut Context<Self>) {
        for file in saved.files.iter().filter(|file| file.exists()) {
            self.open(file.clone(), None, false, window, cx);
        }
        let mut front = self.active.and_then(|tab| self.tab_id(tab));
        for (ix, view) in saved.views.iter().enumerate() {
            let opened = match view {
                SavedView::File(path) if path.exists() => {
                    self.open(path.clone(), None, false, window, cx);
                    true
                }
                SavedView::File(_) => false,
                #[cfg(target_os = "macos")]
                SavedView::Page(url) => {
                    let browser = cx.new(|cx| BrowserPanel::new(window, cx));
                    browser.update(cx, |browser, cx| browser.restore(url.clone(), window, cx));
                    self.add_browser_tab(browser, false, window, cx);
                    true
                }
                #[cfg(not(target_os = "macos"))]
                SavedView::Page(_) => false,
            };
            if opened && (saved.active_view == Some(ix) || front.is_none()) {
                front = self.active.and_then(|tab| self.tab_id(tab));
            }
        }
        if let Some(tab) = front.and_then(|id| self.find_tab(&id)) {
            self.activate_tab(tab, false, window, cx);
        }
        if let Some(active) = &saved.active {
            self.activate_path(active, window, cx);
        }
        // Opening the tabs one by one is not looking at them.
        if !saved.recent.is_empty() {
            self.recent = saved.recent.clone();
            self.note_recent();
        }
    }

    /// The file on screen: of an editor, or a picture, PDF or video.
    fn shown_file(&self) -> Option<PathBuf> {
        match self.active? {
            Tab::File(ix) => self.tabs.get(ix).map(|tab| tab.path.clone()),
            Tab::View(ix) => self.views.get(ix).and_then(|tab| file_of_view(&tab.key)).map(Path::to_path_buf),
        }
    }

    /// The file on screen is now the most recent one.
    fn note_recent(&mut self) {
        if let Some(path) = self.shown_file() {
            self.recent.retain(|recent| *recent != path);
            self.recent.insert(0, path);
            self.recent.truncate(RECENT_FILES);
        }
    }

    /// The files that were on screen, the last one first.
    pub fn recent(&self) -> &[PathBuf] {
        &self.recent
    }

    /// [`Self::recent`] to go to: not the file that is on screen, nor files that are gone.
    pub fn recent_elsewhere(&self) -> Vec<PathBuf> {
        let shown = self.shown_file();
        self.recent.iter().filter(|path| Some(*path) != shown.as_ref() && path.is_file()).cloned().collect()
    }

    pub fn open_paths(&self) -> Vec<PathBuf> {
        self.tabs.iter().map(|t| t.path.clone()).collect()
    }

    pub fn has_modified(&self) -> bool {
        self.tabs.iter().any(|t| t.modified)
    }

    /// Path and text of every tab with unsaved changes.
    pub fn unsaved(&self, cx: &App) -> Vec<(PathBuf, String)> {
        self.tabs.iter().filter(|t| t.modified).map(|t| (t.path.clone(), t.editor.read(cx).value().to_string())).collect()
    }

    /// Repo name and path inside it, for a file of this ticket.
    fn place(&self, path: &Path) -> (String, String) {
        for repo in &self.repos {
            if let Ok(rel) = path.strip_prefix(&repo.dir) {
                return (repo.name.clone(), rel.to_string_lossy().replace('\\', "/"));
            }
        }
        (String::new(), path.to_string_lossy().into_owned())
    }

    // ----- blame -------------------------------------------------------------------------------

    /// Shows or hides who changed each line, in the file on screen.
    pub fn toggle_blame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Tab::File(ix)) = self.active else { return };
        let Some(tab) = self.tabs.get_mut(ix).filter(|tab| !tab.loading && tab.error.is_none()) else { return };
        if tab.blamed.take().is_none() {
            let editor = tab.editor.clone();
            tab.blamed = Some(Blamed { blame: None, text: editor.read(cx).value(), _read: Task::ready(()) });
            // It is about the text, which a preview does not show.
            if tab.markdown.as_ref().is_some_and(|doc| !doc.mode.shows_editor()) {
                self.set_md_mode(ix, MdMode::Split, false, window, cx);
            }
            self.read_blame(&editor, Duration::ZERO, window, cx);
        }
        cx.notify();
    }

    /// The commits of `repos` moved (all of them when empty): what is committed may differ now.
    pub fn refresh_blame(&mut self, repos: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        let of = |tab: &&OpenFile| tab.blamed.is_some() && (repos.is_empty() || repos.iter().any(|repo| tab.path.starts_with(repo)));
        let editors: Vec<Entity<EditorState>> = self.tabs.iter().filter(of).map(|tab| tab.editor.clone()).collect();
        for editor in editors {
            self.read_blame(&editor, Duration::ZERO, window, cx);
        }
    }

    /// Reads the blame of the tab with `editor` after `delay`. Only a first read that fails is told
    /// about, and hides the column; after that the one from before stays.
    fn read_blame(&mut self, editor: &Entity<EditorState>, delay: Duration, window: &mut Window, cx: &mut Context<Self>) {
        let id = editor.entity_id();
        let Some(tab) = self.tabs.iter().find(|tab| tab.editor.entity_id() == id) else { return };
        let repo = self.repos.iter().filter(|repo| tab.path.starts_with(&repo.dir)).max_by_key(|repo| repo.dir.components().count());
        let place = repo.and_then(|repo| Some((repo.dir.clone(), tab.path.strip_prefix(&repo.dir).ok()?.to_string_lossy().replace('\\', "/"))));
        let text = editor.read(cx).value();
        let read = cx.spawn_in(window, async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let read = cx
                .background_spawn(async move {
                    let (repo, path) = place.ok_or("This file is not in a repository of the worktree.")?;
                    blame::read(&repo, &path, &text)
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                let Some(tab) = this.tabs.iter_mut().find(|tab| tab.editor.entity_id() == id) else { return };
                let Some(blamed) = tab.blamed.as_mut() else { return };
                match read {
                    Ok(blame) => blamed.blame = Some(blame),
                    Err(message) if blamed.blame.is_none() => {
                        tab.blamed = None;
                        window.push_notification(Notification::warning(message).closes_after(SHORT), cx);
                    }
                    Err(_) => {}
                }
                cx.notify();
            })
            .ok();
        });
        if let Some(blamed) = self.tabs.iter_mut().find(|tab| tab.editor.entity_id() == id).and_then(|tab| tab.blamed.as_mut()) {
            blamed._read = read;
        }
    }

    fn attach_symbols(&self, editor: &Entity<EditorState>, path: PathBuf, cx: &mut Context<Self>) {
        let pane = cx.weak_entity();
        symbols::attach(editor, path, self.roots(), move |symbol, leads, _, cx| {
            pane.update(cx, |this, cx| this.follow(symbol, leads, cx)).ok();
        }, cx);
    }

    /// Files or folders were moved (from, to): their tabs show, and save to, the new place. Unsaved
    /// text stays as it is.
    pub fn files_moved(&mut self, moves: &[(PathBuf, PathBuf)], window: &mut Window, cx: &mut Context<Self>) {
        let front = self.active.and_then(|tab| self.tab_id(tab));
        for ix in 0..self.tabs.len() {
            let Some(path) = moved_path(&self.tabs[ix].path, moves) else { continue };
            let (repo, rel) = self.place(&path);
            self.attach_symbols(&self.tabs[ix].editor.clone(), path.clone(), cx);
            let tab = &mut self.tabs[ix];
            // Which package manager runs the scripts goes by the folder.
            tab.scripts = ManifestScripts::of(&path);
            if let Some(scripts) = tab.scripts.as_mut() {
                scripts.set_text(tab.editor.read(cx).value().as_ref());
            }
            (tab.path, tab.repo, tab.rel) = (path, repo.into(), rel);
        }
        for path in self.closed.iter_mut().chain(&mut self.recent) {
            if let Some(to) = moved_path(path, moves) {
                *path = to;
            }
        }
        self.md_modes = self.md_modes.drain().map(|(path, mode)| (moved_path(&path, moves).unwrap_or(path), mode)).collect();
        // Pictures, PDFs and videos are read from their path: open them again.
        let shown = |key: &str| file_of_view(key).and_then(|path| moved_path(path, moves));
        let again: Vec<(SharedString, PathBuf)> = self.views.iter().filter_map(|v| Some((v.key.clone(), shown(&v.key)?))).collect();
        if !again.is_empty() {
            self.views.retain(|v| !again.iter().any(|(key, _)| *key == v.key));
            self.active = None;
        }
        let mut front_view = None;
        for (key, path) in again {
            self.open(path, None, false, window, cx);
            if front == Some(TabId::View(key)) {
                front_view = self.active;
            }
        }
        let front = front.map(|id| match id {
            TabId::File(path) => TabId::File(moved_path(&path, moves).unwrap_or(path)),
            view => view,
        });
        if let Some(tab) = front_view.or_else(|| front.and_then(|id| self.find_tab(&id))) {
            self.activate_tab(tab, false, window, cx);
        }
        cx.emit(EditorEvent::Changed);
        cx.notify();
    }

    /// Files or folders were deleted in the file tree: their tabs close. Unsaved text can be found
    /// again in the local history.
    pub fn files_deleted(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        let deleted = |path: &Path| paths.iter().any(|gone| path.starts_with(gone));
        let mut ids = Vec::new();
        for tab in self.tabs.iter().filter(|t| deleted(&t.path)) {
            if tab.modified {
                let (path, mine) = (tab.path.clone(), tab.editor.read(cx).value().to_string());
                cx.background_spawn(async move { api::history_record(&path, None, &mine, api::HistoryOrigin::Dropped) }).detach();
            }
            ids.push(TabId::File(tab.path.clone()));
        }
        ids.extend(self.views.iter().filter(|v| file_of_view(&v.key).is_some_and(deleted)).map(|v| TabId::View(v.key.clone())));
        self.remove_gone_tabs(&ids, window, cx);
    }

    /// Closes the tabs whose file another program deleted (Claude, git, Finder). A tab with unsaved
    /// text stays: that text is nowhere else. So does a file that could not be found when it was
    /// opened: its tab says so.
    fn close_deleted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let files = self.tabs.iter().filter(|t| t.closes_when_deleted()).map(|t| (TabId::File(t.path.clone()), t.path.clone()));
        let views = self.views.iter().filter_map(|v| Some((TabId::View(v.key.clone()), file_of_view(&v.key)?.to_path_buf())));
        let shown: Vec<(TabId, PathBuf)> = files.chain(views).collect();
        if shown.is_empty() {
            return;
        }
        let roots = self.roots();
        cx.spawn_in(window, async move |this, cx| {
            let gone = move |tabs: Vec<(TabId, PathBuf)>| {
                tabs.into_iter().filter(|(_, path)| is_deleted(path, &roots)).collect::<Vec<_>>()
            };
            let look = gone.clone();
            let first = cx.background_spawn(async move { look(shown) }).await;
            if first.is_empty() {
                return;
            }
            // Some programs save by removing the file and writing it again: look twice.
            cx.background_executor().timer(DELETED_RECHECK).await;
            let gone = cx.background_spawn(async move { gone(first) }).await;
            this.update_in(cx, |this, window, cx| {
                let ids: Vec<TabId> = gone
                    .into_iter()
                    .map(|(id, _)| id)
                    // Typed in or saved meanwhile.
                    .filter(|id| match this.find_tab(id) {
                        Some(Tab::File(ix)) => this.tabs[ix].closes_when_deleted(),
                        tab => tab.is_some(),
                    })
                    .collect();
                this.remove_gone_tabs(&ids, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Drops tabs of deleted files. The keyboard goes to the next tab only when it was in one of
    /// them: the user may be typing in the terminal or to Claude.
    fn remove_gone_tabs(&mut self, ids: &[TabId], window: &mut Window, cx: &mut Context<Self>) {
        let focused = ids.iter().filter_map(|id| self.find_tab(id)).any(|tab| match tab {
            Tab::File(ix) => {
                let tab = &self.tabs[ix];
                tab.editor.read(cx).focus_handle(cx).contains_focused(window, cx)
                    || tab.markdown.as_ref().is_some_and(|doc| doc.state.read(cx).focus_handle().contains_focused(window, cx))
            }
            Tab::View(ix) => self.views[ix].focus.as_ref().is_some_and(|focus| focus.contains_focused(window, cx)),
        });
        self.drop_tabs(ids, None, cx);
        if focused {
            self.focus_active(window, cx);
        }
    }

    /// Shows `path` in a tab (opening it when needed) and, with `at`, puts the cursor on that
    /// 1-based line and column. `focus` moves keyboard focus into the editor.
    pub fn open(&mut self, path: PathBuf, at: Option<(usize, usize)>, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let jump = at.map(|(line, column)| (line.saturating_sub(1) as u32, column.saturating_sub(1) as u32));
        if let Some(ix) = self.tabs.iter().position(|t| t.path == path) {
            // A search hit must be visible: a preview-only tab shows the text next to it.
            if jump.is_some() && self.tabs[ix].markdown.as_ref().is_some_and(|doc| doc.mode == MdMode::Preview) {
                self.set_md_mode(ix, MdMode::Split, false, window, cx);
            }
            self.activate(ix, focus, window, cx);
            if let Some(jump) = jump {
                if self.tabs[ix].loading {
                    self.tabs[ix].jump = Some(jump);
                } else {
                    Self::jump_to(&self.tabs[ix].editor, jump, window, cx);
                }
            }
            return;
        }

        // A PDF is shown, not edited: WebKit's own viewer, in a browser tab of its own.
        #[cfg(target_os = "macos")]
        if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("pdf")) {
            self.open_pdf(path, focus, window, cx);
            return;
        }

        // A video is played, in WebKit's own player.
        #[cfg(target_os = "macos")]
        if api::is_video(&path) {
            self.open_video(path, focus, window, cx);
            return;
        }

        // A picture is shown, not edited.
        if api::is_image(&path) {
            self.open_image(path, focus, window, cx);
            return;
        }

        let language = api::language_for(&path);
        let editor = cx.new(|cx| {
            EditorState::new(window, cx).language(language).line_number(true).soft_wrap(false).indent_guides(true)
        });
        editor.update(cx, |editor, _| editor.set_scrollbar_renderer(Some(ui::editor_scrollbars())));
        self.attach_symbols(&editor, path.clone(), cx);
        let subscription = cx.subscribe_in(&editor, window, |this, editor, event: &InputEvent, window, cx| {
            if !matches!(event, InputEvent::Change) {
                return;
            }
            let Some(tab) = this.tabs.iter_mut().find(|t| t.editor == *editor) else {
                return;
            };
            if tab.markdown.is_some() {
                Self::schedule_preview(tab, cx);
            }
            if let Some(blamed) = tab.blamed.as_mut() {
                let text = editor.read(cx).value();
                if let Some(blame) = blamed.blame.as_mut() {
                    blame.edited(&blamed.text, &text);
                }
                blamed.text = text;
                this.read_blame(editor, BLAME_DELAY, window, cx);
            }
            let Some(tab) = this.tabs.iter_mut().find(|t| t.editor == *editor) else {
                return;
            };
            if let Some(scripts) = tab.scripts.as_mut() {
                scripts.set_text(editor.read(cx).value().as_ref());
                cx.notify();
            }
            if tab.loading {
                return;
            }
            if !tab.modified {
                tab.modified = true;
                cx.emit(EditorEvent::Changed);
                cx.notify();
            }
            this.autosave = Some(cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(AUTOSAVE_IDLE).await;
                this.update_in(cx, |this, window, cx| this.save_all(window, cx)).ok();
            }));
        });
        // The keyboard went elsewhere (the terminal, Claude, another tab): autosave.
        let blurred = editor.downgrade();
        let blur = cx.on_blur(&editor.read(cx).focus_handle(cx), window, move |this, window, cx| {
            if let Some(ix) = this.tabs.iter().position(|t| t.editor.entity_id() == blurred.entity_id() && t.modified && t.disk_change.is_none()) {
                this.save(ix, false, SaveBy::Auto, window, cx);
            }
        });
        // The bar under the code says where the cursor is.
        let mut at = editor.read(cx).cursor_position();
        let moved = cx.observe(&editor, move |_, editor, cx| {
            let now = editor.read(cx).cursor_position();
            if now != at {
                at = now;
                cx.notify();
            }
        });
        // Markdown: the mode it had in this session; else Preview (a README is opened to be
        // read), or Split when opened at a search hit.
        let markdown = (language == "markdown").then(|| {
            self.ensure_preview_actions(window, cx);
            let default = if jump.is_some() { MdMode::Split } else { MdMode::Preview };
            MarkdownDoc::new(self.md_modes.get(&path).copied().unwrap_or(default), cx)
        });
        let (repo, rel) = self.place(&path);
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| rel.clone());
        self.tabs.push(OpenFile {
            path: path.clone(),
            name: name.into(),
            repo: repo.into(),
            rel,
            editor,
            modified: false,
            on_disk: String::new(),
            stamp: None,
            disk_change: None,
            loading: true,
            saving: false,
            saves: 0,
            close_when_saved: false,
            error: None,
            jump,
            markdown,
            scripts: ManifestScripts::of(&path),
            blamed: None,
            _subscriptions: [subscription, blur, moved],
        });
        let ix = self.tabs.len() - 1;
        self.activate(ix, focus, window, cx);

        // Found again by its editor: the file can be moved meanwhile.
        let editor = self.tabs[ix].editor.entity_id();
        cx.spawn_in(window, async move |this, cx| {
            let read_path = path;
            let (result, stamp) = cx.background_spawn(async move {
                // Before reading: a write in between is seen by the next refresh.
                let stamp = FileStamp::of(&read_path);
                (api::read_text(&read_path), stamp)
            })
            .await;
            this.update_in(cx, |this, window, cx| {
                let Some(tab) = this.tabs.iter_mut().find(|t| t.editor.entity_id() == editor) else {
                    return;
                };
                match result {
                    Ok(text) => {
                        tab.on_disk = text.clone();
                        tab.stamp = stamp;
                        if let Some(doc) = tab.markdown.as_mut() {
                            doc.set_text(&text, cx);
                        }
                        if let Some(scripts) = tab.scripts.as_mut() {
                            scripts.set_text(&text);
                        }
                        tab.editor.update(cx, |editor, cx| editor.set_value(text, window, cx));
                        if let Some(jump) = tab.jump.take() {
                            Self::jump_to(&tab.editor, jump, window, cx);
                        }
                    }
                    Err(message) => {
                        tab.error = Some(message.into());
                        tab.stamp = stamp;
                    }
                }
                tab.loading = false;
                tab.modified = false;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Puts the cursor there. Setting it takes the keyboard focus, which is given back: whoever
    /// opens the file decides about that ([`Self::activate`]).
    fn jump_to(editor: &Entity<EditorState>, (line, character): (u32, u32), window: &mut Window, cx: &mut App) {
        let focused = window.focused(cx);
        editor.update(cx, |editor, cx| editor.set_cursor_position(Position { line, character }, window, cx));
        match focused {
            Some(focused) => focused.focus(window, cx),
            None => window.blur(cx),
        }
    }

    fn activate(&mut self, ix: usize, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        self.active = Some(Tab::File(ix));
        self.note_recent();
        self.tab_list_open = false;
        self.tab_scroll.scroll_to_item(ix);
        if focus {
            Self::focus_tab(&self.tabs[ix], window, cx);
        }
        cx.emit(EditorEvent::Changed);
        cx.notify();
    }

    /// Makes `path` the active tab if it is open (used when restoring a session).
    pub fn activate_path(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.tabs.iter().position(|t| t.path == path) {
            self.activate(ix, false, window, cx);
        }
    }

    pub fn focus_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.active {
            Some(Tab::File(ix)) => {
                if let Some(tab) = self.tabs.get(ix) {
                    Self::focus_tab(tab, window, cx);
                }
            }
            Some(Tab::View(ix)) => {
                if let Some(handle) = self.views.get(ix).and_then(|v| v.focus.clone()) {
                    handle.focus(window, cx);
                }
            }
            None => {}
        }
    }

    pub fn next_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.order();
        if order.len() < 2 {
            return;
        }
        let Some(pos) = self.active.and_then(|active| order.iter().position(|t| *t == active)) else {
            return;
        };
        self.activate_tab(order[(pos + 1) % order.len()], true, window, cx);
    }

    /// Writes the active tab to disk.
    pub fn save_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Tab::File(ix)) = self.active {
            self.save(ix, false, SaveBy::User, window, cx);
        }
    }

    /// Autosave: writes every tab with unsaved text to disk. A tab whose file was changed by
    /// another program is not written; it shows the bar that asks what to do.
    pub fn save_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.autosave = None;
        for ix in 0..self.tabs.len() {
            if self.tabs[ix].modified && self.tabs[ix].disk_change.is_none() {
                self.save(ix, false, SaveBy::Auto, window, cx);
            }
        }
    }

    /// [`Self::save_all`] that is done when it returns, for just before something reads the
    /// files (a commit, a merge). Tabs it could not write keep their unsaved mark.
    pub fn save_all_now(&mut self, cx: &mut Context<Self>) {
        let mut saved = false;
        for tab in self.tabs.iter_mut().filter(|t| t.modified && !t.loading && t.error.is_none() && t.disk_change.is_none()) {
            let text = tab.editor.read(cx).value().to_string();
            if let Ok(true) = api::save_text(&tab.path, &tab.on_disk, &text, false) {
                tab.modified = false;
                tab.on_disk = text;
                tab.stamp = None;
                tab.saves += 1;
                saved = true;
            }
        }
        if saved {
            cx.emit(EditorEvent::Saved);
            cx.emit(EditorEvent::Changed);
            cx.notify();
        }
    }

    /// Writes a tab to disk. When another program changed the file since it was read or saved
    /// here, nothing is written: the user is asked (or, for an autosave, shown the bar of a
    /// [`DiskChange`]).
    fn save(&mut self, ix: usize, close_after: bool, by: SaveBy, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(ix) else {
            return;
        };
        if tab.loading || tab.error.is_some() {
            return;
        }
        if tab.saving {
            // What was typed since is saved by the next autosave.
            tab.close_when_saved |= close_after;
            return;
        }
        tab.saving = true;
        tab.saves += 1;
        tab.close_when_saved = close_after;
        let path = tab.path.clone();
        let text = tab.editor.read(cx).value().to_string();
        let expected = tab.on_disk.clone();
        // Found again by its editor: the file can be moved meanwhile.
        let editor = tab.editor.entity_id();
        cx.spawn_in(window, async move |this, cx| {
            let written = text.clone();
            // Ok(false): the file was changed on disk and nothing was written.
            let result = cx
                .background_spawn(async move { api::save_text(&path, &expected, &text, by == SaveBy::Overwrite) })
                .await;
            this.update_in(cx, |this, window, cx| {
                let Some(ix) = this.tabs.iter().position(|t| t.editor.entity_id() == editor) else {
                    return;
                };
                this.tabs[ix].saving = false;
                let close = std::mem::take(&mut this.tabs[ix].close_when_saved);
                match result {
                    Ok(false) if by == SaveBy::Auto => this.reload_from_disk(window, cx),
                    Ok(false) => {
                        let path = this.tabs[ix].path.clone();
                        this.ask_overwrite(&path, close, window, cx)
                    }
                    Ok(true) => {
                        // Typed while the file was being written: that is not on disk yet.
                        let still_modified = this.tabs[ix].editor.read(cx).value().as_ref() != written.as_str();
                        this.tabs[ix].modified = still_modified;
                        this.tabs[ix].on_disk = written;
                        this.tabs[ix].stamp = None;
                        this.tabs[ix].disk_change = None;
                        if close && !still_modified {
                            this.remove(ix, window, cx);
                        }
                        cx.emit(EditorEvent::Saved);
                        cx.emit(EditorEvent::Changed);
                    }
                    Err(message) => window.push_notification(Notification::error(message).closes_after(LONG), cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The file of a tab was changed by another program (Claude, git, an IDE) and the tab has
    /// its own text: saving is the user's decision.
    fn ask_overwrite(&mut self, path: &Path, close_after: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.iter().find(|t| t.path == path) else {
            return;
        };
        let name = tab.name.clone();
        let path = path.to_path_buf();
        let pane = cx.entity();
        let text = format!(
            "{name} was changed by another program after it was opened here. Nothing was saved. \
             Overwriting replaces those changes with the text in this tab."
        );
        ui::confirm("File changed on disk", text, "save-conflict-cancel")
            .action("save-conflict-overwrite", "Overwrite", ui::ButtonKind::Danger, move |window, cx| {
                pane.update(cx, |pane, cx| {
                    if let Some(ix) = pane.tabs.iter().position(|t| t.path == path) {
                        pane.save(ix, close_after, SaveBy::Overwrite, window, cx);
                    }
                });
            })
            .open(window, cx);
    }

    pub fn close_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.active {
            Some(Tab::File(ix)) => self.close(ix, window, cx),
            Some(Tab::View(ix)) => self.remove_view(ix, window, cx),
            None => {}
        }
    }

    /// Closes a tab. Unsaved changes are saved first; it asks only when the file was changed
    /// on disk too, so one of the two texts has to go.
    fn close(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(ix) else {
            return;
        };
        if !tab.modified {
            self.remove(ix, window, cx);
            return;
        }
        if tab.disk_change.is_none() {
            self.save(ix, true, SaveBy::User, window, cx);
            return;
        }
        let name = tab.name.clone();
        let path = tab.path.clone();
        let pane = cx.entity();
        let accent = theme::active_accent(cx).color();
        let find = move |pane: &EditorPane| pane.tabs.iter().position(|t| t.path == path);
        let (discard_pane, save_pane) = (pane.clone(), pane);
        let (discard_find, save_find) = (find.clone(), find);
        ui::confirm("Unsaved changes", format!("{name} has changes that are not saved, and it was changed on disk as well."), "close-cancel")
            .width(px(420.))
            .action("close-discard", "Discard changes", ui::ButtonKind::Danger, move |window, cx| {
                discard_pane.update(cx, |pane, cx| {
                    if let Some(ix) = discard_find(pane) {
                        pane.remove(ix, window, cx);
                    }
                });
            })
            .action("close-save", "Overwrite and close", ui::ButtonKind::Primary(accent), move |window, cx| {
                save_pane.update(cx, |pane, cx| {
                    if let Some(ix) = save_find(pane) {
                        pane.save(ix, true, SaveBy::Overwrite, window, cx);
                    }
                });
            })
            .open(window, cx);
    }

    fn remove(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        let closed = self.tabs.remove(ix);
        self.remember_closed(closed.path);
        self.active = match self.active {
            Some(Tab::File(_)) if self.tabs.is_empty() => (!self.views.is_empty()).then_some(Tab::View(0)),
            Some(Tab::File(active)) if active > ix => Some(Tab::File(active - 1)),
            Some(Tab::File(active)) => Some(Tab::File(active.min(self.tabs.len() - 1))),
            other => other,
        };
        self.focus_active(window, cx);
        cx.emit(EditorEvent::Changed);
        cx.notify();
    }

    // ----- view tabs -------------------------------------------------------------------------

    /// Shows `view` in a tab after the files. When a tab with `key` is already open it is shown
    /// instead and `view` is dropped. `title` is read on every render, so it can follow the
    /// view's state (a page title); the tab row re-renders whenever the view notifies.
    #[allow(clippy::too_many_arguments)] // the window and context come on top of what a tab is
    pub fn open_view<V: Render>(
        &mut self,
        key: impl Into<SharedString>,
        icon: TabIcon,
        view: Entity<V>,
        title: impl Fn(&V, &App) -> SharedString + 'static,
        focus: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_view_focused(key, icon, view, title, focus, true, window, cx);
    }

    /// [`Self::open_view`]; with `take_focus` false the tab comes to the front but the keyboard
    /// focus stays where it is (a tab opened for the user, not by them).
    #[allow(clippy::too_many_arguments)]
    pub fn open_view_focused<V: Render>(
        &mut self,
        key: impl Into<SharedString>,
        icon: TabIcon,
        view: Entity<V>,
        title: impl Fn(&V, &App) -> SharedString + 'static,
        focus: Option<FocusHandle>,
        take_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = key.into();
        if let Some(ix) = self.views.iter().position(|v| v.key == key) {
            self.activate_tab(Tab::View(ix), take_focus, window, cx);
            return;
        }
        let observe = cx.observe(&view, |_, _, cx| cx.notify());
        let title_of = view.clone();
        self.views.push(ViewTab {
            key,
            title: Box::new(move |cx| title(title_of.read(cx), cx)),
            icon,
            view: view.into(),
            focus,
            _observe: observe,
        });
        let ix = self.views.len() - 1;
        self.activate_tab(Tab::View(ix), take_focus, window, cx);
    }

    /// Shows the open view tab with `key`; false when there is none.
    pub fn activate_view(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.show_view(key, true, window, cx)
    }

    /// [`Self::activate_view`]; with `take_focus` false the keyboard focus stays where it is.
    pub fn show_view(&mut self, key: &str, take_focus: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match self.views.iter().position(|v| v.key.as_ref() == key) {
            Some(ix) => {
                self.activate_tab(Tab::View(ix), take_focus, window, cx);
                true
            }
            None => false,
        }
    }

    /// Closes the view tab with `key`, if it is open.
    pub fn close_view(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.views.iter().position(|v| v.key.as_ref() == key) {
            self.remove_view(ix, window, cx);
        }
    }

    /// The view of the open tab with `key`, when it is a `V`.
    pub fn view<V: 'static>(&self, key: &str) -> Option<Entity<V>> {
        self.views.iter().find(|v| v.key.as_ref() == key).and_then(|v| v.view.clone().downcast::<V>().ok())
    }

    /// The view tab in front has this key.
    pub fn shows_view(&self, key: &str) -> bool {
        matches!(self.active, Some(Tab::View(ix)) if self.views.get(ix).is_some_and(|v| v.key.as_ref() == key))
    }

    /// Keys of the open view tabs, in tab order.
    pub fn view_keys(&self) -> Vec<SharedString> {
        self.views.iter().map(|v| v.key.clone()).collect()
    }

    fn remove_view(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.views.len() {
            return;
        }
        self.views.remove(ix);
        // The neighbour to the left takes over, as when a file tab closes.
        let order = self.order();
        let removed_pos = self.tabs.len() + ix;
        self.active = match self.active {
            Some(Tab::View(active)) if active == ix => {
                if order.is_empty() {
                    None
                } else {
                    Some(order[removed_pos.saturating_sub(1).min(order.len() - 1)])
                }
            }
            Some(Tab::View(active)) if active > ix => Some(Tab::View(active - 1)),
            other => other,
        };
        self.focus_active(window, cx);
        cx.emit(EditorEvent::Changed);
        cx.notify();
    }

    /// Every tab in the order they are drawn: files, then views.
    fn order(&self) -> Vec<Tab> {
        (0..self.tabs.len()).map(Tab::File).chain((0..self.views.len()).map(Tab::View)).collect()
    }

    fn activate_tab(&mut self, tab: Tab, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        match tab {
            Tab::File(ix) => self.activate(ix, focus, window, cx),
            Tab::View(ix) => {
                if ix >= self.views.len() {
                    return;
                }
                self.active = Some(tab);
                self.note_recent();
                self.tab_list_open = false;
                self.tab_scroll.scroll_to_item(self.tabs.len() + ix);
                if focus {
                    if let Some(handle) = &self.views[ix].focus {
                        handle.focus(window, cx);
                    }
                }
                cx.emit(EditorEvent::Changed);
                cx.notify();
            }
        }
    }

    // ----- closing several tabs, reopening ------------------------------------------------

    fn tab_id(&self, tab: Tab) -> Option<TabId> {
        match tab {
            Tab::File(ix) => self.tabs.get(ix).map(|t| TabId::File(t.path.clone())),
            Tab::View(ix) => self.views.get(ix).map(|v| TabId::View(v.key.clone())),
        }
    }

    fn find_tab(&self, id: &TabId) -> Option<Tab> {
        match id {
            TabId::File(path) => self.tabs.iter().position(|t| &t.path == path).map(Tab::File),
            TabId::View(key) => self.views.iter().position(|v| &v.key == key).map(Tab::View),
        }
    }

    fn remember_closed(&mut self, path: PathBuf) {
        self.closed.retain(|p| *p != path);
        self.closed.push(path);
        if self.closed.len() > CLOSED_HISTORY {
            self.closed.remove(0);
        }
    }

    /// The tabs a "Close ..." row closes, seen from the tab that was right-clicked.
    fn tabs_to_close(&self, which: CloseWhich, anchor: Tab) -> Vec<Tab> {
        let order = self.order();
        let Some(pos) = order.iter().position(|t| *t == anchor) else {
            return Vec::new();
        };
        order.into_iter().enumerate().filter(|(ix, _)| which.closes(*ix, pos)).map(|(_, tab)| tab).collect()
    }

    /// Closes several tabs at once. Tabs without unsaved changes go right away; for the others
    /// one dialog asks what to do with all of them. The right-clicked tab (`anchor`) takes over
    /// when the active tab is among the closed ones.
    fn close_tabs(&mut self, which: CloseWhich, anchor: Tab, window: &mut Window, cx: &mut Context<Self>) {
        let anchor_id = self.tab_id(anchor);
        let (mut modified, mut clean) = (Vec::new(), Vec::new());
        for tab in self.tabs_to_close(which, anchor) {
            match tab {
                Tab::File(ix) if self.tabs[ix].modified => modified.push(self.tabs[ix].path.clone()),
                _ => clean.extend(self.tab_id(tab)),
            }
        }
        self.remove_tabs(&clean, anchor_id, window, cx);
        // Unsaved text is saved and the tab closes; only a file that changed on disk too is asked about.
        modified.retain(|path| match self.tabs.iter().position(|t| t.path == *path) {
            Some(ix) if self.tabs[ix].disk_change.is_none() => {
                self.save(ix, true, SaveBy::User, window, cx);
                false
            }
            _ => true,
        });
        match modified.as_slice() {
            [] => {}
            [path] => {
                if let Some(ix) = self.tabs.iter().position(|t| t.path == *path) {
                    self.activate(ix, false, window, cx);
                    self.close(ix, window, cx);
                }
            }
            _ => self.ask_close_modified(modified, window, cx),
        }
    }

    /// Drops the given tabs without asking. The active tab stays when it is not among them;
    /// otherwise `prefer` takes over, else the nearest remaining tab to the left.
    fn remove_tabs(&mut self, ids: &[TabId], prefer: Option<TabId>, window: &mut Window, cx: &mut Context<Self>) {
        if !ids.is_empty() {
            self.drop_tabs(ids, prefer, cx);
            self.focus_active(window, cx);
        }
    }

    /// [`Self::remove_tabs`] that leaves the keyboard focus alone.
    fn drop_tabs(&mut self, ids: &[TabId], prefer: Option<TabId>, cx: &mut Context<Self>) {
        if ids.is_empty() {
            return;
        }
        let order = self.order();
        let active_id = self.active.and_then(|t| self.tab_id(t));
        let active_pos = self.active.and_then(|a| order.iter().position(|t| *t == a)).unwrap_or(0);
        // What remains, with its old position.
        let remaining: Vec<(usize, TabId)> = order
            .iter()
            .enumerate()
            .filter_map(|(pos, t)| self.tab_id(*t).map(|id| (pos, id)))
            .filter(|(_, id)| !ids.contains(id))
            .collect();
        for id in ids {
            if let TabId::File(path) = id {
                self.remember_closed(path.clone());
            }
        }
        self.tabs.retain(|t| !ids.contains(&TabId::File(t.path.clone())));
        self.views.retain(|v| !ids.contains(&TabId::View(v.key.clone())));
        let neighbour = remaining.iter().rev().find(|(pos, _)| *pos < active_pos).or(remaining.first()).map(|(_, id)| id.clone());
        self.active = [active_id, prefer, neighbour].into_iter().flatten().find_map(|id| self.find_tab(&id));
        cx.emit(EditorEvent::Changed);
        cx.notify();
    }

    /// Several tabs that are about to close have unsaved changes: save them all, drop the
    /// changes, or keep the tabs open.
    fn ask_close_modified(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let names: Vec<String> = paths
            .iter()
            .filter_map(|path| self.tabs.iter().find(|t| t.path == *path).map(|t| t.name.to_string()))
            .collect();
        let pane = cx.entity();
        let accent = theme::active_accent(cx).color();
        let (discard_pane, save_pane) = (pane.clone(), pane);
        let save_paths = paths.clone();
        let text = format!("{} files have changes that are not saved, and were changed on disk as well: {}.", names.len(), names.join(", "));
        ui::confirm("Unsaved changes", text, "close-many-cancel")
            .width(px(440.))
            .cancel_label("Keep open")
            .action("close-many-discard", "Discard changes", ui::ButtonKind::Danger, move |window, cx| {
                discard_pane.update(cx, |pane, cx| {
                    let ids: Vec<TabId> = paths.iter().cloned().map(TabId::File).collect();
                    pane.remove_tabs(&ids, None, window, cx);
                });
            })
            .action("close-many-save", "Overwrite all and close", ui::ButtonKind::Primary(accent), move |window, cx| {
                save_pane.update(cx, |pane, cx| {
                    for path in &save_paths {
                        if let Some(ix) = pane.tabs.iter().position(|t| t.path == *path) {
                            pane.save(ix, true, SaveBy::Overwrite, window, cx);
                        }
                    }
                });
            })
            .open(window, cx);
    }

    /// Opens the most recently closed file that is not open again.
    pub fn reopen_closed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        while let Some(path) = self.closed.pop() {
            if self.tabs.iter().any(|t| t.path == path) || !path.exists() {
                continue;
            }
            self.open(path, None, true, window, cx);
            return;
        }
    }

    fn can_reopen(&self) -> bool {
        self.closed.iter().any(|path| !self.tabs.iter().any(|t| t.path == *path))
    }

    // ----- browser tabs (macOS) -----------------------------------------------------------

    /// Opens a new browser tab, optionally loading `url` right away. Without one the cursor is in
    /// the address bar, to type where to go.
    #[cfg(target_os = "macos")]
    pub fn new_browser_tab(&mut self, url: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.open_browser_tab(url, true, window, cx);
    }

    /// "Point at an element" in the browser tab shown, else in the last one, which then comes to the
    /// front. False when no tab has a page.
    #[cfg(target_os = "macos")]
    pub fn point_at_element(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let browser = |v: &ViewTab| v.view.clone().downcast::<BrowserPanel>().ok();
        let shown = match self.active {
            Some(Tab::View(ix)) => self.views.get(ix).and_then(browser),
            _ => None,
        };
        if let Some(browser) = shown {
            browser.update(cx, |browser, cx| browser.pick_element(true, window, cx));
            return browser.read(cx).url(cx).is_some();
        }
        let last = self.views.iter().enumerate().rev().filter_map(|(ix, v)| Some((ix, browser(v)?))).find(|(_, browser)| browser.read(cx).url(cx).is_some());
        let Some((ix, browser)) = last else {
            return false;
        };
        self.activate_tab(Tab::View(ix), true, window, cx);
        // what had the focus may be in the tab that just went
        browser.update(cx, |browser, cx| browser.pick_element(false, window, cx));
        true
    }

    /// A dev server Claude started: shows it in a new browser tab, without taking the keyboard
    /// focus (the user may be typing). Nothing happens when a browser tab already shows that
    /// server (same host and port), so a restarted server keeps the tab the user has.
    #[cfg(target_os = "macos")]
    pub fn open_server(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.views.iter().filter(|v| v.key.starts_with("browser-")).any(|v| {
            v.view
                .clone()
                .downcast::<BrowserPanel>()
                .ok()
                .and_then(|browser| browser.read(cx).url(cx))
                .is_some_and(|open| tandom_core::dev_server::same_server(&open, &url))
        });
        if !shown {
            self.open_browser_tab(Some(url), false, window, cx);
        }
    }

    #[cfg(target_os = "macos")]
    fn open_browser_tab(&mut self, url: Option<String>, take_focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let browser = cx.new(|cx| BrowserPanel::new(window, cx));
        let blank = url.is_none();
        if let Some(url) = url {
            browser.update(cx, |browser, cx| browser.open_url(&url, window, cx));
        }
        self.add_browser_tab(browser.clone(), take_focus, window, cx);
        if blank && take_focus {
            browser.update(cx, |browser, cx| browser.focus_address(&FocusAddress, window, cx));
        }
    }

    /// A browser tab for `browser`, after the others; its number (see [`Self::browser_tabs`]).
    #[cfg(target_os = "macos")]
    fn add_browser_tab(&mut self, browser: Entity<BrowserPanel>, take_focus: bool, window: &mut Window, cx: &mut Context<Self>) -> u32 {
        self.next_browser += 1;
        let key = format!("browser-{}", self.next_browser);
        self.watch_browser(&browser, window, cx);
        let focus = browser.read(cx).focus_handle(cx);
        let title = |browser: &BrowserPanel, _: &App| browser.tab_title();
        let favicon = browser.clone();
        let icon = TabIcon::Image(Rc::new(move |cx| favicon.read(cx).favicon()), assets::ICON_GLOBE);
        self.open_view_focused(key, icon, browser, title, Some(focus), take_focus, window, cx);
        self.next_browser
    }

    /// The browser tabs (not the PDFs and videos), in tab order: the tab's number (the agent's tools name
    /// tabs by it), its panel, and whether it is the tab shown.
    #[cfg(target_os = "macos")]
    pub fn browser_tabs(&self) -> Vec<(u32, Entity<BrowserPanel>, bool)> {
        self.views
            .iter()
            .enumerate()
            .filter_map(|(ix, v)| {
                let number = v.key.strip_prefix("browser-")?.parse().ok()?;
                let browser = v.view.clone().downcast::<BrowserPanel>().ok()?;
                Some((number, browser, self.active == Some(Tab::View(ix))))
            })
            .collect()
    }

    /// A browser tab the agent opens to load `url`: it comes to the front, the keyboard focus
    /// stays where it is.
    #[cfg(target_os = "macos")]
    pub fn open_browser_for_agent(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) -> (u32, Entity<BrowserPanel>) {
        let browser = cx.new(|cx| BrowserPanel::new(window, cx));
        browser.update(cx, |browser, cx| browser.open_url(url, window, cx));
        let number = self.add_browser_tab(browser.clone(), false, window, cx);
        self.agent_browsers.push(number);
        (number, browser)
    }

    /// Closes browser tab `number` for the agent; false when it is not one an agent opened. The
    /// keyboard focus stays where it is, unless it was in that tab.
    #[cfg(target_os = "macos")]
    pub fn close_browser_for_agent(&mut self, number: u32, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let key = format!("browser-{number}");
        let Some(ix) = self.views.iter().position(|v| v.key.as_ref() == key).filter(|_| self.agent_browsers.contains(&number)) else {
            return false;
        };
        let inside = self.views[ix].focus.as_ref().is_some_and(|focus| focus.contains_focused(window, cx));
        let focused = window.focused(cx).filter(|_| !inside);
        self.agent_browsers.retain(|n| *n != number);
        self.remove_view(ix, window, cx);
        if let Some(focused) = focused {
            focused.focus(window, cx);
        }
        true
    }

    /// Brings browser tab `number` to the front, without the keyboard focus.
    #[cfg(target_os = "macos")]
    pub fn show_browser_tab(&mut self, number: u32, window: &mut Window, cx: &mut Context<Self>) {
        let key = format!("browser-{number}");
        if let Some(ix) = self.views.iter().position(|v| v.key.as_ref() == key) {
            self.activate_tab(Tab::View(ix), false, window, cx);
        }
    }

    /// What a browser tab asks of the pane: new tabs, Add to Claude, closing.
    #[cfg(target_os = "macos")]
    fn watch_browser(&mut self, browser: &Entity<BrowserPanel>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((root, worktree)) = self.place.clone() {
            browser.update(cx, |browser, _| browser.keep_history(root, worktree));
        }
        // The address is remembered for the next start.
        let mut kept = browser.read(cx).url_to_keep(cx);
        cx.observe(browser, move |_, browser, cx| {
            let now = browser.read(cx).url_to_keep(cx);
            if now != kept {
                kept = now;
                cx.emit(EditorEvent::Changed);
            }
        })
        .detach();
        cx.subscribe_in(browser, window, move |this, browser, event: &BrowserEvent, window, cx| match event {
            BrowserEvent::NewTab(url) => this.new_browser_tab(url.clone(), window, cx),
            BrowserEvent::AddToClaude(captures) => cx.emit(EditorEvent::AddToClaude(captures.clone())),
            BrowserEvent::Recorded(path) => this.open_video(path.clone(), false, window, cx),
            BrowserEvent::ShareVideo(path) => cx.emit(EditorEvent::ShareVideo(path.clone())),
            BrowserEvent::Popup(parts) => {
                if let Some(parts) = parts.borrow_mut().take() {
                    let popup = cx.new(|cx| BrowserPanel::popup(parts, window, cx));
                    this.add_browser_tab(popup, true, window, cx);
                }
            }
            BrowserEvent::Activate => {
                let id = browser.entity_id();
                if let Some(ix) = this.views.iter().position(|v| v.view.entity_id() == id) {
                    this.activate_tab(Tab::View(ix), true, window, cx);
                }
            }
            BrowserEvent::Close => {
                let id = browser.entity_id();
                if let Some(ix) = this.views.iter().position(|v| v.view.entity_id() == id) {
                    this.remove_view(ix, window, cx);
                }
            }
        })
        .detach();
    }

    /// Shows `path` in a browser tab keyed by the path, so opening it again shows that tab.
    #[cfg(target_os = "macos")]
    fn open_pdf(&mut self, path: PathBuf, take_focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.open_in_webkit("pdf", path, BrowserPanel::open_file, take_focus, window, cx);
    }

    /// Plays `path` in a browser tab keyed by the path, as [`Self::open_pdf`] does for a PDF.
    #[cfg(target_os = "macos")]
    fn open_video(&mut self, path: PathBuf, take_focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.open_in_webkit("video", path, BrowserPanel::open_video, take_focus, window, cx);
    }

    #[cfg(target_os = "macos")]
    fn open_in_webkit(
        &mut self,
        kind: &str,
        path: PathBuf,
        load: fn(&mut BrowserPanel, &Path, &mut Window, &mut Context<BrowserPanel>),
        take_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = format!("{kind}:{}", path.display());
        if self.views.iter().any(|v| v.key.as_ref() == key) {
            self.activate_view(&key, window, cx);
            return;
        }
        let browser = cx.new(|cx| BrowserPanel::new(window, cx));
        browser.update(cx, |browser, cx| load(browser, &path, window, cx));
        self.watch_browser(&browser, window, cx);
        let focus = browser.read(cx).focus_handle(cx);
        let name: SharedString = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().into();
        let icon = TabIcon::File(name.clone());
        self.open_view_focused(key, icon, browser, move |_, _| name.clone(), Some(focus), take_focus, window, cx);
    }

    /// Shows the picture `path` in a view tab keyed by the path, so opening it again shows that
    /// tab.
    fn open_image(&mut self, path: PathBuf, take_focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let key = format!("image:{}", path.display());
        let name: SharedString = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().into();
        let view = cx.new(|cx| ImageView::new(path, window, cx));
        let focus = view.read(cx).focus_handle();
        let icon = TabIcon::File(name.clone());
        self.open_view_focused(key, icon, view, move |_, _| name.clone(), Some(focus), take_focus, window, cx);
    }

    /// Whether a tab shows the local changes of a file (a diff against the file on disk).
    pub fn diff_tab_open(&self) -> bool {
        self.views.iter().any(|v| v.key.starts_with("diff:"))
    }

    /// Whether any browser tab is open.
    #[cfg(target_os = "macos")]
    pub fn browser_tab_open(&self) -> bool {
        self.views.iter().any(|v| v.key.starts_with("browser-"))
    }

    /// Reads the open files again that changed on disk (after Claude edited files, or another
    /// program did). A tab without unsaved edits shows the new text; a tab with unsaved edits
    /// keeps its text and gets a bar that asks what to do (see [`DiskChange`]).
    /// Only files whose modification time or length changed since they were read are read.
    /// Tabs of files that are gone close ([`Self::close_deleted`]).
    pub fn reload_from_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_deleted(window, cx);
        for picture in self.views.iter().filter_map(|v| v.view.clone().downcast::<ImageView>().ok()).collect::<Vec<_>>() {
            picture.update(cx, |picture, cx| picture.reload_if_stale(window, cx));
        }
        let clean: Vec<(PathBuf, Option<FileStamp>, usize)> = self
            .tabs
            .iter()
            .filter(|t| !t.loading && t.error.is_none())
            .map(|t| (t.path.clone(), t.stamp, t.saves))
            .collect();
        if clean.is_empty() {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    clean
                        .into_iter()
                        .filter_map(|(path, stamp, saves)| {
                            let now = FileStamp::of(&path);
                            if now.is_some() && now == stamp {
                                return None;
                            }
                            Some((api::read_text(&path).ok()?, (stamp, saves), now, path))
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            if read.is_empty() {
                return;
            }
            this.update_in(cx, |this, window, cx| {
                // Changes other programs made, for the local history: (file, text before, text now).
                let mut outside: Vec<(PathBuf, String, String)> = Vec::new();
                for (text, before, stamp, path) in read {
                    let Some(tab) = this.tabs.iter_mut().find(|t| t.path == path) else {
                        continue;
                    };
                    // Saved here (or read again) since this read began: the text may be the one
                    // from before that. The next look at the disk sees what is there now.
                    if tab.saving || (tab.stamp, tab.saves) != before {
                        continue;
                    }
                    tab.stamp = stamp;
                    if text != tab.on_disk {
                        outside.push((path.clone(), tab.on_disk.clone(), text.clone()));
                    }
                    if tab.modified {
                        // The user's text stays; they decide what happens with the other.
                        let mine = tab.editor.read(cx).value();
                        if text == tab.on_disk {
                            // Touched, or put back as it was.
                            tab.disk_change = None;
                        } else if mine.as_ref() == text.as_str() {
                            tab.on_disk = text;
                            tab.modified = false;
                            tab.disk_change = None;
                            cx.emit(EditorEvent::Changed);
                        } else if tab.disk_change.as_ref().is_none_or(|change| change.text != text) {
                            let mergeable = api::merge_unsaved(&tab.on_disk, &mine, &text).is_some();
                            tab.disk_change = Some(DiskChange { text, mergeable });
                        }
                        continue;
                    }
                    if tab.editor.read(cx).value().as_ref() == text.as_str() {
                        // Touched, or saved here: the text is what the tab shows.
                        tab.on_disk = text;
                        continue;
                    }
                    let editor = tab.editor.clone();
                    let position = editor.read(cx).cursor_position();
                    let focused = editor.read(cx).focus_handle(cx).is_focused(window);
                    tab.loading = true; // set_value must not count as an edit
                    tab.on_disk = text.clone();
                    if let Some(doc) = tab.markdown.as_mut() {
                        doc.set_text(&text, cx);
                    }
                    if let Some(scripts) = tab.scripts.as_mut() {
                        scripts.set_text(&text);
                    }
                    editor.update(cx, |editor, cx| {
                        editor.set_value(text, window, cx);
                        if focused {
                            editor.set_cursor_position(position, window, cx);
                        }
                    });
                    if let Some(tab) = this.tabs.iter_mut().find(|t| t.path == path) {
                        tab.loading = false;
                        tab.modified = false;
                    }
                }
                if !outside.is_empty() {
                    cx.background_spawn(async move {
                        for (path, before, now) in outside {
                            api::history_record(&path, Some(&before), &now, api::HistoryOrigin::External);
                        }
                    })
                    .detach();
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Carries out the answer to the bar of a tab whose file changed on disk under unsaved text.
    fn answer_disk_change(&mut self, path: &Path, answer: DiskAnswer, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.path == path) else {
            return;
        };
        let Some(change) = tab.disk_change.take() else {
            return;
        };
        let shown = match answer {
            DiskAnswer::Keep => None,
            DiskAnswer::Load => {
                // The unsaved text goes: it can be found again in the local history.
                let (path, mine) = (tab.path.clone(), tab.editor.read(cx).value().to_string());
                cx.background_spawn(async move { api::history_record(&path, None, &mine, api::HistoryOrigin::Dropped) }).detach();
                Some(change.text.clone())
            }
            // Worked out again: the user may have typed since the bar came up.
            DiskAnswer::Merge => match api::merge_unsaved(&tab.on_disk, &tab.editor.read(cx).value(), &change.text) {
                Some(merged) => Some(merged),
                None => {
                    let text = format!("{} was changed on the same lines here and on disk, so the two can not be merged.", tab.name);
                    tab.disk_change = Some(DiskChange { mergeable: false, ..change });
                    window.push_notification(Notification::warning(text).closes_after(LONG), cx);
                    cx.notify();
                    return;
                }
            },
        };
        if let Some(text) = shown {
            tab.modified = text != change.text;
            // The cursor stays on its line when the editor is on screen.
            let position = tab.markdown.as_ref().is_none_or(|doc| doc.mode.shows_editor()).then(|| tab.editor.read(cx).cursor_position());
            let loading = std::mem::replace(&mut tab.loading, true); // set_value must not count as an edit
            if let Some(doc) = tab.markdown.as_mut() {
                doc.set_text(&text, cx);
            }
            if let Some(scripts) = tab.scripts.as_mut() {
                scripts.set_text(&text);
            }
            tab.editor.update(cx, |editor, cx| {
                editor.set_value(text, window, cx);
                if let Some(position) = position {
                    editor.set_cursor_position(position, window, cx);
                }
            });
            tab.loading = loading;
        }
        // From here the text on disk is what this tab is compared with, so saving does not ask again.
        tab.on_disk = change.text;
        cx.emit(EditorEvent::Changed);
        cx.notify();
    }

    /// The bar above a tab whose file was changed on disk while the tab has unsaved text.
    fn render_disk_bar(&self, tab: &OpenFile, change: &DiskChange, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let answer = |id: &'static str, label: &'static str, kind: ui::ButtonKind, answer: DiskAnswer| {
            let (pane, path) = (cx.weak_entity(), tab.path.clone());
            ui::button(id, label, kind, false).on_click(move |_, window, cx| {
                pane.update(cx, |this, cx| this.answer_disk_change(&path, answer, window, cx)).ok();
            })
        };
        let text = if change.mergeable {
            "Changed on disk while this tab has unsaved changes."
        } else {
            "Changed on disk, on lines with unsaved changes here."
        };
        div()
            .id("disk-change-bar")
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(12.))
            .py(px(6.))
            .border_b_1()
            .border_color(theme::border())
            .bg(theme::raised())
            .child(div().flex_1().min_w_0().text_color(theme::amber_text()).child(text))
            .when(change.mergeable, |bar| bar.child(answer("disk-change-merge", "Merge both", ui::ButtonKind::Primary(accent), DiskAnswer::Merge)))
            .child(answer("disk-change-load", "Load from disk", ui::ButtonKind::Danger, DiskAnswer::Load))
            .child(answer("disk-change-keep", "Keep mine", ui::ButtonKind::Secondary, DiskAnswer::Keep))
    }

    // ----- Markdown ------------------------------------------------------------------------

    /// Gives a tab keyboard focus: its editor, or its preview when the editor is hidden (so
    /// typing never edits text that is not on screen).
    fn focus_tab(tab: &OpenFile, window: &mut Window, cx: &mut App) {
        match &tab.markdown {
            Some(doc) if !doc.mode.shows_editor() => {
                let handle = doc.state.read(cx).focus_handle().clone();
                handle.focus(window, cx);
            }
            _ => tab.editor.update(cx, |editor, cx| editor.focus(window, cx)),
        }
    }

    /// Parses the edited text again once typing pauses.
    fn schedule_preview(tab: &mut OpenFile, cx: &mut Context<Self>) {
        let editor = tab.editor.clone();
        let Some(doc) = tab.markdown.as_mut() else {
            return;
        };
        doc.update = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PREVIEW_DELAY).await;
            this.update(cx, |this, cx| {
                let text = editor.read(cx).value().to_string();
                if let Some(doc) = this.tabs.iter_mut().find(|t| t.editor == editor).and_then(|t| t.markdown.as_mut()) {
                    doc.set_text(&text, cx);
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// The channel the previews' Run buttons and links write to, read here.
    fn ensure_preview_actions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.preview_actions.is_some() {
            return;
        }
        let (tx, rx) = async_channel::unbounded::<PreviewAction>();
        self.preview_actions = Some(tx);
        self._preview_actions = Some(cx.spawn_in(window, async move |this, cx| {
            while let Ok(action) = rx.recv().await {
                let alive = this.update_in(cx, |this, window, cx| this.on_preview_action(action, window, cx));
                if alive.is_err() {
                    break;
                }
            }
        }));
    }

    fn on_preview_action(&mut self, action: PreviewAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            PreviewAction::Run { file, title, commands } => {
                let cwd = file.parent().map(Path::to_path_buf).unwrap_or_default();
                cx.emit(EditorEvent::RunInTerminal { cwd, title, commands });
            }
            PreviewAction::Open(path) => {
                if path.is_file() {
                    self.open(path, None, true, window, cx);
                } else {
                    window.push_notification(Notification::warning(format!("{} does not exist.", path.display())).closes_after(SHORT), cx);
                }
            }
            // a browser tab shows web pages, or the system browser when the setting says so
            // (and always off macOS)
            PreviewAction::OpenUrl(url) => {
                #[cfg(target_os = "macos")]
                if ui::links_in_app_browser(cx) {
                    self.new_browser_tab(Some(url), window, cx);
                    return;
                }
                cx.open_url(&url);
            }
            PreviewAction::LinkMenu { url, at } => {
                ui::MenuOwner::close_menu(self);
                self.link_menu = Some((url, at));
                cx.notify();
            }
        }
    }

    /// The right-click menu of a web link in a Markdown preview.
    fn render_link_menu(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let (url, at) = self.link_menu.as_ref()?;
        let open = url.clone();
        let rows = ui::link_menu_rows(
            "preview-link-menu",
            url,
            cx,
            Box::new(move |this, window, cx| this.on_preview_action(PreviewAction::OpenUrl(open.clone()), window, cx)),
        );
        Some(ui::context_menu(*at, 1, ui::menu_popup(px(220.), cx).id("preview-link-menu").children(rows)))
    }

    fn set_md_mode(&mut self, ix: usize, mode: MdMode, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(ix) else {
            return;
        };
        let Some(doc) = tab.markdown.as_mut() else {
            return;
        };
        doc.mode = mode;
        self.md_modes.insert(tab.path.clone(), mode);
        if focus {
            Self::focus_tab(&self.tabs[ix], window, cx);
        }
        cx.notify();
    }

    /// Runs every shell block of a Markdown tab, top to bottom, in one terminal tab.
    fn run_all(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(ix) else {
            return;
        };
        let Some(doc) = &tab.markdown else {
            return;
        };
        let Some(commands) = doc.all_commands() else {
            return;
        };
        let cwd = tab.path.parent().map(Path::to_path_buf).unwrap_or_default();
        let title = markdown_preview::run_title(&tab.path, Some("all"));
        cx.emit(EditorEvent::RunInTerminal { cwd, title, commands });
    }

    /// Runs script `script` of the manifest in tab `ix` in the terminal of its repo.
    fn run_script(&mut self, ix: usize, script: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(ix) else {
            return;
        };
        let Some(commands) = tab.scripts.as_ref().and_then(|scripts| scripts.command(script)) else {
            return;
        };
        let cwd = tab.path.parent().map(Path::to_path_buf).unwrap_or_default();
        cx.emit(EditorEvent::RunInTerminal { cwd, title: commands.clone(), commands });
    }

    /// The row above a Markdown tab: Run all, and the Editor / Split / Preview switch.
    fn render_md_toolbar(&self, ix: usize, doc: &MarkdownDoc, cx: &mut Context<Self>) -> impl IntoElement {
        let (mode_pane, run_pane) = (cx.entity().downgrade(), cx.entity().downgrade());
        markdown_preview::toolbar(
            doc,
            move |mode, window, cx| {
                mode_pane.update(cx, |this, cx| this.set_md_mode(ix, mode, true, window, cx)).ok();
            },
            move |_, cx| {
                run_pane.update(cx, |this, cx| this.run_all(ix, cx)).ok();
            },
        )
    }

    // ----- rendering -----------------------------------------------------------------------

    fn render_tabs(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::active_accent(cx).color();
        let order = self.order();
        let count = order.len();
        let active_pos = self.active.and_then(|active| order.iter().position(|t| *t == active));
        // The underline is one element that slides between the tabs. It needs to know where
        // the tabs are, which is only known after a frame was laid out: until then (and for a
        // tab that was just opened) the active tab draws a fixed underline itself.
        let slide = {
            let bounds = self.tab_bounds.borrow();
            match (active_pos.and_then(|ix| bounds.get(ix)), bounds.first()) {
                (Some(tab), Some(first)) if bounds.len() == count => {
                    let strip = self.tab_scroll.bounds();
                    Some((px(6.) + (tab.left() - first.left()) + px(8.), tab.size.width - px(16.), strip.size.height - px(2.)))
                }
                _ => None,
            }
        };
        let underline = slide.map(|(left, width, top)| {
            let policy = || Transition::new(UNDERLINE_SLIDE);
            let left = transition("editor-tab-underline-left", left, policy(), window, cx);
            let width = transition("editor-tab-underline-width", width, policy(), window, cx);
            div().absolute().left(left).top(top).w(width).h(px(2.)).rounded(px(1.)).bg(accent)
        });
        let has_slide = underline.is_some();

        // the repo is only worth saying where two open files have the same name
        let twice = |name: &SharedString| self.tabs.iter().filter(|file| file.name == *name).count() > 1;
        let tabs = order.iter().map(|tab| {
            let tab = *tab;
            let active = self.active == Some(tab);
            let (id, close_id, icon, title, repo, modified) = match tab {
                Tab::File(ix) => {
                    let file = &self.tabs[ix];
                    (
                        ui::eid("editor-tab", ix),
                        ui::eid("close-tab", ix),
                        ui::file_icon(file_icons::for_file(&file.name)).into_any_element(),
                        file.name.clone(),
                        if twice(&file.name) { file.repo.clone() } else { SharedString::default() },
                        file.modified,
                    )
                }
                Tab::View(ix) => {
                    let view = &self.views[ix];
                    let icon = view.icon.render(cx);
                    (
                        ElementId::Name(format!("editor-tab-{}", view.key).into()),
                        ElementId::Name(format!("close-tab-{}", view.key).into()),
                        icon,
                        (view.title)(cx),
                        SharedString::default(),
                        false,
                    )
                }
            };
            let spoken = if modified { format!("{title}, not saved") } else { title.to_string() };
            ui::fade_row(id, theme::panel())
                .tab(spoken, active)
                .group("editor-tab")
                .relative()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(7.))
                .h_full()
                .px(px(10.))
                .whitespace_nowrap()
                .cursor_pointer()
                .text_color(if active { theme::text() } else { theme::muted() })
                .when(active, |tab| tab.font_weight(FontWeight::MEDIUM))
                .child(icon)
                .child(div().max_w(px(220.)).truncate().child(title))
                .when(!repo.is_empty(), |el| el.child(div().text_size(theme::font_tiny()).text_color(theme::muted()).child(repo)))
                .child(
                    // The modified dot, replaced by the close button on hover.
                    ui::clickable(close_id)
                        .aria_label("Close tab")
                        .relative()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(16.))
                        .mx(px(-3.))
                        .rounded(px(4.))
                        // over the end of a tab's name while the pointer is on the tab: no room
                        // is kept for it
                        .when(!active && !modified, |slot| {
                            slot.absolute().right(px(8.)).bg(theme::panel()).invisible().group_hover("editor-tab", |s| s.visible())
                        })
                        .hover(|s| s.bg(theme::border_input()))
                        .when(modified, |slot| {
                            slot.child(
                                div()
                                    .absolute()
                                    .size(px(7.))
                                    .rounded_full()
                                    .bg(theme::amber_text())
                                    .group_hover("editor-tab", |s| s.invisible()),
                            )
                        })
                        .child(
                            ui::glyph(assets::ICON_CLOSE, px(10.), theme::muted())
                                .when(modified, |x| x.invisible())
                                .group_hover("editor-tab", |s| s.visible()),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            match tab {
                                Tab::File(ix) => this.close(ix, window, cx),
                                Tab::View(ix) => this.remove_view(ix, window, cx),
                            }
                        })),
                )
                // Middle click closes, as in browsers and IDEs.
                .on_mouse_up(
                    MouseButton::Middle,
                    cx.listener(move |this, _, window, cx| match tab {
                        Tab::File(ix) => this.close(ix, window, cx),
                        Tab::View(ix) => this.remove_view(ix, window, cx),
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        this.tab_menu = this.tab_id(tab).map(|id| (id, event.position));
                        this.tab_list_open = false;
                        cx.notify();
                    }),
                )
                .when(active && !has_slide, |el| {
                    el.child(div().absolute().left(px(8.)).right(px(8.)).bottom_0().h(px(2.)).rounded(px(1.)).bg(accent))
                })
                .on_click(cx.listener(move |this, _, window, cx| this.activate_tab(tab, true, window, cx)))
        });

        let row = div()
            .on_children_prepainted({
                let store = self.tab_bounds.clone();
                let pane = cx.entity_id();
                move |mut bounds, _, cx| {
                    // The tabs come first; the underline itself is the last child.
                    bounds.truncate(count);
                    if *store.borrow() != bounds {
                        *store.borrow_mut() = bounds;
                        cx.notify(pane);
                    }
                }
            })
            .id("editor-tabs")
            .role(Role::TabList)
            .aria_label("Open files")
            .relative()
            .flex()
            .items_center()
            .gap(px(4.))
            .h(theme::tab_bar_height() - px(1.))
            // As wide as its tabs (the + follows the last one), narrower when they do not fit.
            .flex_shrink(1.)
            .min_w_0()
            .px(px(6.))
            .overflow_x_scroll()
            .track_scroll(&self.tab_scroll)
            .on_scroll({
                // GPUI turns a vertical wheel into sideways scrolling only when the event has no
                // sideways part at all; a vertical trackpad swipe nearly always has a little, so
                // the row crawled by that bit. Make a mostly vertical swipe move by its full
                // vertical distance (as the Claude panel's tab strip does).
                let handle = self.tab_scroll.clone();
                let pane = cx.entity_id();
                move |event: &ScrollEvent, window, cx| {
                    let delta = event.delta.pixel_delta(window.line_height());
                    if !delta.x.is_zero() && delta.y.abs() > delta.x.abs() {
                        let offset = handle.offset();
                        handle.set_offset(point(offset.x + (delta.y - delta.x), offset.y));
                        cx.notify(pane);
                    }
                }
            })
            .children(tabs)
            .children(underline);

        // When the tabs do not fit, a chevron at the end lists them all.
        let overflowing = self.tab_scroll.max_offset().x > px(0.);
        let list_button = (overflowing || self.tab_list_open).then(|| {
            div()
                .relative()
                .flex_none()
                .pr(px(6.))
                .child(
                    ui::clickable("editor-tab-list")
                        .aria_label("All tabs")
                        .aria_expanded(self.tab_list_open)
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(24.))
                        .rounded(theme::radius())
                        .cursor_pointer()
                        .when(self.tab_list_open, |b| b.bg(theme::raised()))
                        .hover(|s| s.bg(theme::raised()))
                        .child(ui::glyph(assets::ICON_CHEVRON_DOWN, theme::chevron_size(), theme::muted()))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.tab_list_open = !this.tab_list_open;
                            cx.notify();
                        })),
                )
                .when(self.tab_list_open, |anchor| anchor.child(self.render_tab_list(&order, cx)))
        });

        div()
            .h(theme::tab_bar_height())
            .w_full()
            .min_w_0()
            .flex_none()
            .flex()
            .items_center()
            .overflow_hidden()
            .border_b_1()
            .border_color(theme::border())
            .child(row)
            .child(self.render_add_button(cx))
            .child(div().flex_1())
            .children(list_button)
    }

    /// The + after the tabs and its menu: New File, New Browser Tab.
    fn render_add_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let item = |id: &'static str, label: &'static str, hint: SharedString, action: Box<dyn Action>, cx: &mut Context<Self>| {
            ui::menu_row(id, false).aria_label(label).child(div().flex_1().child(label)).child(ui::menu_hint(hint)).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.add_menu_open = false;
                    window.dispatch_action(action.boxed_clone(), cx);
                    cx.notify();
                },
            ))
        };
        let new_browser = if cfg!(target_os = "macos") { keys::hint("new-browser-tab", cx) } else { "".into() };
        let menu = self.add_menu_open.then(|| {
            let surface = ui::menu_popup(px(240.), cx)
                .child(item("editor-add-file", "New File…", keys::hint("new-file", cx), Box::new(crate::NewFile), cx))
                .when(cfg!(target_os = "macos"), |menu| {
                    menu.child(item("editor-add-browser", "New Browser Tab", new_browser.clone(), Box::new(crate::NewBrowserTab), cx))
                });
            div().absolute().top(px(32.)).left_0().child(deferred(ui::pop_menu("editor-add-popup", surface)).with_priority(1))
        });
        div().relative().flex_none().pl(px(2.)).child(
            ui::tool_button("editor-add", assets::ICON_PLUS)
                .aria_label("New")
                .aria_expanded(self.add_menu_open)
                .when(self.add_menu_open, |b| b.bg(theme::raised()))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.add_menu_open = !this.add_menu_open;
                    cx.notify();
                })),
        )
        .children(menu)
    }

    /// What the empty editor shows: the things to start with and their keys, as PhpStorm's
    /// empty editor. Each row also works as a button.
    fn render_empty(&self, cx: &mut Context<Self>) -> AnyElement {
        let new_browser = if cfg!(target_os = "macos") { keys::hint("new-browser-tab", cx) } else { "".into() };
        let mut rows: Vec<(&'static str, &'static str, SharedString, Box<dyn Action>)> = vec![
            ("editor-empty-search", "Search Files and Text", keys::hint("search", cx), Box::new(crate::FocusSearch)),
            ("editor-empty-recent", "Recent Files", keys::hint("recent-files", cx), Box::new(crate::RecentFiles)),
            ("editor-empty-new-file", "New File", keys::hint("new-file", cx), Box::new(crate::NewFile)),
        ];
        if cfg!(target_os = "macos") {
            rows.push(("editor-empty-browser", "New Browser Tab", new_browser, Box::new(crate::NewBrowserTab)));
        }
        rows.push((
            "editor-empty-terminal",
            "Terminal",
            keys::hint("toggle-terminal", cx),
            Box::new(crate::ToggleTerminal),
        ));
        if self.has_git {
            rows.push(("editor-empty-commit", "Commit", keys::hint("git-commit", cx), Box::new(crate::GitCommit)));
        }
        let rows = rows.into_iter().map(|(id, label, keys, action)| {
            ui::clickable(id)
                .aria_label(label)
                .aria_keyshortcuts(keys.clone())
                .flex()
                .items_center()
                .gap(px(12.))
                .px(px(10.))
                .py(px(4.))
                .rounded(theme::radius())
                .cursor_pointer()
                .hover(|s| s.bg(theme::raised()))
                .child(div().w(px(170.)).flex().justify_end().text_color(theme::muted()).child(label))
                .child(div().w(px(110.)).text_color(theme::text_soft()).child(keys))
                .on_click(cx.listener(move |_, _, window, cx| window.dispatch_action(action.boxed_clone(), cx)))
        });
        div().flex_1().flex().items_center().justify_center().child(div().flex().flex_col().gap(px(2.)).children(rows)).into_any_element()
    }

    /// The right-click menu of a tab, as PhpStorm's: the close variants, the file's path, and
    /// new tabs.
    fn render_tab_menu(&self, id: &TabId, at: Point<Pixels>, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let tab = self.find_tab(id)?;
        let row = |id: &'static str, label: &'static str, hint: Option<SharedString>, enabled: bool| {
            if enabled { ui::menu_row(id, false) } else { ui::menu_row_disabled(id) }
                .aria_label(label)
                .child(div().flex_1().child(label))
                .children(hint.map(ui::menu_hint))
        };
        let close = |id: &'static str, label: &'static str, which: Option<CloseWhich>, cx: &mut Context<Self>| {
            let enabled = which.is_none_or(|which| !self.tabs_to_close(which, tab).is_empty());
            let hint = which.is_none().then(|| keys::hint("close-tab", cx));
            row(id, label, hint, enabled).when(enabled, |row| {
                row.on_click(cx.listener(move |this, _, window, cx| {
                    this.tab_menu = None;
                    match which {
                        Some(which) => this.close_tabs(which, tab, window, cx),
                        None => match tab {
                            Tab::File(ix) => this.close(ix, window, cx),
                            Tab::View(ix) => this.remove_view(ix, window, cx),
                        },
                    }
                }))
            })
        };
        let file = match tab {
            Tab::File(ix) => self.tabs.get(ix),
            Tab::View(_) => None,
        };
        let copy = |id: &'static str, label: &'static str, text: String, cx: &mut Context<Self>| {
            row(id, label, None, true).on_click(cx.listener(move |this, _, _, cx| {
                this.tab_menu = None;
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                cx.notify();
            }))
        };
        let can_reopen = self.can_reopen();
        let menu = ui::menu_popup(px(240.), cx)
            .id("editor-tab-menu")
            .child(close("tab-menu-close", "Close Tab", None, cx))
            .child(close("tab-menu-close-others", "Close Other Tabs", Some(CloseWhich::Others), cx))
            .child(close("tab-menu-close-left", "Close Tabs to the Left", Some(CloseWhich::Left), cx))
            .child(close("tab-menu-close-right", "Close Tabs to the Right", Some(CloseWhich::Right), cx))
            .child(close("tab-menu-close-all", "Close All Tabs", Some(CloseWhich::All), cx))
            .when_some(file, |menu, file| {
                let absolute = file.path.to_string_lossy().into_owned();
                menu.child(ui::menu_separator())
                    .child(copy("tab-menu-copy-path", "Copy Path", absolute, cx))
                    .child(copy("tab-menu-copy-rel", "Copy Path From Repository Root", file.rel.clone(), cx))
                    .child(ui::menu_separator())
                    .child({
                        let path = file.path.clone();
                        row("tab-menu-local-history", "Local History", None, true).on_click(cx.listener(move |this, _, _, cx| {
                            this.tab_menu = None;
                            cx.emit(EditorEvent::ShowHistory(path.clone()));
                            cx.notify();
                        }))
                    })
            })
            .child(ui::menu_separator())
            .when(cfg!(target_os = "macos"), |menu| {
                menu.child(row("tab-menu-new-browser", "New Browser Tab", None, true).on_click(cx.listener(
                    |this, _, _window, cx| {
                        this.tab_menu = None;
                        #[cfg(target_os = "macos")]
                        this.new_browser_tab(None, _window, cx);
                        cx.notify();
                    },
                )))
            })
            .child(row("tab-menu-reopen", "Reopen Closed Tab", Some(keys::hint("reopen-tab", cx)), can_reopen).when(can_reopen, |row| {
                row.on_click(cx.listener(|this, _, window, cx| {
                    this.tab_menu = None;
                    this.reopen_closed(window, cx);
                    cx.notify();
                }))
            }));
        Some(ui::context_menu(at, 1, menu))
    }

    /// The right-click menu inside an editor: the editing commands, run on that editor as the
    /// platform menu ran them.
    fn render_text_menu(&self, menu: &TextMenu, cx: &mut Context<Self>) -> impl IntoElement {
        let TextMenu { editor, at, can } = menu;
        let editable = can.is_editable();
        let surface = ui::menu_popup(px(220.), cx).id("editor-text-menu");
        let row = |id: &'static str,
                   label: &'static str,
                   hint: Option<SharedString>,
                   enabled: bool,
                   action: fn() -> Box<dyn Action>| {
            let editor = editor.clone();
            if enabled {
                ui::menu_row(id, false)
            } else {
                ui::menu_row_disabled(id)
            }
            .child(div().flex_1().child(label))
            .children(hint.map(ui::menu_hint))
            .when(enabled, |row| {
                row.on_click(cx.listener(move |this, _, window, cx| {
                    this.text_menu = None;
                    // The action goes to what has focus; make sure that is this editor.
                    let focus = editor.read(cx).focus_handle(cx);
                    window.focus(&focus, cx);
                    window.dispatch_action(action(), cx);
                    cx.notify();
                }))
            })
        };
        let code = (can.has_definition() || can.has_code_actions()).then(|| {
            div()
                .flex()
                .flex_col()
                .when(can.has_definition(), |el| {
                    el.child(row(
                        "text-menu-definition",
                        "Go to Definition",
                        Some(keys::hint("go-to-definition", cx)),
                        true,
                        || Box::new(crate::GoToSymbol),
                    ))
                    .child(row(
                        "text-menu-usages",
                        "Find Usages",
                        Some(keys::hint("find-usages", cx)),
                        true,
                        || Box::new(crate::FindUsages),
                    ))
                })
                .when(can.has_code_actions(), |el| {
                    el.child(row(
                        "text-menu-code-actions",
                        "Show Code Actions",
                        None,
                        editable,
                        || Box::new(ToggleCodeActions),
                    ))
                })
                .child(ui::menu_separator())
        });
        let blame = self.has_git.then(|| {
            let shown = self.tabs.iter().any(|tab| tab.editor == *editor && tab.blamed.is_some());
            let label = if shown { "Hide Git Blame" } else { "Show Git Blame" };
            let hint = Some(keys::hint("git-blame", cx));
            div().flex().flex_col().child(ui::menu_separator()).child(row("text-menu-blame", label, hint, true, || Box::new(crate::ToggleBlame)))
        });
        let popup = surface
            .children(code)
            .child(row(
                "text-menu-cut",
                "Cut",
                Some(ui::shortcut("X")),
                editable && can.is_copyable(),
                || Box::new(Cut),
            ))
            .child(row(
                "text-menu-copy",
                "Copy",
                Some(ui::shortcut("C")),
                can.is_copyable(),
                || Box::new(Copy),
            ))
            .child(row(
                "text-menu-paste",
                "Paste",
                Some(ui::shortcut("V")),
                editable,
                || Box::new(Paste),
            ))
            .child(ui::menu_separator())
            .child(row(
                "text-menu-select-all",
                "Select All",
                Some(ui::shortcut("A")),
                true,
                || Box::new(SelectAll),
            ))
            .children(blame);
        ui::context_menu(*at, 1, popup)
    }

    /// The dropdown with every open tab, for when the row does not show them all.
    fn render_tab_list(&self, order: &[Tab], cx: &mut Context<Self>) -> impl IntoElement {
        let rows = order.iter().enumerate().map(|(pos, tab)| {
            let tab = *tab;
            let (icon, title, detail) = match tab {
                Tab::File(ix) => {
                    let file = &self.tabs[ix];
                    (ui::file_icon(file_icons::for_file(&file.name)).into_any_element(), file.name.clone(), file.repo.clone())
                }
                Tab::View(ix) => {
                    let view = &self.views[ix];
                    let icon = view.icon.render(cx);
                    (icon, (view.title)(cx), SharedString::default())
                }
            };
            ui::menu_row(ui::eid("editor-tab-list-item", pos), self.active == Some(tab))
                .aria_label(title.clone())
                .child(icon)
                .child(div().flex_1().min_w_0().truncate().child(title))
                .child(ui::menu_hint(detail.to_string()))
                .on_click(cx.listener(move |this, _, window, cx| this.activate_tab(tab, true, window, cx)))
        });
        let surface = ui::popup()
            .w(px(300.))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.tab_list_open = false;
                cx.notify();
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    this.tab_list_open = false;
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(div().id("editor-tab-list-items").flex().flex_col().max_h(px(420.)).overflow_y_scroll().children(rows));
        div().absolute().top(px(28.)).right(px(6.)).child(deferred(ui::pop_menu("editor-tab-list-popup", surface)).with_priority(1))
    }
}

impl EditorPane {
    /// Under the code: where the file is, where the cursor is, the language, and whether the
    /// file is saved.
    fn render_file_bar(tab: &OpenFile, cx: &App) -> impl IntoElement {
        let at = tab.editor.read(cx).cursor_position();
        let path = std::iter::once(tab.repo.as_ref()).chain(tab.rel.split('/')).filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" / ");
        let saved = match () {
            _ if tab.loading => "",
            _ if tab.saving => "Saving…",
            _ if tab.modified => "Not saved",
            _ => "Saved",
        };
        let part = || div().flex_none();
        div()
            .id("editor-file-bar")
            .flex()
            .flex_none()
            .items_center()
            .gap(px(18.))
            .h(px(28.))
            .px(px(14.))
            .border_t_1()
            .border_color(theme::border())
            .text_size(theme::font_small())
            .text_color(theme::muted())
            .child(div().flex_1().min_w_0().truncate().child(path))
            .child(part().child(format!("{}:{}", at.line + 1, at.character + 1)))
            .child(part().child(language_label(api::language_for(&tab.path))))
            .child(part().child(saved))
    }
}

/// What a language of the highlighter is called.
fn language_label(id: &str) -> SharedString {
    match id {
        "php" | "html" | "css" | "scss" | "json" | "yaml" | "toml" | "sql" | "xml" | "ini" | "tsx" => id.to_uppercase().into(),
        "javascript" => "JavaScript".into(),
        "typescript" => "TypeScript".into(),
        "csharp" => "C#".into(),
        "cpp" => "C++".into(),
        "bash" => "Shell".into(),
        "env" => ".env".into(),
        "cmake" => "CMake".into(),
        "graphql" => "GraphQL".into(),
        "make" => "Makefile".into(),
        "proto" => "Protobuf".into(),
        "text" | "plain" | "" => "Text".into(),
        _ => {
            let mut letters = id.chars();
            letters.next().map(|first| first.to_uppercase().chain(letters).collect::<String>()).unwrap_or_default().into()
        }
    }
}

impl Render for EditorPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let message = |text: SharedString| {
            div().flex_1().flex().items_center().justify_center().px(px(24.)).text_color(theme::muted()).child(text)
        };
        let empty = self.render_empty(cx);
        let file = match self.active {
            Some(Tab::File(ix)) => self.tabs.get(ix).map(|tab| (ix, tab)),
            _ => None,
        };
        let body = match file {
            None => empty,
            Some((ix, tab)) => match &tab.error {
                Some(error) => message(error.clone()).into_any_element(),
                None => {
                    let (mono, mono_size) = (
                        cx.theme().mono_font_family.clone(),
                        cx.theme().mono_font_size,
                    );
                    let pane = cx.weak_entity();
                    let blame = tab.blamed.as_ref().map(|blamed| {
                        let (pane, path) = (pane.clone(), tab.path.clone());
                        blame_column::column(&tab.editor, blamed.blame.as_ref(), window, cx, move |hash, _, cx| {
                            pane.update(cx, |_, cx| cx.emit(EditorEvent::ShowCommit { path: path.clone(), hash })).ok();
                        })
                    });
                    let editor = move || {
                        let (pane, state) = (pane.clone(), tab.editor.clone());
                        let code = div().flex_1().min_w_0().h_full().child(
                            Editor::new(&tab.editor)
                                // Draw the menu ourselves; an empty native menu is not shown.
                                .context_menu(move |menu, window, cx| {
                                    let at = window.mouse_position();
                                    let can = state.read(cx).context_menu_capabilities();
                                    let editor = state.clone();
                                    pane.update(cx, |this, cx| {
                                        this.tab_menu = None;
                                        this.text_menu = Some(TextMenu { editor, at, can });
                                        cx.notify();
                                    })
                                    .ok();
                                    menu
                                })
                                .appearance(false)
                                .bordered(false)
                                .h_full()
                                .font_family(mono.clone())
                                .font_features(FontFeatures::disable_ligatures())
                                .text_size(mono_size)
                                .text_color(theme::hsla(theme::CODE_PLAIN)),
                        );
                        // Reversed: the column is left of the code, and laid out after it.
                        div().flex_1().min_w_0().min_h_0().flex().flex_row_reverse().child(code).children(blame)
                    };
                    let content = match (&tab.markdown, &self.preview_actions) {
                        (Some(doc), Some(actions)) => {
                            let preview = div()
                                .id("md-preview")
                                .flex_1()
                                .min_w_0()
                                .min_h_0()
                                .pt(px(24.))
                                .child(markdown_preview::preview(doc, &tab.path, actions.clone()));
                            div()
                                .flex_1()
                                .min_h_0()
                                .flex()
                                .flex_col()
                                .child(self.render_md_toolbar(ix, doc, cx))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_h_0()
                                        .flex()
                                        .when(doc.mode.shows_editor(), |row| row.child(editor()))
                                        .when(doc.mode == MdMode::Split, |row| {
                                            row.child(div().w(px(1.)).h_full().flex_none().bg(theme::border()))
                                        })
                                        .when(doc.mode.shows_preview(), |row| row.child(preview)),
                                )
                                .into_any_element()
                        }
                        _ => match tab.scripts.as_ref().filter(|scripts| !scripts.is_empty()) {
                            Some(scripts) => {
                                let pane = cx.entity().downgrade();
                                let bar = scripts_bar::bar(scripts, move |script, _, cx| {
                                    pane.update(cx, |this, cx| this.run_script(ix, script, cx)).ok();
                                });
                                div().flex_1().min_h_0().flex().flex_col().child(bar).child(editor()).into_any_element()
                            }
                            None => editor().into_any_element(),
                        },
                    };
                    // over the editor and not in its place: the editor keeps the focus
                    let content = if tab.loading {
                        let reading = div().absolute().top_0().left_0().size_full().flex().child(ui::loading_area("Reading…"));
                        div().relative().flex_1().min_h_0().flex().flex_col().child(content).child(reading).into_any_element()
                    } else {
                        content
                    };
                    let content = match &tab.disk_change {
                        Some(change) => div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .child(self.render_disk_bar(tab, change, cx))
                            .child(content)
                            .into_any_element(),
                        None => content,
                    };
                    let bar = tab.markdown.as_ref().is_none_or(|doc| doc.mode.shows_editor()).then(|| Self::render_file_bar(tab, cx));
                    div().flex_1().min_h_0().flex().flex_col().child(content).children(bar).into_any_element()
                }
            },
        };
        let body = match self.active {
            Some(Tab::View(ix)) => match self.views.get(ix) {
                Some(view) => div().flex_1().min_h_0().child(view.view.clone()).into_any_element(),
                None => body,
            },
            _ => body,
        };
        let show_tabs = !self.tabs.is_empty() || !self.views.is_empty();

        let menu = self
            .tab_menu
            .clone()
            .and_then(|(id, at)| self.render_tab_menu(&id, at, cx));
        let text_menu = self
            .text_menu
            .as_ref()
            .map(|menu| self.render_text_menu(menu, cx));
        let link_menu = self.render_link_menu(cx);
        div()
            .size_full()
            .min_w_0()
            .flex()
            .flex_col()
            .when(show_tabs, |pane| pane.child(self.render_tabs(window, cx)))
            .child(body)
            .children(menu)
            .children(text_menu)
            .children(link_menu)
    }
}

/// The file a view tab shows, by the tab's key: a picture, a PDF or a video. `None` for the others.
fn file_of_view(key: &str) -> Option<&Path> {
    ["image:", "pdf:", "video:"].iter().find_map(|kind| key.strip_prefix(kind)).map(Path::new)
}

/// Whether `path` was deleted. Not when the whole repo it is in is gone (a disk that was
/// disconnected, a worktree that is being removed): that says nothing about the file.
fn is_deleted(path: &Path, roots: &[PathBuf]) -> bool {
    matches!(path.try_exists(), Ok(false)) && roots.iter().filter(|root| path.starts_with(root)).all(|root| root.exists())
}

#[cfg(test)]
mod view_files {
    use super::file_of_view;
    use std::path::Path;

    #[test]
    fn pictures_pdfs_and_videos_have_a_file() {
        for key in ["image:/w/a.x", "pdf:/w/a.x", "video:/w/a.x"] {
            assert_eq!(file_of_view(key), Some(Path::new("/w/a.x")), "{key}");
        }
        assert_eq!(file_of_view("diff:/w/a.x"), None);
    }
}

/// Needs GPUI's test windows: `cargo test -p tandom --features driver moved_files`.
#[cfg(all(test, feature = "driver"))]
mod moved_files {
    use gpui_kit::{TestAppContext, VisualTestContext};

    use super::{EditorPane, RepoRoot};
    use tandom_core::api;

    #[gpui_kit::test]
    fn keep_their_tab_and_its_unsaved_text(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(gpui_kit::component::init);
        let dir = std::env::temp_dir().join(format!("tandom-moved-tab-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("app")).unwrap();
        std::fs::create_dir_all(dir.join("to")).unwrap();
        let (from, to) = (dir.join("app/a.txt"), dir.join("to/app/a.txt"));
        std::fs::write(&from, "on disk").unwrap();
        let root = RepoRoot { name: "repo".into(), dir: dir.clone() };
        let window = cx.add_window(|_, _| EditorPane::new(vec![root]));
        let pane = window.root(cx).unwrap();
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        pane.update_in(cx, |pane, window, cx| pane.open(from.clone(), None, true, window, cx));
        cx.run_until_parked();
        pane.update_in(cx, |pane, window, cx| {
            assert_eq!(pane.tabs[0].on_disk, "on disk");
            pane.tabs[0].editor.update(cx, |editor, cx| editor.set_value("typed", window, cx));
            pane.tabs[0].modified = true;
        });

        // The folder it is in moves.
        let (moves, error) = api::move_into(&dir.join("to"), &[dir.join("app")]);
        assert_eq!(error, None);
        pane.update_in(cx, |pane, window, cx| {
            pane.files_moved(&moves, window, cx);
            assert_eq!(pane.active_file(), Some(to.clone()));
            assert_eq!(pane.tabs[0].rel, "to/app/a.txt");
            assert!(pane.has_modified());
            pane.save_all_now(cx);
            assert!(!pane.has_modified());
        });
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "typed");
        assert!(!from.exists(), "not written to where it was");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Needs GPUI's test windows: `cargo test -p tandom --features driver deleted_files`.
#[cfg(all(test, feature = "driver"))]
mod deleted_files {
    use std::path::{Path, PathBuf};

    use gpui_kit::{Entity, TestAppContext, VisualTestContext};

    use super::{EditorPane, RepoRoot, DELETED_RECHECK};

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tandom-deleted-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("app")).unwrap();
        for file in ["a.txt", "b.txt", "app/c.txt", "app/d.png"] {
            std::fs::write(dir.join(file), "on disk").unwrap();
        }
        dir
    }

    fn open<'a>(dir: &Path, files: &[&str], cx: &'a mut TestAppContext) -> (Entity<EditorPane>, VisualTestContext) {
        cx.executor().allow_parking();
        cx.update(gpui_kit::component::init);
        let root = RepoRoot { name: "repo".into(), dir: dir.to_path_buf() };
        let window = cx.add_window(|_, _| EditorPane::new(vec![root]));
        let pane = window.root(cx).unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        for file in files {
            pane.update_in(&mut cx, |pane, window, cx| pane.open(dir.join(file), None, true, window, cx));
            cx.run_until_parked();
        }
        (pane, cx)
    }

    fn poll(pane: &Entity<EditorPane>, cx: &mut VisualTestContext) {
        pane.update_in(cx, |pane, window, cx| pane.reload_from_disk(window, cx));
        cx.run_until_parked();
    }

    fn recheck(cx: &mut VisualTestContext) {
        cx.executor().advance_clock(DELETED_RECHECK * 2);
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn recent_files_are_the_other_ones_that_are_still_there(cx: &mut TestAppContext) {
        let dir = folder("recent");
        let (pane, mut cx) = open(&dir, &["a.txt", "b.txt", "app/c.txt", "app/d.png", "a.txt"], cx);
        let cx = &mut cx;
        let paths = |files: &[&str]| files.iter().map(|file| dir.join(file)).collect::<Vec<_>>();
        pane.read_with(cx, |pane, _| assert_eq!(pane.recent_elsewhere(), paths(&["app/d.png", "app/c.txt", "b.txt"])));
        // a closed file stays in the list, a deleted one does not
        pane.update_in(cx, |pane, window, cx| pane.close(1, window, cx));
        std::fs::remove_file(dir.join("app/c.txt")).unwrap();
        pane.read_with(cx, |pane, _| assert_eq!(pane.recent_elsewhere(), paths(&["app/d.png", "b.txt"])));
        let saved = crate::ui_state::TicketUi { files: paths(&["a.txt", "b.txt"]), active: Some(dir.join("a.txt")), recent: paths(&["a.txt", "app/d.png", "b.txt"]), ..Default::default() };
        let root = RepoRoot { name: "repo".into(), dir: dir.clone() };
        let restored = pane.update_in(cx, |_, window, cx| {
            let pane = gpui_kit::AppContext::new(cx, |_| EditorPane::new(vec![root]));
            pane.update(cx, |pane, cx| pane.restore(&saved, window, cx));
            pane
        });
        restored.read_with(cx, |pane, _| assert_eq!(pane.recent(), saved.recent));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui_kit::test]
    fn by_another_program_close_their_tab_unless_it_has_unsaved_text(cx: &mut TestAppContext) {
        let dir = folder("outside");
        let (pane, mut cx) = open(&dir, &["a.txt", "b.txt", "app/c.txt", "app/d.png", "never-there.txt"], cx);
        let cx = &mut cx;
        pane.update(cx, |pane, _| pane.tabs[1].modified = true);
        for file in ["a.txt", "b.txt", "app/c.txt", "app/d.png"] {
            std::fs::remove_file(dir.join(file)).unwrap();
        }
        poll(&pane, cx);
        // Written again right away, as some programs save.
        std::fs::write(dir.join("app/c.txt"), "again").unwrap();
        recheck(cx);
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.open_paths(), [dir.join("b.txt"), dir.join("app/c.txt"), dir.join("never-there.txt")]);
            assert!(pane.views.is_empty());
        });

        // The whole repo is gone: that says nothing about its files.
        std::fs::remove_dir_all(&dir).unwrap();
        poll(&pane, cx);
        recheck(cx);
        assert_eq!(pane.read_with(cx, |pane, _| pane.tabs.len()), 3);
    }

    #[gpui_kit::test]
    fn in_the_tree_close_their_tabs_at_once(cx: &mut TestAppContext) {
        let dir = folder("tree");
        let (pane, mut cx) = open(&dir, &["a.txt", "app/c.txt", "app/d.png"], cx);
        let cx = &mut cx;
        pane.update_in(cx, |pane, window, cx| pane.files_deleted(&[dir.join("app")], window, cx));
        pane.read_with(cx, |pane, _| {
            assert_eq!(pane.active_file(), Some(dir.join("a.txt")));
            assert!(pane.tabs.len() == 1 && pane.views.is_empty());
        });
        let _ = std::fs::remove_dir_all(&dir);
    }
}
