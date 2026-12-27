//! `<workspace>/.workspace.json`, the same file the PhpStorm plugin (Worktree Workspaces) reads and writes.
//!
//! ```json
//! {
//!   "name": "klant-x",
//!   "branchPattern": "feature/{ticket}",
//!   "repos": {
//!     "backend":  { "baseBranch": "develop", "copy": [".env", "auth.json", "vendor"], "setup": "composer install" },
//!     "frontend": { "baseBranch": "main",    "copy": [".env", "node_modules"] }
//!   },
//!   "issueUrl": "https://acme.atlassian.net/browse/{ticket}",
//!   "tickets": { "LOGIN-42-login-form": { "branch": "feature/LOGIN-42/login-form", "bases": { "backend": "develop" } } }
//! }
//! ```
//! Fields this app doesn't know are kept as they are when saving.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const FILE_NAME: &str = ".workspace.json";
pub const DEFAULT_BRANCH_PATTERN: &str = "feature/{ticket}";
pub const DEFAULT_COPY: &[&str] = &[".env", ".env.local", "auth.json", "vendor", "node_modules"];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceConfig {
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_pattern")]
    pub branch_pattern: String,
    #[serde(default)]
    pub repos: indexmap_like::OrderedMap<RepoConfig>,
    /// The issue tracker's page of a ticket, with `{ticket}` for its key (`LOGIN-42`), e.g.
    /// `https://acme.atlassian.net/browse/{ticket}`. Tandom's own; the PhpStorm plugin keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_url: Option<String>,
    #[serde(default, skip_serializing_if = "indexmap_like::OrderedMap::is_empty")]
    pub tickets: indexmap_like::OrderedMap<Map<String, Value>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_pattern() -> String {
    DEFAULT_BRANCH_PATTERN.into()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RepoConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    #[serde(default = "default_copy")]
    pub copy: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adopted_from: Option<String>,
    /// Shell commands run in a new worktree of the repo, in a terminal tab of it, once it is
    /// created (`composer install && php artisan migrate`). Tandom's own; the plugin keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<String>,
    /// Shell command that tests the repo (`composer test`), run by the Checks tab. Without one it
    /// is guessed from the repo's files. Tandom's own; the plugin keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    /// Settings a new worktree gets another value for in its `.env`, with places to fill in
    /// (`"APP_URL": "http://localhost:{port}"`); see `isolate.rs`. Tandom's own, as are the next two.
    #[serde(default, skip_serializing_if = "indexmap_like::OrderedMap::is_empty")]
    pub env: indexmap_like::OrderedMap<String>,
    /// A database of its own for each new worktree. `None`: it uses the one of main.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<DatabaseConfig>,
    /// Shell commands run in a worktree of the repo right before it is removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub teardown: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `"database": { "mode": "copy", "name": "acme_{name}" }`
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseConfig {
    pub mode: DatabaseMode,
    /// What it is called, with places to fill in; the name of main's with the worktree's behind it
    /// without one. SQLite has no use for it: the file gets the same place in the worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum DatabaseMode {
    /// Empty.
    New,
    /// With everything that is in main's.
    Copy,
}

fn default_copy() -> Vec<String> {
    DEFAULT_COPY.iter().map(|s| s.to_string()).collect()
}

impl Default for RepoConfig {
    fn default() -> Self {
        RepoConfig {
            url: None,
            base_branch: None,
            copy: default_copy(),
            adopted_from: None,
            setup: None,
            check: None,
            env: Default::default(),
            database: None,
            teardown: None,
            extra: Map::new(),
        }
    }
}

/// The branch `pattern` (`branchPattern`) gives a ticket called `key`.
pub fn branch_name(pattern: &str, key: &str) -> String {
    pattern.trim().replace("{ticket}", key)
}

impl WorkspaceConfig {
    pub fn load(file: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(file).map_err(|e| format!("Could not read {}: {e}", file.display()))?;
        let mut cfg: WorkspaceConfig =
            serde_json::from_str(&text).map_err(|e| format!("Invalid {}: {e}", file.display()))?;
        if cfg.name.trim().is_empty() {
            cfg.name = file
                .parent()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "workspace".into());
        }
        if cfg.branch_pattern.trim().is_empty() {
            cfg.branch_pattern = DEFAULT_BRANCH_PATTERN.into();
        }
        // names become folders: never "../x" or "a/b" (such entries are not used, but stay in the file)
        cfg.repos.retain(crate::model::is_valid_name);
        cfg.tickets.retain(crate::model::is_valid_name);
        Ok(cfg)
    }

    /// Writes next to the file and moves it over, so a crash never leaves a truncated config.
    pub fn save(&self, file: &Path) -> Result<(), String> {
        use std::io::Write;
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())? + "\n";
        let tmp = file.with_file_name(format!("{FILE_NAME}.tmp"));
        // on disk before the rename: a power cut must not leave an empty file under the real name
        std::fs::File::create(&tmp)
            .and_then(|mut f| f.write_all(text.as_bytes()).and_then(|()| f.sync_all()))
            .map_err(|e| format!("Could not write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, file).map_err(|e| format!("Could not save {}: {e}", file.display()))
    }

    /// The branch for a new ticket; `key` may contain '/' (LOGIN-42/login-form).
    pub fn branch_for(&self, key: &str) -> String {
        branch_name(&self.branch_pattern, key)
    }

    pub fn set_ticket_branch(&mut self, ticket: &str, branch: &str) {
        let entry = self.tickets.entry(ticket.to_string());
        entry.insert("branch".into(), Value::String(branch.to_string()));
    }

    /// Remembers the title of the issue ticket folder `ticket` was made for, for its pull requests.
    pub fn set_ticket_title(&mut self, ticket: &str, title: &str) {
        self.tickets.entry(ticket.to_string()).insert("title".into(), Value::String(title.to_string()));
    }

    /// The issue's title saved with [`Self::set_ticket_title`].
    pub fn ticket_title(&self, ticket: &str) -> Option<String> {
        let title = self.tickets.get(ticket)?.get("title")?.as_str()?.trim();
        (!title.is_empty()).then(|| title.to_string())
    }

    /// Remembers the branch each repo of ticket folder `ticket` started from, for its pull
    /// requests and "Update from base branch". `bases` is (repo, branch name).
    pub fn set_ticket_bases(&mut self, ticket: &str, bases: &[(String, String)]) {
        if bases.is_empty() {
            return;
        }
        let entry = self.tickets.entry(ticket.to_string());
        let map: Map<String, Value> = bases.iter().map(|(repo, base)| (repo.clone(), Value::String(base.clone()))).collect();
        entry.insert("bases".into(), Value::Object(map));
    }

    /// The branch repo `repo` of ticket folder `ticket` started from: the one saved at creation,
    /// else the repo's configured base branch. `None` when neither is set.
    pub fn base_branch(&self, ticket: &str, repo: &str) -> Option<String> {
        let saved = self.tickets.get(ticket).and_then(|t| t.get("bases")).and_then(|b| b.get(repo)).and_then(Value::as_str);
        let configured = self.repos.get(repo).and_then(|r| r.base_branch.as_deref());
        saved.or(configured).map(str::trim).filter(|b| !b.is_empty()).map(String::from)
    }

    /// Forgets ticket folder `ticket` (after it was finished). Returns true if it was listed.
    pub fn remove_ticket(&mut self, ticket: &str) -> bool {
        let known = self.tickets.get(ticket).is_some();
        self.tickets.remove(ticket);
        known
    }
}

/// Re-reads `file` right before writing, so edits made meanwhile (by the PhpStorm plugin, by hand)
/// are kept: loads it, applies `change`, and saves it when `change` returns true. Returns the
/// config as it is on disk afterwards. Calls within this process never overlap.
pub fn update(file: &Path, change: impl FnOnce(&mut WorkspaceConfig) -> bool) -> Result<WorkspaceConfig, String> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    // a poisoned lock only means another update panicked; the file itself is still whole
    let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut cfg = WorkspaceConfig::load(file)?;
    if change(&mut cfg) {
        cfg.save(file)?;
    }
    Ok(cfg)
}

/// A tiny insertion-ordered string map, so repos keep their order (backend before frontend)
/// without pulling in another crate. Serializes as a JSON object.
pub mod indexmap_like {
    use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
    use serde::ser::{Serialize, SerializeMap, Serializer};

    /// Entries this app can not use (a value it can not read, a name [`OrderedMap::retain`]
    /// rejected) are kept aside in the second field: nothing here returns them, but they are
    /// written back on save, after the others, so saving never removes them from the file.
    #[derive(Debug, Clone, PartialEq)]
    pub struct OrderedMap<V>(pub Vec<(String, V)>, Vec<(String, serde_json::Value)>);

    impl<V> Default for OrderedMap<V> {
        fn default() -> Self {
            OrderedMap(Vec::new(), Vec::new())
        }
    }

    impl<V> OrderedMap<V> {
        /// True when nothing would be written, the entries kept aside included.
        pub fn is_empty(&self) -> bool {
            self.0.is_empty() && self.1.is_empty()
        }
        pub fn get(&self, k: &str) -> Option<&V> {
            self.0.iter().find(|(key, _)| key == k).map(|(_, v)| v)
        }
        pub fn keys(&self) -> impl Iterator<Item = &String> {
            self.0.iter().map(|(k, _)| k)
        }
        pub fn iter(&self) -> impl Iterator<Item = (&String, &V)> {
            self.0.iter().map(|(k, v)| (k, v))
        }
        pub fn insert(&mut self, k: String, v: V) {
            self.1.retain(|(key, _)| *key != k);
            if let Some(slot) = self.0.iter_mut().find(|(key, _)| *key == k) {
                slot.1 = v;
            } else {
                self.0.push((k, v));
            }
        }
        pub fn remove(&mut self, k: &str) {
            self.0.retain(|(key, _)| key != k);
        }
        /// Stops using the entries whose name `keep` rejects. They are kept aside, see the type.
        pub fn retain(&mut self, mut keep: impl FnMut(&str) -> bool)
        where
            V: Serialize,
        {
            let (kept, rejected): (Vec<_>, Vec<_>) = std::mem::take(&mut self.0).into_iter().partition(|(k, _)| keep(k));
            self.0 = kept;
            for (k, v) in rejected {
                if let Ok(v) = serde_json::to_value(&v) {
                    self.1.push((k, v));
                }
            }
        }
        pub fn entry(&mut self, k: String) -> &mut V
        where
            V: Default,
        {
            if let Some(i) = self.0.iter().position(|(key, _)| *key == k) {
                &mut self.0[i].1
            } else {
                self.1.retain(|(key, _)| *key != k);
                self.0.push((k, V::default()));
                &mut self.0.last_mut().unwrap().1
            }
        }
    }

    impl<V: Serialize> Serialize for OrderedMap<V> {
        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            let mut m = s.serialize_map(Some(self.0.len() + self.1.len()))?;
            for (k, v) in &self.0 {
                m.serialize_entry(k, v)?;
            }
            for (k, v) in &self.1 {
                m.serialize_entry(k, v)?;
            }
            m.end()
        }
    }

    impl<'de, V: Deserialize<'de>> Deserialize<'de> for OrderedMap<V> {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct Vis<V>(std::marker::PhantomData<V>);
            impl<'de, V: Deserialize<'de>> Visitor<'de> for Vis<V> {
                type Value = OrderedMap<V>;
                fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                    f.write_str("an object")
                }
                fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Self::Value, A::Error> {
                    let mut out = Vec::new();
                    let mut unread = Vec::new();
                    while let Some((k, v)) = a.next_entry::<String, serde_json::Value>()? {
                        // set entries we can't read aside instead of rejecting the whole file
                        match V::deserialize(v.clone()) {
                            Ok(v) => out.push((k, v)),
                            Err(_) => unread.push((k, v)),
                        }
                    }
                    Ok(OrderedMap(out, unread))
                }
            }
            d.deserialize_map(Vis(std::marker::PhantomData))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_keeps_order_and_unknown_fields() {
        let text = r#"{
  "name": "klant-x",
  "branchPattern": "feature/{ticket}",
  "repos": {
    "frontend": { "baseBranch": "main", "copy": [".env"], "future": 1 },
    "backend": { "url": "git@x:y.git" }
  },
  "tickets": { "LOGIN-42": { "branch": "feature/LOGIN-42", "note": "x" } },
  "newerField": { "a": true }
}"#;
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join(FILE_NAME);
        std::fs::write(&f, text).unwrap();
        let cfg = WorkspaceConfig::load(&f).unwrap();
        assert_eq!(cfg.repos.keys().cloned().collect::<Vec<_>>(), vec!["frontend", "backend"]);
        assert_eq!(cfg.repos.get("backend").unwrap().copy, default_copy());
        assert_eq!(cfg.tickets.get("LOGIN-42").unwrap()["branch"], "feature/LOGIN-42");
        assert_eq!(cfg.branch_for("OTHER-1"), "feature/OTHER-1");
        cfg.save(&f).unwrap();
        let again: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert_eq!(again["newerField"]["a"], true);
        assert_eq!(again["repos"]["frontend"]["future"], 1);
        assert_eq!(again["tickets"]["LOGIN-42"]["note"], "x");
    }

    #[test]
    fn update_rereads_and_remove_ticket() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join(FILE_NAME);
        std::fs::write(&f, r#"{"name":"w","repos":{"api":{}},"tickets":{"A-1":{"branch":"feature/A-1"}}}"#).unwrap();
        let stale = WorkspaceConfig::load(&f).unwrap();
        // someone else adds a field and a ticket after we loaded
        std::fs::write(
            &f,
            r#"{"name":"w","repos":{"api":{}},"tickets":{"A-1":{"branch":"feature/A-1"},"B-2":{"branch":"b2"}},"other":1}"#,
        )
        .unwrap();
        assert!(stale.tickets.get("B-2").is_none());
        let cfg = update(&f, |c| {
            c.set_ticket_branch("C-3", "feature/C-3");
            true
        })
        .unwrap();
        assert_eq!(cfg.tickets.get("B-2").unwrap()["branch"], "b2");
        let cfg = update(&f, |c| c.remove_ticket("A-1")).unwrap();
        assert!(cfg.tickets.get("A-1").is_none());
        let on_disk: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert_eq!(on_disk["other"], 1);
        assert_eq!(on_disk["tickets"]["B-2"]["branch"], "b2");
        assert_eq!(on_disk["tickets"]["C-3"]["branch"], "feature/C-3");
        assert!(on_disk["tickets"].get("A-1").is_none());
        // nothing to change: the file is not rewritten
        let before = std::fs::read_to_string(&f).unwrap();
        std::fs::write(&f, before.replace("\n", "\n\n")).unwrap();
        let spaced = std::fs::read_to_string(&f).unwrap();
        update(&f, |c| c.remove_ticket("nope")).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), spaced);
        assert!(update(&dir.path().join("missing.json"), |_| true).is_err());
    }

    #[test]
    fn missing_name_falls_back_to_folder() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("acme");
        std::fs::create_dir(&ws).unwrap();
        std::fs::write(ws.join(FILE_NAME), r#"{"repos":{"../evil":{},"api":{}}}"#).unwrap();
        let cfg = WorkspaceConfig::load(&ws.join(FILE_NAME)).unwrap();
        assert_eq!(cfg.name, "acme");
        assert_eq!(cfg.repos.keys().cloned().collect::<Vec<_>>(), vec!["api"]);
    }

    /// Entries the app does not use (a name that is no folder name, a value it can not read)
    /// used to be dropped from the file by the next create or finish.
    #[test]
    fn saving_keeps_the_entries_it_does_not_use() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join(FILE_NAME);
        let text = r#"{
  "name": "w",
  "repos": {
    "api": { "baseBranch": "develop" },
    "my site": { "url": "git@x:site.git", "copy": ["a"] },
    "odd": { "copy": "vendor" }
  },
  "tickets": { "OLD 1": { "branch": "feature/old" }, "T-2": "feature/t2", "T-3": 5 }
}"#;
        std::fs::write(&f, text).unwrap();
        let cfg = WorkspaceConfig::load(&f).unwrap();
        // still not used: these names never become folders
        assert_eq!(cfg.repos.keys().cloned().collect::<Vec<_>>(), vec!["api"]);
        assert!(cfg.tickets.keys().next().is_none() && !cfg.tickets.is_empty());

        update(&f, |c| {
            c.set_ticket_branch("NEW-1", "feature/NEW-1");
            c.set_ticket_branch("T-2", "feature/T-2");
            true
        })
        .unwrap();
        update(&f, |c| c.remove_ticket("NEW-1")).unwrap();
        let on_disk: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert_eq!(on_disk["repos"]["my site"]["url"], "git@x:site.git");
        assert_eq!(on_disk["repos"]["my site"]["copy"][0], "a");
        assert_eq!(on_disk["repos"]["odd"]["copy"], "vendor");
        assert_eq!(on_disk["repos"]["api"]["baseBranch"], "develop");
        assert_eq!(on_disk["tickets"]["OLD 1"]["branch"], "feature/old");
        assert_eq!(on_disk["tickets"]["T-3"], 5);
        // an entry that is set replaces the unreadable one instead of doubling the key
        assert_eq!(on_disk["tickets"]["T-2"]["branch"], "feature/T-2");
        assert_eq!(on_disk["tickets"].as_object().unwrap().len(), 3);
        assert!(!dir.path().join(format!("{FILE_NAME}.tmp")).exists());
    }
}
