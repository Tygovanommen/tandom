//! What the window remembers per ticket besides `AppState`: the open tabs (files, web pages,
//! pictures, PDFs and videos), the active one and the open folders of the tree. Kept in its own small file next to the app state
//! (`<config dir>/tandom/ui-state.txt`) because `AppState` has no place for it.
//!
//! The format is one record per line, `kind<TAB>value`, where a `ticket` line starts a ticket
//! and the lines after it belong to it: `file`, `active`, `dir` and `recent` with a path, `page` with an
//! address, `view` with the path of a picture, PDF or video. A `front` line after a `page` or `view`
//! says that tab is the active one. Values that contain a tab or a line break are left out. Reading and writing go through `tandom_core::api` (blocking: call
//! from the background executor).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tandom_core::api::{self, AppState};

/// A tab after the files that comes back at the next start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavedView {
    /// A browser tab, by its address.
    Page(String),
    /// A picture, a PDF or a video.
    File(PathBuf),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TicketUi {
    pub files: Vec<PathBuf>,
    /// The active tab, when it is a file.
    pub active: Option<PathBuf>,
    pub views: Vec<SavedView>,
    /// The active tab, when it is one of `views`: its index.
    pub active_view: Option<usize>,
    pub dirs: Vec<PathBuf>,
    /// The files that were looked at, the last one first.
    pub recent: Vec<PathBuf>,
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
    // addresses can hold what is nobody else's business
    tandom_core::files::write_private(&file(), &format(state))
}

fn usable(path: &Path) -> Option<&str> {
    path.to_str().filter(|p| !p.is_empty() && !p.contains(['\t', '\n', '\r']))
}

pub fn format(state: &UiState) -> String {
    let mut out = String::new();
    // Says whether it was written.
    let mut line = |kind: &str, value: &Path| match usable(value) {
        Some(value) => {
            out.push_str(kind);
            out.push('\t');
            out.push_str(value);
            out.push('\n');
            true
        }
        None => false,
    };
    for (ticket, ui) in state {
        if usable(ticket).is_none() || (ui.files.is_empty() && ui.views.is_empty() && ui.dirs.is_empty() && ui.recent.is_empty()) {
            continue;
        }
        line("ticket", ticket);
        for file in &ui.files {
            line("file", file);
        }
        if let Some(active) = &ui.active {
            line("active", active);
        }
        for (ix, view) in ui.views.iter().enumerate() {
            let written = match view {
                SavedView::Page(url) => line("page", Path::new(url)),
                SavedView::File(path) => line("view", path),
            };
            if written && ui.active_view == Some(ix) {
                line("front", Path::new("yes"));
            }
        }
        for dir in &ui.dirs {
            line("dir", dir);
        }
        for file in &ui.recent {
            line("recent", file);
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
            "page" => ui.views.extend(path.to_str().map(|url| SavedView::Page(url.to_string()))),
            "view" => ui.views.push(SavedView::File(path)),
            "front" => ui.active_view = ui.views.len().checked_sub(1),
            "dir" => ui.dirs.push(path),
            "recent" => ui.recent.push(path),
            _ => {}
        }
    }
    state
}

#[cfg(test)]
mod tests {
    use super::{format, parse, SavedView, TicketUi, UiState};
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
                recent: vec!["/p/acme/LOGIN-42/frontend/x.vue".into(), "/p/acme/LOGIN-42/backend/closed.php".into()],
                ..TicketUi::default()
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

    #[test]
    fn pages_and_pictures_come_back_in_order() {
        let page = |url: &str| SavedView::Page(url.into());
        let mut state = UiState::new();
        let mut ui = TicketUi {
            views: vec![page("http://localhost:3000/a?b=c#d"), SavedView::File("/t/logo a.png".into()), page("https://example.com/")],
            active_view: Some(1),
            ..TicketUi::default()
        };
        // Tabs alone are enough to write a ticket.
        state.insert(PathBuf::from("/t"), ui.clone());
        assert_eq!(parse(&format(&state)), state);

        // A tab that can not be stored does not move the mark to another one.
        ui.views.insert(0, page("http://x/a\tb"));
        ui.active_view = Some(2);
        let mut odd = UiState::from([(PathBuf::from("/t"), ui.clone())]);
        assert_eq!(parse(&format(&odd)), state);
        ui.active_view = Some(0);
        odd.insert(PathBuf::from("/t"), ui);
        assert_eq!(parse(&format(&odd))[&PathBuf::from("/t")].active_view, None);
    }
}
