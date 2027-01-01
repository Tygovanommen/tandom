//! The popup above the input that completes the word being typed: a helper (subagent), file or folder
//! after an `@`, the helpers first, a skill or command after a `/` that starts the prompt (subagents and commands:
//! Claude Code only; see "Slash commands" in `tandom_core::claude`). Up and Down choose, Enter or
//! Tab puts the choice in the prompt (Tab goes into a folder), Escape closes the popup until
//! another word is started. The panel's own commands ([`PanelCommand`]) are carried out at once.
//!
//! The popup never takes the keyboard: the input keeps it, and the card around the input sees
//! its keys first ([`ClaudePanel::completion_key`]). What is shown is checked against the input
//! each time ([`ClaudePanel::live_completion`]), so a cursor moved away from the word leaves
//! nothing to pick by mistake.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tandom_core::api;
use tandom_core::{helpers, search};

use super::logic::{self, CompletionKind, PanelCommand, Trigger};
use super::render::popover_surface;
use super::ClaudePanel;
use crate::theme::px;
use crate::{access, assets, file_icons, theme, ui};

/// How many files a search offers.
const FILE_LIMIT: usize = 30;
/// How long typing must pause before the files are searched.
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(60);
/// The CLI is asked again what it offers when the popup opens this long after the last time.
const CATALOG_AGE: Duration = Duration::from_secs(60);
/// The popup shows this many rows; the rest scroll.
const VISIBLE_ROWS: f32 = 8.;
const ROW_HEIGHT: f32 = 30.;

/// The popup of one input, while it is open.
pub(super) struct Completion {
    /// The session whose input it completes.
    session: u64,
    /// The word it was last filled for.
    trigger: Trigger,
    rows: Vec<Row>,
    selected: usize,
    /// The files are still being searched: the rows are those of the previous query.
    searching: bool,
    /// Enter or Tab was pressed while the files were searched: pick the best one once it is
    /// known, not a row of the previous query.
    pick_when_found: bool,
    /// Stops the search that is running when the query changes or the popup closes.
    cancel: Arc<AtomicBool>,
    scroll: ScrollHandle,
}

#[derive(Clone, Copy)]
enum RowIcon {
    File(&'static str),
    /// A folder or a subagent: a glyph in one colour.
    Glyph(&'static str),
}

struct Row {
    /// The file's name, or the command with its `/`.
    name: SharedString,
    /// What can be typed after a command. Shown on the selected row only: next to every name it
    /// would leave no room for what the commands do.
    hint: SharedString,
    /// The folder the file is in, or what the command does.
    detail: SharedString,
    /// What replaces the typed word.
    insert: String,
    /// What Enter leaves alone when it is all that was typed: the command's name.
    exact: Option<String>,
    /// What Tab puts there for a folder: its path, to go on in it.
    into: Option<String>,
    /// The panel does this itself; nothing is put in the prompt.
    action: Option<PanelCommand>,
    icon: Option<RowIcon>,
}

impl Row {
    fn path(hit: &search::FileHit, ticket_dir: &Path) -> Row {
        let shown = logic::mention_path(&hit.path, ticket_dir);
        let (folder, name) = shown.rsplit_once('/').unwrap_or(("", shown.as_str()));
        let (name, folder) = (name.to_string(), folder.to_string());
        let path = if hit.is_dir { format!("{shown}/") } else { shown };
        Row {
            icon: Some(if hit.is_dir { RowIcon::Glyph(file_icons::for_folder(false)) } else { RowIcon::File(file_icons::for_file(&name)) }),
            name: if hit.is_dir { format!("{name}/") } else { name }.into(),
            hint: SharedString::default(),
            detail: folder.into(),
            insert: logic::mention_text(&path),
            exact: None,
            // a path in quotes can not be typed on in
            into: (hit.is_dir && !path.contains(char::is_whitespace)).then(|| format!("@{path}")),
            action: None,
        }
    }

    fn is_agent(&self) -> bool {
        matches!(self.icon, Some(RowIcon::Glyph(assets::ICON_SPARKLES)))
    }

    fn agent(agent: api::AgentEntry) -> Row {
        Row {
            name: agent.name.clone().into(),
            hint: SharedString::default(),
            detail: agent.description.clone().into(),
            insert: format!("@agent-{} ", agent.name),
            exact: None,
            into: None,
            action: None,
            icon: Some(RowIcon::Glyph(assets::ICON_SPARKLES)),
        }
    }
}

/// What a key does to the popup.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum CompletionKey {
    Up,
    Down,
    /// Enter: picks, unless the command is typed out already (then the prompt is sent).
    Enter,
    /// Tab: picks; a folder is gone into.
    Tab,
    Escape,
}

impl ClaudePanel {
    /// The text of session `key`'s input changed: open, refill or close its popup.
    pub(super) fn update_completion(&mut self, key: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.sessions.iter().find(|session| session.key == key) else {
            return;
        };
        let commands = session.info.provider.runs_claude_code();
        let trigger = {
            let input = session.input.read(cx);
            logic::completion_trigger(&input.value(), input.cursor(), commands)
        };
        let Some(trigger) = trigger else {
            self.close_completion();
            self.completion_closed = None;
            return;
        };
        // Escape closed it for this word
        if self.completion_closed == Some((key, trigger.start)) {
            return;
        }
        self.completion_closed = None;
        // the popup is about this already (a key brought it up to date before the change came)
        if self.completion.as_ref().is_some_and(|open| open.session == key && open.trigger == trigger) {
            return;
        }
        let same_word = self.completion.as_ref().is_some_and(|open| {
            open.session == key && open.trigger.kind == trigger.kind && open.trigger.start == trigger.start
        });
        if !same_word {
            self.close_completion();
            self.opened += 1;
            self.completion = Some(Completion {
                session: key,
                trigger: trigger.clone(),
                rows: Vec::new(),
                selected: 0,
                searching: false,
                pick_when_found: false,
                cancel: Arc::new(AtomicBool::new(false)),
                scroll: ScrollHandle::new(),
            });
        }
        if let Some(open) = &mut self.completion {
            open.trigger = trigger.clone();
        }
        if !same_word && commands {
            self.read_catalog(key, window, cx);
        }
        match trigger.kind {
            CompletionKind::Command => {
                self.fill_commands();
                if !same_word {
                    self.read_commands(cx);
                }
            }
            CompletionKind::File => self.search_files(trigger.query, window, cx),
        }
    }

    pub(super) fn close_completion(&mut self) {
        if let Some(open) = self.completion.take() {
            open.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// The commands that match what was typed, from what is known now.
    fn fill_commands(&mut self) {
        let Some(open) = &mut self.completion else {
            return;
        };
        let matching = logic::matching_commands(
            &self.catalog.commands,
            self.commands_reported.as_deref(),
            &self.commands_found,
            &open.trigger.query,
        );
        let workspace = &self.ctx.workspace_key;
        open.rows = matching
            .into_iter()
            .filter(|command| self.settings.skills_off.is_on(&command.name, workspace))
            .map(|command| {
                let action = PanelCommand::named(&command.name);
                Row {
                    name: format!("/{}", command.name).into(),
                    hint: command.hint.into(),
                    detail: command.description.into(),
                    insert: format!("/{} ", command.name),
                    // the panel's own are never sent
                    exact: action.is_none().then_some(command.name),
                    into: None,
                    action,
                    icon: None,
                }
            })
            .collect();
        open.selected = 0;
        open.scroll.scroll_to_item(0);
    }

    /// Asks the CLI (off the UI thread) for its commands and subagents, unless it was just asked.
    /// Until it answers, or when it can not, there is what is on disk.
    fn read_catalog(&mut self, key: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.catalog_read.is_some_and(|at| at.elapsed() < CATALOG_AGE) {
            return;
        }
        let Some(options) = self.sessions.iter().find(|session| session.key == key).map(|session| self.options_for(&session.info)) else {
            return;
        };
        self.catalog_read = Some(Instant::now());
        let cwd = self.ctx.ticket_dir.clone();
        cx.spawn_in(window, async move |this, cx| {
            let read = cx.background_spawn(async move { api::read_catalog(&cwd, &options) }).await;
            this.update_in(cx, |this, window, cx| {
                let catalog = match read {
                    Ok(catalog) => catalog,
                    Err(error) => {
                        tandom_core::log::warn(&format!("The commands of Claude: {error}"));
                        return;
                    }
                };
                if this.catalog == catalog {
                    return;
                }
                this.catalog = catalog;
                // a choice made in the meantime stays; a search that runs sees the new list itself
                let Some(open) = this.completion.as_ref().filter(|open| open.selected == 0 && !open.searching) else {
                    return;
                };
                match open.trigger.kind {
                    CompletionKind::Command => this.fill_commands(),
                    CompletionKind::File => {
                        let query = open.trigger.query.clone();
                        this.search_files(query, window, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Reads the skills and commands on disk (off the UI thread): all there is to offer before
    /// the CLI has listed its own. Done when the panel
    /// opens, so that the first `/` has them, and again each time the popup opens.
    pub(super) fn read_commands(&mut self, cx: &mut Context<Self>) {
        let projects: Vec<PathBuf> =
            std::iter::once(self.ctx.ticket_dir.clone()).chain(self.ctx.add_dirs.iter().cloned()).collect();
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move { api::slash_commands(&dirs::home_dir().unwrap_or_default(), &projects) })
                .await;
            this.update(cx, |this, cx| {
                if this.commands_found == found {
                    return;
                }
                this.commands_found = found;
                if this.completion.as_ref().is_some_and(|open| open.trigger.kind == CompletionKind::Command) {
                    this.fill_commands();
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// The CLI listed what a prompt of this ticket can start with.
    pub(super) fn commands_reported(&mut self, names: Vec<String>, cx: &mut Context<Self>) {
        if self.commands_reported.as_ref() == Some(&names) {
            return;
        }
        self.commands_reported = Some(names);
        if self.completion.as_ref().is_some_and(|open| open.trigger.kind == CompletionKind::Command) {
            self.fill_commands();
            cx.notify();
        }
    }

    /// Finds the files and folders of the ticket for `query` ([`search::complete_path`]) off the UI
    /// thread, and the subagents that match. The rows of the previous query stay until the new
    /// ones are there.
    fn search_files(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &mut self.completion else {
            return;
        };
        open.cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        open.cancel = cancel.clone();
        open.pick_when_found = false;
        open.searching = true;
        let key = open.session;
        let claude = self.sessions.iter().any(|session| session.key == key && session.info.provider.runs_claude_code());
        let ticket_dir = self.ctx.ticket_dir.clone();
        // a plain folder has no repos: the folder itself
        let roots = if self.ctx.add_dirs.is_empty() { vec![ticket_dir.clone()] } else { self.ctx.add_dirs.clone() };
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(SEARCH_DEBOUNCE).await;
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let flag = cancel.clone();
            let typed = query.clone();
            let (mut rows, own) = cx
                .background_spawn(async move {
                    let files = search::complete_path(&ticket_dir, &roots, &typed, FILE_LIMIT, &flag);
                    let rows = files.iter().map(|hit| Row::path(hit, &ticket_dir)).collect::<Vec<_>>();
                    (rows, if claude { helpers::list(&helpers::dir()) } else { Vec::new() })
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                // a newer query was typed, or the popup closed, while this one ran
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                if claude {
                    let off = helpers::denied(&own, &this.settings.helpers, &this.ctx.workspace_key);
                    let agents = logic::offered_agents(helpers::entries(&own), &this.catalog.agents, &off);
                    rows.splice(0..0, logic::matching_agents(&agents, &query).into_iter().map(Row::agent));
                }
                let Some(open) = &mut this.completion else {
                    return;
                };
                open.rows = rows;
                open.selected = 0;
                open.searching = false;
                open.scroll.scroll_to_item(0);
                if std::mem::take(&mut open.pick_when_found) {
                    this.accept_completion(0, false, window, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The popup, when it still is about the word at the cursor of the input that is shown.
    fn live_completion(&self, cx: &App) -> Option<&Completion> {
        let open = self.completion.as_ref()?;
        let session = self.sessions.get(self.active).filter(|session| session.key == open.session)?;
        let input = session.input.read(cx);
        let now = logic::completion_trigger(&input.value(), input.cursor(), true)?;
        (now == open.trigger).then_some(open)
    }

    /// Brings the popup up to date with the input that is shown, when a key arrives before the
    /// input's change did (keys that come in one go, as pasted or replayed ones do): the key is
    /// then about what is typed, not about what the popup last heard of.
    fn catch_up_completion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.sessions.get(self.active) else {
            return;
        };
        let key = session.key;
        let now = {
            let input = session.input.read(cx);
            logic::completion_trigger(&input.value(), input.cursor(), session.info.provider.runs_claude_code())
        };
        let known = self.completion.as_ref().filter(|open| open.session == key).map(|open| &open.trigger);
        if now.as_ref() != known {
            self.update_completion(key, window, cx);
        }
    }

    /// A key pressed in the input. `true`: the popup used it, and the input must not.
    pub(super) fn completion_key(&mut self, pressed: CompletionKey, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.catch_up_completion(window, cx);
        let Some(open) = self.live_completion(cx) else {
            return false;
        };
        let (key, start, count, selected) = (open.session, open.trigger.start, open.rows.len(), open.selected);
        // the command is typed out in full: Enter sends it
        let typed_out = open.rows.get(selected).is_some_and(|row| row.exact.as_deref() == Some(open.trigger.query.as_str()));
        if pressed == CompletionKey::Escape {
            self.close_completion();
            self.completion_closed = Some((key, start));
            cx.notify();
            return true;
        }
        // the files of this word are not known yet: pick once they are
        if open.searching && matches!(pressed, CompletionKey::Enter | CompletionKey::Tab) {
            if let Some(open) = &mut self.completion {
                open.pick_when_found = true;
            }
            return true;
        }
        if count == 0 {
            return false;
        }
        let step = |to: usize| (to + count) % count;
        match pressed {
            CompletionKey::Up | CompletionKey::Down => {
                let to = if pressed == CompletionKey::Up { step(selected + count - 1) } else { step(selected + 1) };
                if let Some(open) = &mut self.completion {
                    open.selected = to;
                    open.scroll.scroll_to_item(to);
                }
                cx.notify();
                true
            }
            CompletionKey::Enter if typed_out => false,
            CompletionKey::Enter | CompletionKey::Tab => {
                self.accept_completion(selected, pressed == CompletionKey::Tab, window, cx);
                true
            }
            CompletionKey::Escape => false,
        }
    }

    /// A key is about to move the cursor of the input: when the popup is open, draw again once
    /// it has, so that a popup whose word the cursor left goes.
    pub(super) fn completion_moved(&mut self, cx: &mut Context<Self>) {
        if self.completion.is_some() {
            cx.notify();
        }
    }

    /// Puts row `ix` in the prompt, in place of the word that was typed; with `into`, a folder so
    /// that the popup goes on with what is in it. A command of the panel's own is carried out.
    fn accept_completion(&mut self, ix: usize, into: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((key, start, insert, action)) = self.live_completion(cx).and_then(|open| {
            let row = open.rows.get(ix)?;
            let insert = match (&row.into, row.action) {
                (_, Some(_)) => String::new(),
                (Some(path), None) if into => path.clone(),
                _ => row.insert.clone(),
            };
            Some((open.session, open.trigger.start, insert, row.action))
        }) else {
            return;
        };
        self.close_completion();
        if let Some(session) = self.sessions.iter().find(|session| session.key == key) {
            session.input.update(cx, |input, cx| {
                let cursor = input.cursor();
                input.set_selected_range(start..cursor, cx);
                input.replace(insert, window, cx);
                input.focus(window, cx);
            });
        }
        match action {
            Some(PanelCommand::Clear) => self.new_session(window, cx),
            Some(PanelCommand::Resume) => self.open_history(true, window, cx),
            None => {}
        }
        cx.notify();
    }

    /// The popup of session `key`'s input, to hang above the input's card.
    pub(super) fn render_completion(&self, key: u64, cx: &mut Context<Self>) -> Option<AnyElement> {
        let open = self.live_completion(cx).filter(|open| open.session == key)?;
        let files = open.trigger.kind == CompletionKind::File;
        // nothing to say about a `/` word that is no command: it may be the start of a sentence
        if open.rows.is_empty() && !files {
            return None;
        }
        let rows = open.rows.iter().enumerate().map(|(ix, row)| {
            let selected = ix == open.selected;
            // the files under a title of their own, below the helpers; in one child with the first
            // of them, as the list scrolls to a row by its place
            let title = (ix > 0 && !row.is_agent() && open.rows[ix - 1].is_agent()).then(|| ui::menu_title("Files"));
            let line = ui::menu_row(("claude-complete-row", ix), selected)
                .in_list()
                .role(Role::ListBoxOption)
                .aria_label(row.name.clone())
                .aria_description(row.detail.clone())
                .h(px(ROW_HEIGHT))
                .children(row.icon.map(|icon| match icon {
                    RowIcon::File(path) => ui::file_icon(path).into_any_element(),
                    RowIcon::Glyph(path) => ui::glyph(path, theme::icon_size(), theme::text_soft()).into_any_element(),
                }))
                .child(div().flex_none().max_w_full().truncate().font_weight(FontWeight::MEDIUM).when(!files, |name| name.font_family(theme::MONO_FONT)).child(row.name.clone()))
                .when(selected && !row.hint.is_empty(), |line| {
                    line.child(
                        div()
                            .flex_none()
                            .max_w(relative(0.3))
                            .truncate()
                            .text_size(theme::font_small())
                            .text_color(theme::text_soft())
                            .child(row.hint.clone()),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_right()
                        .truncate()
                        .text_size(theme::font_small())
                        .text_color(if selected { theme::text_soft() } else { theme::muted() })
                        .child(row.detail.clone()),
                )
                .on_click(cx.listener(move |this, _, window, cx| this.accept_completion(ix, false, window, cx)));
            v_flex().flex_none().children(title).child(line)
        });
        let note = |text: &'static str| div().px_2().pb(px(6.)).text_color(theme::muted()).child(text);
        let body = if !open.rows.is_empty() {
            v_flex()
                .id("claude-complete-rows")
                .max_h(px(ROW_HEIGHT * VISIBLE_ROWS))
                .overflow_y_scroll()
                .track_scroll(&open.scroll)
                .children(rows)
                .into_any_element()
        } else if open.searching {
            div().px_2().pb(px(6.)).child(ui::loading("Searching…")).into_any_element()
        } else {
            note("No file matches").into_any_element()
        };
        let title = match open.rows.first() {
            Some(first) if files && first.is_agent() => "Helpers",
            _ if files => "Files",
            _ => "Commands",
        };
        let keys = open.rows.get(open.selected).filter(|_| files).map(|row| {
            let keys = if row.is_agent() { "↩ asks this helper" } else { "↩ adds the path    ⇥ opens a folder" };
            div().px(px(10.)).pt(px(8.)).pb(px(4.)).text_size(theme::font_small()).text_color(theme::muted()).child(keys)
        });
        let said = match open.rows.get(open.selected) {
            Some(row) => format!("{} {}, {} of {}", row.name, row.detail, open.selected + 1, open.rows.len()),
            None => "No file matches".to_string(),
        };
        let content = v_flex().w_full().child(ui::menu_title(title)).child(body).children(keys).child(access::announce("claude-complete-said", said));
        let surface = div()
            .id("claude-complete")
            .occlude()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.close_completion();
                cx.notify();
            }))
            .child(popover_surface("claude-complete-surface", self.opened, content, cx));
        // above the card, as wide as it is, over the conversation; a new chat is only a low panel at the
        // top of the window, with the room below it
        let below = self.ctx.chat && !self.wide && !self.started();
        let place = div().absolute().left_0().right_0();
        let place = if below { place.top_full().pt(px(6.)) } else { place.bottom_full().pb(px(6.)) };
        Some(
            deferred(place.child(surface))
                .with_priority(1)
                .into_any_element(),
        )
    }
}
