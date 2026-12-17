//! The app state file: open tabs, Claude session ids and the projects folder.

use std::path::{Path, PathBuf};

use crate::api::AppState;

/// `<OS config dir>/workspaces-app/state.json`.
pub fn default_file() -> PathBuf {
    dirs::config_dir().unwrap_or_default().join("workspaces-app").join("state.json")
}

/// Loads the state from `path`. A missing, unreadable or invalid file gives the default;
/// fields missing from the file get their default value.
pub fn load_from(path: &Path) -> AppState {
    std::fs::read_to_string(path).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

/// Saves the state to `path`, creating its folder when needed. The file is replaced in one step,
/// so a crash never leaves it half-written.
pub fn save_to(state: &AppState, path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(state).map_err(|e| format!("Could not save the app state: {e}"))?;
    crate::files::write_text(path, &(text + "\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_creates_folders() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a/b/state.json");
        let mut state = AppState {
            projects_dir: "/p".into(),
            open_tabs: vec!["/p/acme/main".into(), "/p/acme/LOGIN-42".into()],
            active_tab: Some(1),
            ..AppState::default()
        };
        state.sessions.insert("/p/acme/main".into(), "abc".into());
        save_to(&state, &file).unwrap();
        assert_eq!(load_from(&file), state);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("\"openTabs\"") && text.contains("\"projectsDir\""), "{text}");

        state.open_tabs.clear();
        state.active_tab = None;
        save_to(&state, &file).unwrap(); // overwrites
        assert_eq!(load_from(&file), state);
        assert_eq!(std::fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn missing_invalid_or_partial_file_never_fails() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state.json");
        assert_eq!(load_from(&file), AppState::default());
        assert_eq!(load_from(dir.path()), AppState::default()); // a folder
        for bad in ["", "{ nope", "[1,2]", "null", r#"{"openTabs": 5}"#] {
            std::fs::write(&file, bad).unwrap();
            assert_eq!(load_from(&file), AppState::default(), "{bad}");
        }
        std::fs::write(&file, [0xff, 0x00, 0xfe]).unwrap();
        assert_eq!(load_from(&file), AppState::default());

        std::fs::write(&file, r#"{"activeTab": 0, "openTabs": ["/x"], "fromNewerVersion": true}"#).unwrap();
        let state = load_from(&file);
        assert_eq!((state.active_tab, state.open_tabs.len()), (Some(0), 1));
        assert_eq!(state.projects_dir, AppState::default().projects_dir);
    }

    #[test]
    fn save_reports_errors() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("file");
        std::fs::write(&blocker, "x").unwrap();
        assert!(save_to(&AppState::default(), &blocker.join("state.json")).is_err());
    }

    #[test]
    fn default_file_location() {
        assert!(default_file().ends_with("workspaces-app/state.json"));
    }
}
