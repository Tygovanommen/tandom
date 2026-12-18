//! What the window remembers per ticket besides `AppState`: the open editor tabs, the active
//! one and the open folders of the tree. Kept in its own small file next to the app state
//! (`<config dir>/tandom/ui-state.txt`) because `AppState` has no place for it.
//!
//! The format is one record per line, `kind<TAB>path`, where a `ticket` line starts a ticket
//! and the `file`, `active` and `dir` lines after it belong to it. Paths that contain a tab or
//! a line break are left out. Reading and writing go through `tandom_core::api` (blocking: call
//! from the background executor).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tandom_core::api::{self, AppState};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TicketUi {
    pub files: Vec<PathBuf>,
    pub active: Option<PathBuf>,
    pub dirs: Vec<PathBuf>,
}

/// Per ticket folder.
pub type UiState = BTreeMap<PathBuf, TicketUi>;

pub fn file() -> PathBuf {
    AppState::file().with_file_name("ui-state.txt")
}

pub fn load() -> UiState {
    api::read_text(&file()).map(|text| parse(&text)).unwrap_or_default()
}

/// Writes the file. The folder is created by saving the app state, which always comes first.
pub fn save(state: &UiState) -> Result<(), String> {
    api::write_text(&file(), &format(state))
}

fn usable(path: &Path) -> Option<&str> {
    path.to_str().filter(|p| !p.is_empty() && !p.contains(['\t', '\n', '\r']))
}

pub fn format(state: &UiState) -> String {
    let mut out = String::new();
    let mut line = |kind: &str, path: &Path| {
        if let Some(path) = usable(path) {
            out.push_str(kind);
            out.push('\t');
            out.push_str(path);
            out.push('\n');
        }
    };
    for (ticket, ui) in state {
        if usable(ticket).is_none() || (ui.files.is_empty() && ui.dirs.is_empty()) {
            continue;
        }
        line("ticket", ticket);
        for file in &ui.files {
            line("file", file);
        }
        if let Some(active) = &ui.active {
            line("active", active);
        }
        for dir in &ui.dirs {
            line("dir", dir);
        }
    }
    out
}

pub fn parse(text: &str) -> UiState {
    let mut state = UiState::new();
    let mut current: Option<PathBuf> = None;
    for line in text.lines() {
        let Some((kind, path)) = line.split_once('\t') else {
            continue;
        };
        if path.is_empty() {
            continue;
        }
        let path = PathBuf::from(path);
        if kind == "ticket" {
            state.entry(path.clone()).or_default();
            current = Some(path);
            continue;
        }
        let Some(ui) = current.as_ref().and_then(|ticket| state.get_mut(ticket)) else {
            continue;
        };
        match kind {
            "file" => ui.files.push(path),
            "active" => ui.active = Some(path),
            "dir" => ui.dirs.push(path),
            _ => {}
        }
    }
    state
}

#[cfg(test)]
mod tests {
    use super::{format, parse, TicketUi, UiState};
    use std::path::PathBuf;

    #[test]
    fn round_trip_and_tolerates_junk() {
        let mut state = UiState::new();
        state.insert(
            PathBuf::from("/p/acme/LOGIN-42"),
            TicketUi {
                files: vec!["/p/acme/LOGIN-42/backend/a b.php".into(), "/p/acme/LOGIN-42/frontend/x.vue".into()],
                active: Some("/p/acme/LOGIN-42/frontend/x.vue".into()),
                dirs: vec!["/p/acme/LOGIN-42/backend/app".into()],
            },
        );
        state.insert(PathBuf::from("/p/chat/main"), TicketUi { dirs: vec!["/p/chat/main/src".into()], ..TicketUi::default() });
        let text = format(&state);
        assert_eq!(parse(&text), state);

        // Empty tickets are not written; broken lines and records before a ticket are skipped.
        state.insert(PathBuf::from("/p/empty"), TicketUi::default());
        assert_eq!(format(&state), text);
        let junk = format!("file\t/orphan\nnonsense\n\n{text}what\t/ever\nfile\t\n");
        let mut expected = state.clone();
        expected.remove(&PathBuf::from("/p/empty"));
        assert_eq!(parse(&junk), expected);

        // A path with a tab can not be stored and is left out.
        let mut odd = UiState::new();
        odd.insert(PathBuf::from("/t"), TicketUi { files: vec!["/t/a\tb".into(), "/t/ok".into()], ..TicketUi::default() });
        assert_eq!(parse(&format(&odd))[&PathBuf::from("/t")].files, vec![PathBuf::from("/t/ok")]);
    }
}
