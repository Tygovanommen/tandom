//! Undoing a turn: the files as they were before each prompt ([`TurnChanges`], from
//! `tandom_core::checkpoint`), whose change each of them is, the Undo and Redo buttons of the
//! Changes card, and telling the agent about it with the next prompt. The turns are kept on disk
//! (`tandom_core::turns`), so they can be undone after a restart too, also one that the restart
//! cut off (`tandom_core::turn_end`).

use std::collections::HashSet;

use tandom_core::checkpoint::{self, FileStep};
use tandom_core::own_writes;
use tandom_core::turn_end::{self, Changed, Cut, Facts};
use tandom_core::turns::{SavedTurn, TurnState};

use super::*;

/// What a turn did to the files of the repos.
pub(super) struct TurnChanges {
    /// [`Session::turn`] of that turn.
    pub(super) turn: u64,
    pub(super) steps: Vec<FileStep>,
    pub(super) state: UndoState,
    /// Of these files, the ones the user worked in during the turn, and another session.
    pub(super) yours: HashSet<PathBuf>,
    pub(super) others: HashSet<PathBuf>,
}

/// What the other sessions of the ticket did during a turn.
#[derive(Default)]
pub(super) struct Others {
    /// The files their tool calls named.
    pub(super) files: HashSet<PathBuf>,
    /// They ran something that can change any file.
    pub(super) ran_commands: bool,
}

/// What a tool call can do to the files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Touches {
    File(PathBuf),
    /// Files it does not name.
    Anything,
}

impl Touches {
    /// `None` for a call that changes nothing.
    pub(super) fn of(name: &str, line: &ToolLine) -> Option<Touches> {
        const READS: [&str; 20] = [
            "Read", "Grep", "Glob", "LS", "WebFetch", "WebSearch", "ToolSearch", "TodoWrite", "AskUserQuestion", "EnterPlanMode",
            "ExitPlanMode", "BashOutput", "KillShell", "TaskOutput", "TaskStop",
            // what a subagent does comes as calls of its own
            "Task", "Agent", "Skill", "mcp__tandom__editor_open", "mcp__tandom__diff_open",
        ];
        match line.kind {
            logic::ToolKind::Edit | logic::ToolKind::Create => Some(line.path.clone().map_or(Touches::Anything, Touches::File)),
            _ if READS.contains(&name) || name.starts_with("mcp__tandom__browser_") => None,
            _ if matches!(name, "mcp__tandom__terminal_read" | "mcp__tandom__terminal_tabs" | "mcp__tandom__files_list" | "mcp__tandom__files_reveal") => None,
            // other worktrees than the one the turn is in
            _ if name.starts_with("mcp__tandom__workspace_") || name.starts_with("mcp__tandom__worktree_") => None,
            _ => Some(Touches::Anything),
        }
    }
}

pub(super) enum UndoState {
    Done,
    /// Git is putting files back.
    Busy,
    /// Undone; restoring `redo` does it again.
    Undone { redo: Vec<FileStep> },
    /// Undone together with this earlier turn, which has the Redo button.
    UndoneWith(u64),
}

/// A turn that ended: its changes are being read. Closed when they are, so the next prompt can
/// wait for it: what that one changes must not count for this one.
pub(super) type Settling = async_channel::Receiver<()>;

/// The Changes card of turn `turn`.
fn card_of(items: &mut [Item], turn: u64) -> Option<(&mut Vec<logic::ChangedFile>, &mut TurnChanges)> {
    items.iter_mut().rev().find_map(|item| match item {
        Item::Changes { files, undo: Some(undo), .. } if undo.turn == turn => Some((files, undo)),
        _ => None,
    })
}

/// The files of the card from what git saw, which also has what a command changed and leaves out
/// what was put back. `known` is what the tool calls named: of those, a file no snapshot has stays
/// (one outside the repos, or that git ignores).
fn card_files(steps: &[FileStep], known: Vec<logic::ChangedFile>, roots: &[(PathBuf, String)], unseen: &HashSet<PathBuf>) -> Vec<logic::ChangedFile> {
    let seen = steps.iter().map(|step| {
        let repo = roots.iter().find(|(dir, _)| *dir == step.repo).map(|(_, name)| name.clone()).unwrap_or_default();
        let change = match (&step.before, &step.after) {
            (None, _) => logic::Change::New,
            (_, None) => logic::Change::Deleted,
            _ => logic::Change::Modified,
        };
        logic::ChangedFile { path: step.full_path(), detail: step.path.clone(), repo, change, added: step.added, removed: step.removed }
    });
    seen.chain(known.into_iter().filter(|file| unseen.contains(&file.path))).collect()
}

impl Session {
    /// The agent works in the files, or something it started does.
    pub(super) fn may_change_files(&self) -> bool {
        self.running || self.agents.busy()
    }

    /// What the user undid or did again since the agent last heard, to go with a prompt.
    pub(super) fn take_undo_notes(&mut self) -> Option<String> {
        let notes: Vec<String> = std::mem::take(&mut self.undo_notes).into_iter().map(|(_, note)| note).collect();
        (!notes.is_empty()).then(|| notes.join("\n"))
    }

    /// What is known of the running (or last) turn; `None` when the files before it are not.
    fn facts(&self, dirs: Vec<PathBuf>, names: Vec<(PathBuf, String)>, named: Vec<PathBuf>) -> Option<Facts> {
        Some(Facts {
            dirs,
            names,
            before: self.turn_before.clone()?,
            named,
            ran_commands: self.ran_commands,
            by_others: self.others.files.clone(),
            others_ran: self.others.ran_commands,
        })
    }

    /// Its turn, or something that left running, or the reading of what it changed is not done.
    fn is_unsettled(&self) -> bool {
        self.used_tools && (self.may_change_files() || self.settling.as_ref().is_some_and(|settling| !settling.is_closed()))
    }

    fn note_undo(&mut self, turn: u64, what: &str, done: &[FileStep]) {
        // undone and done again: the files are as the agent knows them
        if let Some(ix) = self.undo_notes.iter().position(|(noted, _)| *noted == turn) {
            self.undo_notes.remove(ix);
            return;
        }
        const NAMED: usize = 30;
        let mut names: Vec<String> = done.iter().take(NAMED).map(|step| step.full_path().display().to_string()).collect();
        if done.len() > NAMED {
            names.push(format!("and {} more", done.len() - NAMED));
        }
        self.undo_notes.push((turn, format!("[Note from Tandom: the user {what} your earlier changes to these files: {}]", names.join(", "))));
    }
}

impl ClaudePanel {
    /// Reads what the turn of session `key` that just ended changed, for its Changes card. Again
    /// when a background task it left has ended.
    pub(super) fn settle_turn(&mut self, key: u64, cx: &mut Context<Self>) {
        let roots = self.roots();
        let dirs = self.ctx.add_dirs.clone();
        let Some(session) = self.session_mut(key).filter(|session| session.used_tools) else {
            return;
        };
        let (turn, began) = (session.turn, session.turn_began);
        let known: Vec<logic::ChangedFile> = session
            .items
            .iter()
            .skip(session.turn_first_item)
            .find_map(|item| match item {
                Item::Changes { files, .. } => Some(files.clone()),
                _ => None,
            })
            .unwrap_or_default();
        let Some(facts) = session.facts(dirs, roots.clone(), known.iter().map(|file| file.path.clone()).collect()) else {
            return;
        };
        let (done, settling) = async_channel::bounded::<()>(1);
        session.settling = Some(settling);
        cx.spawn(async move |this, cx| {
            let named = known.clone();
            let (seen, unseen) = cx
                .background_spawn(async move {
                    let seen = turn_end::changed(&facts, || own_writes::since(began), None);
                    let mut unseen: HashSet<PathBuf> =
                        named.iter().filter(|file| seen.failed.iter().any(|(dir, _)| file.path.starts_with(dir))).map(|file| file.path.clone()).collect();
                    for file in named.iter().filter(|file| !seen.steps.iter().any(|step| step.full_path() == file.path)) {
                        let in_repo = facts.dirs.iter().find_map(|dir| Some((dir, file.path.strip_prefix(dir).ok()?.to_string_lossy().into_owned())));
                        let hidden = in_repo.is_none_or(|(dir, rel)| !tandom_core::git::is_git_dir(dir) || !tandom_core::git::ignored(dir, &[rel]).is_empty());
                        if hidden {
                            unseen.insert(file.path.clone());
                        }
                    }
                    (seen, unseen)
                })
                .await;
            this.update(cx, |this, cx| {
                if let Some(session) = this.session_mut(key).filter(|session| session.turn == turn) {
                    let files = card_files(&seen.steps, known, &roots, &unseen);
                    let gone = seen.steps.is_empty().then_some(turn);
                    show_changes(session, turn, seen, files);
                    this.keep_turns(key, gone, cx);
                    cx.notify();
                }
            })
            .ok();
            drop(done);
        })
        .detach();
    }

    /// Session `key` is about to go. When that cuts its turn off, keeps on disk what is needed to
    /// undo it, and gives the conversation: [`turn_end::settle`] does the rest once the agent has
    /// stopped, or at the next start. Blocks, for one small file.
    pub(super) fn cut_off(&mut self, key: u64) -> Option<String> {
        let (dirs, names, restoring) = (self.ctx.add_dirs.clone(), self.roots(), self.restoring);
        let session = self.session_mut(key).filter(|session| !restoring && session.is_unsettled())?;
        let id = session.info.id.clone()?;
        // also a call that was under way, but not one that still asks for permission
        let calls = turn_calls(session).filter(|row| row.ok == Some(true) || row.ok.is_none() && row.pending_permission.is_none());
        let named = logic::changed_files(calls.map(|row| &row.line)).into_iter().map(|file| file.path).collect();
        let facts = session.facts(dirs, names, named)?;
        let prompt = match session.items.get(session.turn_first_item) {
            Some(Item::User { text, .. }) => turns::prompt_start(text),
            _ => String::new(),
        };
        let cut = Cut { turn: session.turn, prompt, at: now_unix(), facts, writes: own_writes::since(session.turn_began) };
        // once: quitting comes by here, and so does the panel when it is dropped
        session.turn_before = None;
        if let Err(e) = turn_end::keep(&id, &cut) {
            tandom_core::log::warn(&format!("keeping a turn that was cut off: {e}"));
            return None;
        }
        Some(id)
    }

    /// [`Self::cut_off`] for every session: the panel goes, or Tandom does.
    pub fn cut_all_off(&mut self) -> Vec<String> {
        let keys: Vec<u64> = self.sessions.iter().map(|session| session.key).collect();
        keys.into_iter().filter_map(|key| self.cut_off(key)).collect()
    }

    /// Session `key` made a tool call: what it does to the files is not done by the turns that run
    /// in the other sessions.
    pub(super) fn tell_others(&mut self, key: u64, touches: &Touches) {
        for other in self.sessions.iter_mut().filter(|other| other.key != key && other.may_change_files()) {
            match touches {
                Touches::File(path) => _ = other.others.files.insert(path.clone()),
                Touches::Anything => other.others.ran_commands = true,
            }
        }
    }

    /// Writes what can be undone in session `key` to disk; nothing is left of turn `gone`.
    pub(super) fn keep_turns(&mut self, key: u64, gone: Option<u64>, cx: &mut Context<Self>) {
        let Some((id, turns)) = self.session_mut(key).and_then(|session| Some((session.info.id.clone()?, saved_turns(session)))) else {
            return;
        };
        cx.background_spawn(async move {
            if let Err(e) = turns::keep(&id, turns, gone, now_unix()) {
                tandom_core::log::warn(&format!("keeping the changes of a turn: {e}"));
            }
        })
        .detach();
    }

    /// Files can not be put back now: something works in them.
    pub(super) fn undo_blocked(&self) -> bool {
        self.restoring || self.sessions.iter().any(Session::may_change_files)
    }

    /// The Undo button: asks with the files in view.
    pub(super) fn ask_undo(&mut self, key: u64, turn: u64, window: &mut Window, cx: &mut Context<Self>) {
        let roots = self.roots();
        let accent = theme::hsla(self.ctx.accent);
        let Some(session) = self.session_mut(key) else {
            return;
        };
        let turns: Vec<(u64, Vec<FileStep>)> = session
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Changes { undo: Some(undo), .. } if undo.turn >= turn && matches!(undo.state, UndoState::Done) => Some((undo.turn, undo.steps.clone())),
                _ => None,
            })
            .collect();
        let Some((_, steps)) = turns.first().filter(|(first, _)| *first == turn).cloned() else {
            return;
        };
        let (yours, others) = card_of(&mut session.items, turn).map(|(_, card)| (card.yours.clone(), card.others.clone())).unwrap_or_default();
        let files = Rc::new(card_files(&steps, Vec::new(), &roots, &HashSet::new()));
        let later = turns.len() - 1;
        // these only go back together with the later turns
        let changed_later: HashSet<PathBuf> = turns[1..].iter().flat_map(|(_, steps)| steps.iter().map(FileStep::full_path)).collect();
        let name = session.info.provider.name();
        let panel = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let rows = files.iter().map(|file| {
                let (dir, name) = file.detail.rsplit_once('/').unwrap_or(("", &file.detail));
                let (word, colour) = match file.change {
                    _ if changed_later.contains(&file.path) => ("Changed again in a later turn", theme::muted()),
                    _ if yours.contains(&file.path) => ("You edited it too: your edits go as well", theme::amber_text()),
                    _ if others.contains(&file.path) => ("Another session changed it too", theme::amber_text()),
                    logic::Change::New => ("Will be deleted", theme::red_text()),
                    logic::Change::Deleted => ("Comes back", theme::green_text()),
                    logic::Change::Modified => ("Goes back", theme::muted()),
                };
                let place = [file.repo.as_str(), dir].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join("/");
                ui::box_row()
                    .child(ui::file_icon(file_icons::for_file(name)))
                    .child(div().flex_none().child(name.to_string()))
                    .child(div().flex_1().min_w_0().truncate().text_size(theme::font_small()).text_color(theme::muted()).child(place.replace('/', " / ")))
                    .child(ui::menu_hint(word).text_color(colour))
                    .into_any_element()
            });
            let act = |all: bool| {
                let panel = panel.clone();
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    window.close_dialog(cx);
                    panel.update(cx, |this, cx| this.undo(key, turn, all, cx)).ok();
                }
            };
            let buttons = ui::dialog_footer(ui::cancel_button("undo-cancel", "Cancel", false))
                .when(later > 0, |row| {
                    let label = if later == 1 { "Undo this and the later turn".to_string() } else { format!("Undo this and {later} later turns") };
                    row.child(ui::button("undo-later", label, ui::ButtonKind::Secondary, false).on_click(act(true)))
                })
                .child(ui::button("undo-turn", if later > 0 { "Undo only this turn" } else { "Undo" }, ui::ButtonKind::Primary(accent), false).on_click(act(false)));
            ui::dialog(dialog).title("Undo this turn?").w(px(620.)).overlay_closable(false).child(
                ui::dialog_body()
                    .child(div().text_color(theme::text_soft()).child(format!(
                        "These files go back to how they were before the prompt. Edits made to them in another program while {name} worked go too. \
                         A file that was changed after the turn is left alone. Commits, a database and files git ignores, \
                         such as .env, are not undone. You can redo it."
                    )))
                    .child(div().id("undo-files").max_h(px(260.)).overflow_y_scroll().child(ui::rows_box(rows)))
                    .child(buttons),
            )
        });
    }

    /// Puts back the files of turn `turn`, and with `all` those of the turns after it.
    fn undo(&mut self, key: u64, turn: u64, all: bool, cx: &mut Context<Self>) {
        if self.undo_blocked() {
            return;
        }
        let Some(session) = self.session_mut(key) else {
            return;
        };
        let mut turns = Vec::new();
        let mut chosen = Vec::new();
        for item in &mut session.items {
            if let Item::Changes { undo: Some(undo), .. } = item {
                if (undo.turn == turn || all && undo.turn > turn) && matches!(undo.state, UndoState::Done) {
                    undo.state = UndoState::Busy;
                    chosen.push(undo.turn);
                    turns.push(undo.steps.clone());
                }
            }
        }
        if chosen.is_empty() {
            return;
        }
        let (steps, broken) = checkpoint::combine(&turns);
        self.restore(key, turn, chosen, steps, broken, true, cx);
    }

    /// The Redo button of a turn that was undone.
    pub(super) fn redo(&mut self, key: u64, turn: u64, cx: &mut Context<Self>) {
        if self.undo_blocked() {
            return;
        }
        let Some(session) = self.session_mut(key) else {
            return;
        };
        let mut steps = Vec::new();
        let mut chosen = Vec::new();
        for item in &mut session.items {
            if let Item::Changes { undo: Some(undo), .. } = item {
                match &mut undo.state {
                    UndoState::Undone { redo } if undo.turn == turn => steps = std::mem::take(redo),
                    UndoState::UndoneWith(first) if *first == turn => {}
                    _ => continue,
                }
                undo.state = UndoState::Busy;
                chosen.push(undo.turn);
            }
        }
        if !chosen.is_empty() {
            self.restore(key, turn, chosen, steps, Vec::new(), false, cx);
        }
    }

    /// Restores `steps` in the background and says in the conversation what came of it.
    #[allow(clippy::too_many_arguments)]
    fn restore(&mut self, key: u64, turn: u64, chosen: Vec<u64>, steps: Vec<FileStep>, broken: Vec<FileStep>, undoing: bool, cx: &mut Context<Self>) {
        // what is typed in an editor is saved first, so it counts as a later change
        cx.emit(ClaudePanelEvent::SaveFiles);
        self.restoring = true;
        // a prompt sent meanwhile waits until the files are back
        let (finished, settling) = async_channel::bounded::<()>(1);
        for session in &mut self.sessions {
            session.settling = Some(settling.clone());
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let _finished = finished;
            let tried = steps.clone();
            let result = cx.background_spawn(async move { checkpoint::restore(&steps) }).await;
            this.update(cx, |this, cx| {
                this.restoring = false;
                cx.emit(ClaudePanelEvent::FilesTouched);
                cx.notify();
                let Some(session) = this.session_mut(key) else {
                    return;
                };
                let (done, skipped, failed) = match result {
                    Ok(restored) => (restored.done, restored.skipped, None),
                    Err(message) => (Vec::new(), Vec::new(), Some(message)),
                };
                let worked = !done.is_empty();
                for turn_now in chosen {
                    if let Some((_, card)) = card_of(&mut session.items, turn_now) {
                        card.state = match (undoing, worked) {
                            (true, true) if turn_now == turn => UndoState::Undone { redo: done.iter().map(FileStep::flipped).collect() },
                            (true, true) => UndoState::UndoneWith(turn),
                            (true, false) | (false, true) => UndoState::Done,
                            // nothing could be done again: still undone
                            (false, false) if turn_now == turn => UndoState::Undone { redo: tried.clone() },
                            (false, false) => UndoState::UndoneWith(turn),
                        };
                    }
                }
                if worked {
                    session.note_undo(turn, if undoing { "undid" } else { "put back" }, &done);
                }
                let left: Vec<String> = skipped
                    .iter()
                    .map(|(step, why)| format!("{} ({why})", step.path))
                    .chain(broken.iter().map(|step| format!("{} (changed between the turns)", step.path)))
                    .collect();
                session.items.push(match failed {
                    Some(message) => Item::Error(format!("Nothing was changed. {message}").into()),
                    None => Item::Note(outcome(undoing, done.len(), &left).into()),
                });
                this.keep_turns(key, None, cx);
            })
            .ok();
        })
        .detach();
    }
}

/// "Undid the changes to 3 files. Left alone: a.txt (changed since)."
fn outcome(undoing: bool, done: usize, left: &[String]) -> String {
    let files = if done == 1 { "1 file".to_string() } else { format!("{done} files") };
    let mut text = match (undoing, done) {
        (_, 0) => "No file was changed.".to_string(),
        (true, _) => format!("Undid the changes to {files}."),
        (false, _) => format!("Put the changes to {files} back."),
    };
    if !left.is_empty() {
        const NAMED: usize = 8;
        text.push_str(&format!(" Left alone: {}", left.iter().take(NAMED).cloned().collect::<Vec<_>>().join(", ")));
        if left.len() > NAMED {
            text.push_str(&format!(" and {} more", left.len() - NAMED));
        }
        text.push('.');
    }
    text
}

/// The turns of `session` that can be undone or done again, for the disk.
fn saved_turns(session: &Session) -> Vec<SavedTurn> {
    let mut prompt = String::new();
    let mut saved = Vec::new();
    for item in &session.items {
        match item {
            Item::User { text, .. } => prompt = turns::prompt_start(text),
            Item::Changes { undo: Some(undo), notes, .. } => {
                let state = match &undo.state {
                    UndoState::Done => TurnState::Done,
                    // kept once git is done with it
                    UndoState::Busy => continue,
                    UndoState::Undone { redo } => TurnState::Undone { redo: redo.clone() },
                    UndoState::UndoneWith(turn) => TurnState::UndoneWith { turn: *turn },
                };
                saved.push(SavedTurn {
                    turn: undo.turn,
                    prompt: prompt.clone(),
                    steps: undo.steps.clone(),
                    state,
                    yours: undo.yours.iter().cloned().collect(),
                    others: undo.others.iter().cloned().collect(),
                    notes: notes.iter().map(|note| note.to_string()).collect(),
                    untold: session.undo_notes.iter().find(|(turn, _)| *turn == undo.turn).map(|(_, note)| note.clone()),
                });
            }
            _ => {}
        }
    }
    saved
}

/// Puts the cards of `turns` (kept on disk) in the conversation `items` that was read from the
/// agent's history, and in `untold` what the agent does not know yet.
pub(super) fn put_back(items: &mut Vec<Item>, untold: &mut Vec<(u64, String)>, turns: Vec<SavedTurn>, roots: &[(PathBuf, String)]) {
    let places = {
        let prompts: Vec<(usize, &str)> = items
            .iter()
            .enumerate()
            .filter_map(|(ix, item)| match item {
                Item::User { text, .. } => Some((ix, text.as_ref())),
                _ => None,
            })
            .collect();
        turns::places(&prompts, items.len(), &turns)
    };
    // the last one first, so the other places stay right
    for (at, turn) in places.into_iter().zip(turns).rev() {
        untold.splice(0..0, turn.untold.map(|note| (turn.turn, note)));
        let files = card_files(&turn.steps, Vec::new(), roots, &HashSet::new());
        let state = match turn.state {
            TurnState::Done => UndoState::Done,
            TurnState::Undone { redo } => UndoState::Undone { redo },
            TurnState::UndoneWith { turn } => UndoState::UndoneWith(turn),
        };
        let undo = TurnChanges { turn: turn.turn, steps: turn.steps, state, yours: turn.yours.into_iter().collect(), others: turn.others.into_iter().collect() };
        items.insert(at, Item::Changes { files, open: false, undo: Some(undo), notes: turn.notes.into_iter().map(Into::into).collect() });
    }
}

/// Puts what git saw of turn `turn` in its Changes card; makes one when the tool calls named no
/// file (a command did the work), and takes it away when nothing is left of it.
fn show_changes(session: &mut Session, turn: u64, seen: Changed, files: Vec<logic::ChangedFile>) {
    let Changed { steps, yours, others, notes, .. } = seen;
    let notes: Vec<SharedString> = notes.into_iter().map(Into::into).collect();
    // the turn's own items: a later prompt waits for this, so they are the last ones
    let first = session.turn_first_item;
    let card = session.items.iter().skip(first).position(|item| matches!(item, Item::Changes { .. })).map(|ix| first + ix);
    let undo = (!steps.is_empty()).then_some(TurnChanges { turn, steps, state: UndoState::Done, yours, others });
    match card {
        Some(ix) if files.is_empty() => {
            session.items.remove(ix);
            session.list_changed(ix..ix + 1, 0);
        }
        Some(ix) => {
            if let Item::Changes { files: shown, undo: known, notes: said, .. } = &mut session.items[ix] {
                *shown = files;
                *known = undo;
                *said = notes;
            }
            session.list_changed(ix..ix + 1, 1);
        }
        // no card to say it on; in a repo git can not read that is every turn, so only once
        None if files.is_empty() => {
            for note in notes {
                if !session.items.iter().any(|item| matches!(item, Item::Note(said) if *said == note)) {
                    session.items.push(Item::Note(note));
                }
            }
        }
        None => {
            // above the line with the time and the tokens
            let ix = session.items.iter().rposition(|item| matches!(item, Item::Summary { .. })).filter(|ix| *ix >= first).unwrap_or(session.items.len());
            session.items.insert(ix, Item::Changes { files, open: false, undo, notes });
            session.list_changed(ix..ix, 1);
        }
    }
}

#[cfg(test)]
mod tests {
    // (not all of it: gpui has a `test` of its own)
    use super::{logic, outcome, Touches};

    #[test]
    fn a_call_says_what_it_can_change() {
        let of = |name: &str, summary: &str| Touches::of(name, &logic::tool_line(name, summary, &[]));
        assert_eq!(of("Edit", "/p/a.txt"), Some(Touches::File("/p/a.txt".into())));
        assert_eq!(of("Bash", "npm run format"), Some(Touches::Anything));
        assert_eq!(of("mcp__db__migrate", ""), Some(Touches::Anything));
        assert_eq!(of("Read", "/p/a.txt"), None);
        assert_eq!(of("mcp__tandom__browser_click", "e1"), None);
    }

    #[test]
    fn the_note_names_what_was_left_alone() {
        assert_eq!(outcome(true, 1, &[]), "Undid the changes to 1 file.");
        assert_eq!(outcome(false, 2, &["a.txt (changed since)".into()]), "Put the changes to 2 files back. Left alone: a.txt (changed since).");
        assert_eq!(outcome(true, 0, &[]), "No file was changed.");
    }
}
