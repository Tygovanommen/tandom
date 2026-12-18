//! Which changes of a file the user unticked in its diff, for a commit of part of a file
//! (PhpStorm's check boxes in the commit diff). Shared by the diff tab, where the boxes are,
//! and the Commit view, which commits the rest. A file with nothing unticked has no entry.
//!
//! The changes are those of HEAD against the file on disk. When the file changes, the diff
//! tab forgets the ones that are gone ([`prune`]); the commit itself refuses a file whose
//! changes are no longer the ones that were picked.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gpui_kit::*;
use tandom_core::api::DiffChange;

#[derive(Default)]
pub struct HunkChoices {
    /// Absolute file path → the unticked changes.
    excluded: HashMap<PathBuf, Vec<DiffChange>>,
}

impl Global for HunkChoices {}

/// The unticked changes of `file`.
pub fn excluded(file: &Path, cx: &App) -> Vec<DiffChange> {
    cx.try_global::<HunkChoices>().and_then(|choices| choices.excluded.get(file).cloned()).unwrap_or_default()
}

pub fn is_excluded(file: &Path, change: &DiffChange, cx: &App) -> bool {
    cx.try_global::<HunkChoices>().and_then(|choices| choices.excluded.get(file)).is_some_and(|list| list.contains(change))
}

/// Ticks or unticks one change.
pub fn toggle(file: &Path, change: DiffChange, cx: &mut App) {
    let choices = cx.default_global::<HunkChoices>();
    let list = choices.excluded.entry(file.to_path_buf()).or_default();
    match list.iter().position(|c| *c == change) {
        Some(ix) => {
            list.remove(ix);
        }
        None => list.push(change),
    }
    if list.is_empty() {
        choices.excluded.remove(file);
    }
}

/// Ticks every change of `file` again (after a commit, or "tick all").
pub fn clear(file: &Path, cx: &mut App) {
    if cx.try_global::<HunkChoices>().is_some_and(|choices| choices.excluded.contains_key(file)) {
        cx.default_global::<HunkChoices>().excluded.remove(file);
    }
}

/// Forgets unticked changes of `file` that are not among `current` any more.
pub fn prune(file: &Path, current: &[DiffChange], cx: &mut App) {
    let stale = cx
        .try_global::<HunkChoices>()
        .and_then(|choices| choices.excluded.get(file))
        .is_some_and(|list| list.iter().any(|change| !current.contains(change)));
    if !stale {
        return;
    }
    let choices = cx.default_global::<HunkChoices>();
    if let Some(list) = choices.excluded.get_mut(file) {
        list.retain(|change| current.contains(change));
        if list.is_empty() {
            choices.excluded.remove(file);
        }
    }
}
