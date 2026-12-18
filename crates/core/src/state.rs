//! The app state file: open tabs, Claude sessions per ticket and the projects folder.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::api::{AppState, Provider, SessionInfo};

/// Reads `sessions` in any shape it ever had, and never fails on its contents: per ticket
/// folder a list of sessions (now), or one session id as a string (before there were several
/// sessions per ticket). Entries that are neither are left out.
pub(crate) fn sessions_from_any<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, Vec<SessionInfo>>, D::Error> {
    let Value::Object(map) = Value::deserialize(deserializer)? else {
        return Ok(BTreeMap::new());
    };
    let mut out = BTreeMap::new();
    for (ticket, value) in map {
        let sessions: Vec<SessionInfo> = match value {
            Value::Array(items) => items.iter().filter_map(session_from).collect(),
            Value::Null => Vec::new(),
            one => session_from(&one).into_iter().collect(),
        };
        if !sessions.is_empty() {
            out.insert(ticket, sessions);
        }
    }
    Ok(out)
}

/// One session: an object with `provider`, `id`, `title`, `model`, `resolvedModel`, `effort`
/// and `permissionMode` (each optional), or just the id.
fn session_from(value: &Value) -> Option<SessionInfo> {
    let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()).map(String::from);
    match value {
        Value::String(_) => text(Some(value)).map(|id| SessionInfo { id: Some(id), ..SessionInfo::default() }),
        Value::Object(fields) => Some(SessionInfo {
            // a provider this version does not know: Claude, as before there was a choice
            provider: fields.get("provider").and_then(|v| Provider::deserialize(v).ok()).unwrap_or_default(),
            id: text(fields.get("id")),
            title: text(fields.get("title")).unwrap_or_default(),
            model: text(fields.get("model")),
            resolved_model: text(fields.get("resolvedModel")),
            effort: text(fields.get("effort")),
            permission_mode: text(fields.get("permissionMode")),
        }),
        _ => None,
    }
}

/// Reads the defaults per agent (`claude.agents`): entries of agents this version does not
/// know, and entries that are not an object, are left out; anything that is not a map gives none.
pub(crate) fn agents_from_any<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<Provider, crate::api::ProviderDefaults>, D::Error> {
    let Value::Object(map) = Value::deserialize(deserializer)? else {
        return Ok(BTreeMap::new());
    };
    Ok(map
        .into_iter()
        .filter_map(|(agent, value)| {
            let provider = Provider::deserialize(Value::String(agent)).ok()?;
            Some((provider, serde_json::from_value(value).ok()?))
        })
        .collect())
}

/// Reads `activeSession`; entries that are not a whole number are left out.
pub(crate) fn indexes_from_any<'de, D: Deserializer<'de>>(deserializer: D) -> Result<BTreeMap<String, usize>, D::Error> {
    let Value::Object(map) = Value::deserialize(deserializer)? else {
        return Ok(BTreeMap::new());
    };
    Ok(map
        .into_iter()
        .filter_map(|(ticket, value)| Some((ticket, usize::try_from(value.as_u64()?).ok()?)))
        .collect())
}

/// Reads a newer field in whatever state it is: a value of the wrong shape gives the default
/// instead of failing the whole file (which would drop the open tabs and sessions with it).
pub(crate) fn lenient<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + serde::de::DeserializeOwned,
{
    let value = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

/// `<OS config dir>/tandom/state.json`.
pub fn default_file() -> PathBuf {
    dirs::config_dir().unwrap_or_default().join("tandom").join("state.json")
}

/// *blocking*. Before the rename to Tandom (v0.4.0 and older) everything lived in
/// `<OS config dir>/workspaces-app`: moves that folder to `<OS config dir>/tandom` when there is
/// no `tandom` folder yet, and drops the old update downloads. Call once at startup, before
/// anything reads the state.
pub fn move_old_folder() {
    if let Some(config) = dirs::config_dir() {
        move_folder(&config.join("workspaces-app"), &config.join("tandom"));
    }
    if let Some(cache) = dirs::cache_dir() {
        let _ = std::fs::remove_dir_all(cache.join("workspaces-app"));
    }
}

/// Renames `old` to `new` when `old` is a folder and `new` does not exist. Gives whether it did.
fn move_folder(old: &Path, new: &Path) -> bool {
    old.is_dir() && !new.exists() && std::fs::rename(old, new).is_ok()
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
    fn old_folder_is_moved_once() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("workspaces-app"), dir.path().join("tandom"));
        assert!(!move_folder(&old, &new)); // nothing to move
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("state.json"), "{}").unwrap();
        assert!(move_folder(&old, &new));
        assert_eq!(std::fs::read_to_string(new.join("state.json")).unwrap(), "{}");
        assert!(!old.exists());
        // A tandom folder that is already there is never replaced.
        std::fs::create_dir(&old).unwrap();
        assert!(!move_folder(&old, &new));
        assert!(old.exists() && new.join("state.json").exists());
    }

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
        state.sessions.insert(
            "/p/acme/main".into(),
            vec![
                SessionInfo {
                    provider: Provider::Claude,
                    id: Some("abc".into()),
                    title: "Fix the login".into(),
                    model: Some("opus".into()),
                    resolved_model: Some("claude-opus-5-5".into()),
                    effort: Some("xhigh".into()),
                    permission_mode: Some("bypassPermissions".into()),
                },
                SessionInfo::default(),
                SessionInfo {
                    provider: Provider::Codex,
                    id: Some("01a28593-b11d".into()),
                    model: Some("gpt-6-luna".into()),
                    permission_mode: Some("read-only".into()),
                    ..SessionInfo::default()
                },
            ],
        );
        state.claude.provider = Provider::Codex;
        state.claude.set_default_effort(Provider::Codex, Some("high".into()));
        state.active_session.insert("/p/acme/main".into(), 1);
        save_to(&state, &file).unwrap();
        assert_eq!(load_from(&file), state);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("\"openTabs\"") && text.contains("\"projectsDir\""), "{text}");
        assert!(text.contains("\"activeSession\"") && text.contains("\"title\": \"Fix the login\""), "{text}");
        assert!(text.contains("\"effort\": \"xhigh\"") && text.contains("\"permissionMode\": \"bypassPermissions\""), "{text}");
        assert!(text.contains("\"provider\": \"codex\""), "{text}");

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
    fn old_state_with_one_session_id_per_ticket_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state.json");
        let old = r#"{
            "projectsDir": "/p",
            "openTabs": ["/p/acme/main", "/p/acme/LOGIN-42"],
            "activeTab": 1,
            "sessions": { "/p/acme/main": "abc-123", "/p/acme/LOGIN-42": "def-456" }
        }"#;
        std::fs::write(&file, old).unwrap();
        let state = load_from(&file);
        assert_eq!(state.projects_dir, PathBuf::from("/p"));
        assert_eq!((state.open_tabs.len(), state.active_tab), (2, Some(1)));
        let one = |id: &str| vec![SessionInfo { id: Some(id.into()), ..SessionInfo::default() }];
        assert_eq!(state.sessions.len(), 2);
        assert_eq!(state.sessions["/p/acme/main"], one("abc-123"));
        assert_eq!(state.sessions_for(Path::new("/p/acme/LOGIN-42")), one("def-456"));
        assert!(state.active_session.is_empty());
        assert_eq!(state.active_session_for(Path::new("/p/acme/main")), Some(0));
        assert_eq!(state.active_session_for(Path::new("/p/acme/other")), None);

        // saved in the new shape, and read back the same
        save_to(&state, &file).unwrap();
        assert_eq!(load_from(&file), state);
        assert!(std::fs::read_to_string(&file).unwrap().contains("\"id\": \"abc-123\""));
    }

    #[test]
    fn state_from_before_settings_and_rail_still_loads() {
        use crate::api::UiSettings;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state.json");
        // Round 1 wrote exactly these fields.
        let old = r#"{
            "projectsDir": "/p",
            "openTabs": ["/p/acme/main"],
            "activeTab": 0,
            "sessions": { "/p/acme/main": [{"id": "abc", "title": "One", "model": null}] },
            "activeSession": { "/p/acme/main": 0 },
            "claude": { "connection": "login", "defaultModel": null, "permissionMode": "acceptEdits", "soundDone": true, "soundQuestion": false }
        }"#;
        std::fs::write(&file, old).unwrap();
        let state = load_from(&file);
        assert_eq!(state.open_tabs, [PathBuf::from("/p/acme/main")]);
        assert_eq!(state.sessions["/p/acme/main"][0].title, "One");
        // sessions and settings from before effort and per-session permissions
        assert_eq!((state.sessions["/p/acme/main"][0].effort.as_deref(), state.sessions["/p/acme/main"][0].permission_mode.as_deref()), (None, None));
        assert_eq!((state.claude.default_effort.as_deref(), state.claude.permission_mode.as_str()), (None, "acceptEdits"));
        assert_eq!(state.ui, UiSettings::default());
        assert_eq!(
            (state.ui.editor_font_size, state.ui.notify_in_app, state.ui.notify_native, state.ui.reduce_motion),
            (13.0, true, true, false)
        );
        assert!(state.rail.is_empty());
        assert!(state.folders.is_empty());

        // New fields round-trip, partly filled settings get defaults for the rest.
        let mut state = state;
        state.ui = UiSettings {
            editor_font_size: 15.0,
            ui_zoom: 125.0,
            notify_in_app: false,
            notify_native: true,
            reduce_motion: true,
            check_updates: false,
            default_agentic_mode: false,
        };
        state.rail = vec!["/p/chat".into(), "/p/acme".into()];
        state.folders = vec!["/elsewhere/notes".into()];
        save_to(&state, &file).unwrap();
        assert_eq!(load_from(&file), state);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("\"uiZoom\": 125.0"), "{text}");
        assert!(text.contains("\"editorFontSize\": 15.0") && text.contains("\"reduceMotion\": true"), "{text}");
        assert!(text.contains("\"rail\"") && text.contains("\"folders\""), "{text}");
        std::fs::write(&file, r#"{"openTabs": ["/x"], "ui": {"editorFontSize": 16}}"#).unwrap();
        let partial = load_from(&file);
        assert_eq!((partial.ui.editor_font_size, partial.ui.notify_in_app, partial.ui.zoom()), (16.0, true, 100.0));

        // Settings or a rail of the wrong shape do not take the rest of the file down.
        std::fs::write(&file, r#"{"openTabs": ["/x"], "ui": "big", "rail": {"a": 1}, "folders": 3}"#).unwrap();
        let odd = load_from(&file);
        assert_eq!(odd.open_tabs, [PathBuf::from("/x")]);
        assert_eq!(odd.ui, UiSettings::default());
        assert!(odd.rail.is_empty() && odd.folders.is_empty());
        std::fs::write(&file, r#"{"ui": {"editorFontSize": 900}}"#).unwrap();
        assert_eq!(load_from(&file).ui.font_size(), UiSettings::MAX_FONT_SIZE);
        std::fs::write(&file, r#"{"ui": {"editorFontSize": -3}}"#).unwrap();
        assert_eq!(load_from(&file).ui.font_size(), UiSettings::MIN_FONT_SIZE);
        std::fs::write(&file, r#"{"ui": {"uiZoom": 900}}"#).unwrap();
        assert_eq!(load_from(&file).ui.zoom(), UiSettings::MAX_ZOOM);
        std::fs::write(&file, r#"{"ui": {"uiZoom": 10}}"#).unwrap();
        assert_eq!(load_from(&file).ui.zoom(), UiSettings::MIN_ZOOM);
    }

    #[test]
    fn zoom_steps_stop_at_the_ends() {
        use crate::api::UiSettings;
        let at = |ui_zoom| UiSettings { ui_zoom, ..UiSettings::default() };
        assert_eq!((at(100.0).zoom_step(true), at(100.0).zoom_step(false)), (110.0, 90.0));
        assert_eq!((at(115.0).zoom_step(true), at(115.0).zoom_step(false)), (125.0, 110.0));
        assert_eq!((at(200.0).zoom_step(true), at(80.0).zoom_step(false)), (200.0, 80.0));
    }

    #[test]
    fn odd_sessions_never_fail_the_load() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state.json");
        let odd = r#"{
            "openTabs": ["/x"],
            "sessions": {
                "/a": ["plain-id", {"id": "s2", "title": " Two ", "model": "", "extra": 1}, 5, null, {"title": "new"}, {}],
                "/b": 7,
                "/c": "",
                "/d": null,
                "/e": [],
                "/f": {"id": 9, "title": ["x"], "model": "sonnet", "effort": 3, "permissionMode": " plan "}
            },
            "activeSession": { "/a": 3, "/f": "x", "/g": -1, "/h": 1.5, "/i": 0 }
        }"#;
        std::fs::write(&file, odd).unwrap();
        let state = load_from(&file);
        assert_eq!(state.open_tabs, [PathBuf::from("/x")]); // the rest of the file is kept
        let info = |id: Option<&str>, title: &str, model: Option<&str>| SessionInfo {
            id: id.map(String::from),
            title: title.into(),
            model: model.map(String::from),
            ..SessionInfo::default()
        };
        assert_eq!(state.sessions.keys().collect::<Vec<_>>(), ["/a", "/f"]);
        assert_eq!(
            state.sessions["/a"],
            [info(Some("plain-id"), "", None), info(Some("s2"), "Two", None), info(None, "new", None), info(None, "", None)]
        );
        assert_eq!(
            state.sessions["/f"],
            [SessionInfo { permission_mode: Some("plan".into()), ..info(None, "", Some("sonnet")) }]
        );
        assert_eq!(state.active_session, BTreeMap::from([("/a".to_string(), 3), ("/i".to_string(), 0)]));
        assert_eq!(state.active_session_for(Path::new("/a")), Some(3));

        for (sessions, active) in [("[]", "[]"), ("\"x\"", "3"), ("null", "null"), ("{}", "{}")] {
            let text = format!(r#"{{"activeTab": 2, "sessions": {sessions}, "activeSession": {active}}}"#);
            std::fs::write(&file, text).unwrap();
            let state = load_from(&file);
            assert_eq!(state.active_tab, Some(2), "{sessions}");
            assert!(state.sessions.is_empty() && state.active_session.is_empty(), "{sessions}");
        }

        // an index that is out of range falls back to the first session
        std::fs::write(&file, r#"{"sessions": {"/a": ["one"]}, "activeSession": {"/a": 4}}"#).unwrap();
        assert_eq!(load_from(&file).active_session_for(Path::new("/a")), Some(0));
    }

    #[test]
    fn save_reports_errors() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("file");
        std::fs::write(&blocker, "x").unwrap();
        assert!(save_to(&AppState::default(), &blocker.join("state.json")).is_err());
    }

    #[test]
    fn terminal_panel_state_round_trips_and_stays_in_range() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state.json");
        // A file from before the terminal: closed, default height.
        std::fs::write(&file, r#"{"openTabs": ["/x"], "filesCollapsed": true}"#).unwrap();
        let old = load_from(&file);
        assert!(!old.terminal_open);
        assert_eq!(old.terminal_height(), AppState::DEFAULT_TERMINAL_HEIGHT);
        let state = AppState { terminal_open: true, terminal_height: 333.0, ..old };
        save_to(&state, &file).unwrap();
        assert!(std::fs::read_to_string(&file).unwrap().contains("\"terminalOpen\": true"));
        assert_eq!(load_from(&file), state);
        for (text, height) in [
            (r#"{"terminalHeight": "tall", "terminalOpen": 1, "openTabs": ["/x"]}"#, AppState::DEFAULT_TERMINAL_HEIGHT),
            (r#"{"terminalHeight": 5}"#, AppState::MIN_TERMINAL_HEIGHT),
            (r#"{"terminalHeight": 99999}"#, AppState::MAX_TERMINAL_HEIGHT),
        ] {
            std::fs::write(&file, text).unwrap();
            let state = load_from(&file);
            assert_eq!(state.terminal_height(), height, "{text}");
            assert!(!state.terminal_open, "{text}");
        }
        assert_eq!(load_from(&file).open_tabs.len(), 0);
        std::fs::write(&file, r#"{"terminalHeight": "tall", "openTabs": ["/x"]}"#).unwrap();
        assert_eq!(load_from(&file).open_tabs.len(), 1); // a bad value does not lose the rest
    }

    #[test]
    fn default_file_location() {
        assert!(default_file().ends_with("tandom/state.json"));
    }
}
