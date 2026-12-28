//! The changes of an agent's turns, kept so they can still be undone after Tandom was closed: one
//! file per conversation, `<config dir>/tandom/undo/<session id>.json`, readable only by the user
//! (it has the prompts).
//!
//! The files' contents are not in it. Those are objects in the repo's git folder that nothing
//! refers to (see [`crate::checkpoint`]), which git removes after two weeks at the earliest unless
//! it is set up otherwise. So a turn is kept for a shorter time, and [`load`] leaves out a turn
//! whose contents are gone.
//!
//! Reading and writing are blocking.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::checkpoint::FileStep;
use crate::git;
use crate::state::AppState;

/// How long a turn can be undone, in seconds.
pub const KEEP: u64 = 7 * 24 * 60 * 60;

/// How much of a prompt is kept, in characters: enough to find it in the conversation again.
const PROMPT_CHARS: usize = 300;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TurnState {
    #[default]
    Done,
    /// Undone; restoring `redo` does it again.
    Undone { redo: Vec<FileStep> },
    /// Undone together with this earlier turn.
    UndoneWith { turn: u64 },
}

/// One turn that changed files.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SavedTurn {
    /// When it began (Unix seconds), or a little later when turns followed each other at once: it
    /// names the turn, and later turns have higher numbers.
    pub turn: u64,
    /// The start of its prompt.
    pub prompt: String,
    pub steps: Vec<FileStep>,
    pub state: TurnState,
    /// The files the user worked in too.
    pub yours: Vec<PathBuf>,
    /// The files another session changed too.
    pub others: Vec<PathBuf>,
    /// What its card says about files that are not in `steps`.
    pub notes: Vec<String>,
    /// What the agent was not told yet of the user undoing it.
    pub untold: Option<String>,
}

/// The part of a prompt that [`SavedTurn::prompt`] has.
pub fn prompt_start(text: &str) -> String {
    text.trim().chars().take(PROMPT_CHARS).collect()
}

pub(crate) fn dir() -> PathBuf {
    AppState::file().with_file_name("undo")
}

/// An id is a file name here: never let it walk out of the folder.
pub(crate) fn plain(session: &str) -> bool {
    !session.is_empty() && session.len() <= 200 && session.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn file_in(dir: &Path, session: &str) -> Option<PathBuf> {
    plain(session).then(|| dir.join(format!("{session}.json")))
}

fn read(file: &Path) -> Vec<SavedTurn> {
    std::fs::read_to_string(file).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

/// Keeps `turns` of conversation `session`, in place of what was kept of them. The other turns
/// there stay, except `gone`: nothing is left of that one.
pub fn keep(session: &str, turns: Vec<SavedTurn>, gone: Option<u64>, now: u64) -> Result<(), String> {
    keep_in(&dir(), session, turns, gone, now)
}

pub(crate) fn keep_in(dir: &Path, session: &str, turns: Vec<SavedTurn>, gone: Option<u64>, now: u64) -> Result<(), String> {
    static WRITING: Mutex<()> = Mutex::new(());
    let _one_at_a_time = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let Some(file) = file_in(dir, session) else {
        return Ok(());
    };
    let known = read(&file);
    let mut all: Vec<SavedTurn> = known.iter().filter(|old| !turns.iter().any(|turn| turn.turn == old.turn)).cloned().collect();
    all.extend(turns);
    all.retain(|turn| Some(turn.turn) != gone && turn.turn + KEEP > now);
    all.sort_by_key(|turn| turn.turn);
    if all == known {
        return Ok(());
    }
    if all.is_empty() {
        return std::fs::remove_file(&file).map_err(|e| format!("Could not remove {}: {e}", file.display()));
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not make {}: {e}", dir.display()))?;
    crate::files::write_private(&file, &serde_json::to_string(&all).map_err(|e| e.to_string())?)
}

/// The turns of conversation `session` that can still be undone or done again, oldest first, also
/// one that was cut off ([`crate::turn_end`]).
pub fn load(session: &str, now: u64) -> Vec<SavedTurn> {
    load_in(&dir(), session, now)
}

pub(crate) fn load_in(dir: &Path, session: &str, now: u64) -> Vec<SavedTurn> {
    crate::turn_end::settle_in(dir, Some(session), now);
    let mut turns = file_in(dir, session).map(|file| read(&file)).unwrap_or_default();
    turns.retain(|turn| turn.turn + KEEP > now && !turn.steps.is_empty());
    let mut wanted: HashMap<&Path, BTreeSet<&str>> = HashMap::new();
    for step in turns.iter().flat_map(|turn| &turn.steps) {
        wanted.entry(&step.repo).or_default().extend(step.contents());
    }
    let gone: HashMap<PathBuf, BTreeSet<String>> = wanted.into_iter().map(|(repo, ids)| (repo.to_path_buf(), missing(repo, &ids))).collect();
    turns.retain(|turn| turn.steps.iter().all(|step| step.contents().all(|id| !gone[&step.repo].contains(id))));
    turns
}

/// Which of the objects `ids` the repo does not have; all of them when it can not be asked.
fn missing(repo: &Path, ids: &BTreeSet<&str>) -> BTreeSet<String> {
    let all = || ids.iter().map(|id| id.to_string()).collect();
    if !repo.is_dir() {
        return all();
    }
    let list: String = ids.iter().map(|id| format!("{id}\n")).collect();
    let found = git::run_input(repo, git::CHANGE_TIMEOUT, &["cat-file", "--batch-check=%(objectname)"], &[], Some(list.into_bytes()));
    if !found.ok() {
        return all();
    }
    let there: BTreeSet<&str> = found.stdout.lines().collect();
    ids.iter().filter(|id| !there.contains(*id)).map(|id| id.to_string()).collect()
}

/// Removes the files of conversations without a turn that can still be undone. For the start of the app.
pub fn prune(now: u64) {
    for entry in std::fs::read_dir(dir()).into_iter().flatten().flatten() {
        let old = entry.metadata().and_then(|meta| meta.modified()).is_ok_and(|at| {
            at.duration_since(std::time::UNIX_EPOCH).is_ok_and(|at| at.as_secs() + KEEP < now)
        });
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Where in a conversation of `len` items the card of each of `turns` goes: before the item with
/// that index, at the end of the turn with its prompt. `prompts` are the conversation's prompts
/// with their index. A turn whose prompt is not there goes as late as the turns after it allow.
pub fn places(prompts: &[(usize, &str)], len: usize, turns: &[SavedTurn]) -> Vec<usize> {
    // the prompt after which nothing older can come
    let mut before = prompts.len();
    let mut places: Vec<usize> = turns
        .iter()
        .rev()
        .map(|turn| {
            let found = if turn.prompt.is_empty() { None } else { prompts[..before].iter().rposition(|(_, text)| text.contains(&turn.prompt)) };
            let next = found.map_or(before, |at| at + 1);
            before = found.unwrap_or(before);
            prompts.get(next).map_or(len, |(ix, _)| *ix)
        })
        .collect();
    places.reverse();
    places
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkpoint::{changes, restore, snapshot};
    use crate::test_support::{commit_all, init_repo};
    use std::fs;

    const NOW: u64 = 1_800_000_000;

    /// A repo with one turn that changed `a.txt` and made `b.txt`.
    fn turn(dir: &Path) -> (PathBuf, SavedTurn) {
        let root = dir.join("backend");
        fs::create_dir_all(&root).unwrap();
        init_repo(&root, "main");
        fs::write(root.join("a.txt"), "one\n").unwrap();
        commit_all(&root, "first");
        let before = snapshot(std::slice::from_ref(&root));
        fs::write(root.join("a.txt"), "agent\n").unwrap();
        fs::write(root.join("b.txt"), "new\n").unwrap();
        let steps = changes(&before, &snapshot(std::slice::from_ref(&root)));
        assert_eq!(steps.len(), 2);
        (root, SavedTurn { turn: NOW, prompt: "Do it".into(), steps, ..Default::default() })
    }

    #[test]
    fn a_turn_is_undone_and_done_again_from_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let (root, turn) = turn(dir.path());
        let store = dir.path().join("undo");
        keep_in(&store, "s-1", vec![turn.clone()], None, NOW).unwrap();
        let loaded = load_in(&store, "s-1", NOW + 60);
        assert_eq!(loaded, std::slice::from_ref(&turn));
        let undone = restore(&loaded[0].steps).unwrap();
        assert_eq!((undone.done.len(), fs::read_to_string(root.join("a.txt")).unwrap().as_str()), (2, "one\n"));

        let redo = undone.done.iter().map(FileStep::flipped).collect();
        keep_in(&store, "s-1", vec![SavedTurn { state: TurnState::Undone { redo }, ..turn }], None, NOW).unwrap();
        let loaded = load_in(&store, "s-1", NOW + 60);
        let TurnState::Undone { redo } = &loaded[0].state else { panic!("{loaded:?}") };
        assert_eq!(restore(redo).unwrap().done.len(), 2);
        assert_eq!(fs::read_to_string(root.join("b.txt")).unwrap(), "new\n");
    }

    #[test]
    fn turns_are_kept_next_to_each_other_and_go_with_time() {
        let dir = tempfile::tempdir().unwrap();
        let (_, first) = turn(dir.path());
        let store = dir.path().join("undo");
        let second = SavedTurn { turn: NOW + 100, ..first.clone() };
        keep_in(&store, "s", vec![first.clone()], None, NOW).unwrap();
        keep_in(&store, "s", vec![second.clone()], None, NOW).unwrap();
        assert_eq!(load_in(&store, "s", NOW), [first, second.clone()]);
        assert_eq!(load_in(&store, "s", NOW + KEEP), [second], "the first is a week old");
        keep_in(&store, "s", Vec::new(), Some(NOW + 100), NOW + KEEP).unwrap();
        assert!(!store.join("s.json").exists());
        // an id that is no file name
        keep_in(&store, "../s", vec![SavedTurn { turn: NOW, ..Default::default() }], None, NOW).unwrap();
        assert!(!dir.path().join("s.json").exists());
    }

    #[test]
    fn a_turn_whose_contents_git_removed_is_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let (root, turn) = turn(dir.path());
        let store = dir.path().join("undo");
        keep_in(&store, "s", vec![turn], None, NOW).unwrap();
        // the user committed something else: nothing refers to the agent's text any more
        fs::write(root.join("a.txt"), "me\n").unwrap();
        fs::remove_file(root.join("b.txt")).unwrap();
        assert!(git::run(&root, &["prune", "--expire=now"]).ok());
        assert!(load_in(&store, "s", NOW).is_empty());
        fs::remove_dir_all(&root).unwrap();
        assert!(load_in(&store, "s", NOW).is_empty(), "the worktree is gone");
    }

    #[test]
    fn a_card_goes_to_the_end_of_its_turn() {
        let turns: Vec<SavedTurn> = ["Make it", "continue", "not in the history", "Fix it"].iter().map(|p| SavedTurn { prompt: p.to_string(), ..Default::default() }).collect();
        // 0 Make it, 1 answer, 2 continue, 3 answer, 4 Fix it, 5 answer
        let prompts = [(0, "Make it\n\n[a note]"), (2, "continue"), (4, "Fix it")];
        assert_eq!(places(&prompts, 6, &turns), [2, 4, 4, 6]);
        assert_eq!(places(&[], 0, &turns), [0, 0, 0, 0]);
    }
}
