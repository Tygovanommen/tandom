//! The Claude models the pickers offer: the ones the installed Claude Code lists itself.
//!
//! The CLI's answer to `initialize` (see "Slash commands" in [`crate::claude`]) has a `models`
//! list next to its commands. Checked on 2026-12-22 (v2.1.355), an entry has:
//!
//! - `value`: what `--model` takes, `default` or an alias (`opus`) for some;
//! - `resolvedModel`: the full id behind it (`claude-opus-5-6`);
//! - `displayName`: "Opus 5.6", or "Default (recommended)" for `default`. Without a claude.ai
//!   login (an API key) it is only "Opus", and the `description` starts with the version:
//!   "Opus 5.6 · For complex work and everyday tasks · $4/$20 per Mtok";
//! - `overflow`: true for the older versions, which the CLI keeps out of its own first list.
//!
//! `default` is what the account gets, also when the user's own settings name another model, and
//! `availableModels` in those settings shortens the list. So a new model shows up once the CLI
//! knows it, without a new version of Tandom.
//!
//! [`refresh`] asks the CLI and keeps the answer in `claude-models.json` next to the state file,
//! which [`restore`] reads at startup. Before the first answer, or with a CLI that lists no
//! versions, there is the short [`built_in`] list.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::agent::{ClaudeOptions, ModelChoice, ModelFamily};
use crate::state::{AppState, ClaudeConnection};
use crate::text::str_field;

/// How long an answer of the CLI counts as fresh for [`refresh`].
const FRESH: Duration = Duration::from_secs(10 * 60);

/// The models on offer.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Listed {
    /// The full id of the model used when nothing names one.
    default: String,
    families: Vec<ModelFamily>,
}

/// What the CLI last listed; `None` until it did.
static LISTED: Mutex<Option<Listed>> = Mutex::new(None);

/// When [`refresh`] last asked, and for which connection.
static ASKED: Mutex<Option<(Instant, ClaudeConnection)>> = Mutex::new(None);

/// The models to offer while the CLI has not listed its own.
fn built_in() -> Listed {
    let version = |id: &str, label: &str| ModelChoice { id: Some(id.to_string()), label: label.to_string() };
    let family = |label: &str, newest: ModelChoice, older: Vec<ModelChoice>| ModelFamily { label: label.to_string(), models: vec![newest], older };
    Listed {
        default: "claude-opus-5-6".to_string(),
        families: vec![
            family("Opus", version("claude-opus-5-6", "5.6"), vec![version("claude-opus-5-5", "5.5"), version("claude-opus-5", "5")]),
            family("Fable", version("claude-fable-5-2", "5.2"), vec![version("claude-fable-5-1", "5.1")]),
            family("Sonnet", version("claude-sonnet-5-6", "5.6"), vec![version("claude-sonnet-5-5", "5.5"), version("claude-sonnet-5", "5")]),
            family("Haiku", version("claude-haiku-5-5", "5.5"), vec![]),
        ],
    }
}

fn current() -> Listed {
    LISTED.lock().ok().and_then(|listed| listed.clone()).unwrap_or_else(built_in)
}

/// The Claude models offered in the picker, grouped by family, in the CLI's order.
pub fn claude_model_families() -> Vec<ModelFamily> {
    current().families
}

/// The full id of the model a Claude session runs on when neither it nor the settings name one:
/// the CLI's recommended default for the account.
pub fn default_claude_model() -> String {
    current().default
}

/// The Claude models as one flat list, each labelled with family and version ("Opus 5.6"), the
/// older ones after the current ones of their family. Unlike Codex's list it has no "Default": a
/// Claude session always runs on a concrete model. Used to look an id's name up.
pub fn claude_models() -> Vec<ModelChoice> {
    let named = |family: ModelFamily| {
        let name = family.label;
        family.models.into_iter().chain(family.older).map(move |model| ModelChoice { id: model.id, label: format!("{name} {}", model.label) })
    };
    current().families.into_iter().flat_map(named).collect()
}

/// `<OS config dir>/tandom/claude-models.json`.
fn file() -> PathBuf {
    AppState::file().with_file_name("claude-models.json")
}

/// *blocking* (a small file). Offers what the CLI listed in an earlier run. Call once at startup.
pub fn restore() {
    let listed = std::fs::read_to_string(file()).ok().and_then(|text| parse(&serde_json::from_str(&text).ok()?));
    if let (Some(listed), Ok(mut now)) = (listed, LISTED.lock()) {
        now.get_or_insert(listed);
    }
}

/// *blocking* (runs the CLI for a moment, no model call). Has the CLI list its models, unless it
/// did for the same connection a few minutes ago; `force` asks anyway, for a CLI that was just
/// updated. When it can not say, what was known stays.
pub fn refresh(options: &ClaudeOptions, force: bool) {
    {
        let Ok(mut asked) = ASKED.lock() else {
            return;
        };
        if !force && asked.is_some_and(|(at, connection)| connection == options.connection && at.elapsed() < FRESH) {
            return;
        }
        *asked = Some((Instant::now(), options.connection));
    }
    // a folder of our own: the list is for every project, so no project's settings may shorten it
    let file = file();
    let dir = file.parent().unwrap_or(Path::new("/"));
    let answer = std::fs::create_dir_all(dir)
        .map_err(|e| format!("Could not create {}: {e}", dir.display()))
        .and_then(|()| crate::claude::read_models(dir, options));
    let models = match answer {
        Ok(models) => models,
        Err(error) => return crate::log::warn(&format!("The models of Claude: {error}")),
    };
    let Some(listed) = parse(&models) else {
        return crate::log::warn("The models of Claude: the CLI's list names no versions");
    };
    if let Ok(mut now) = LISTED.lock() {
        if now.as_ref() == Some(&listed) {
            return;
        }
        *now = Some(listed);
    }
    // a stand-in for the CLI (WS_CLAUDE_CLI) says nothing about the real one
    if options.program.is_none() {
        if let Err(error) = crate::files::write_private(&file, &format!("{:#}\n", json!(models))) {
            crate::log::warn(&format!("The models of Claude: {error}"));
        }
    }
}

/// The CLI's `models` list. An entry without a full id or a version in its name is left out;
/// `None` when nothing remains.
fn parse(models: &Value) -> Option<Listed> {
    let mut default = None;
    let mut families: Vec<ModelFamily> = Vec::new();
    for entry in models.as_array()? {
        let Some(id) = str_field(entry, "resolvedModel").map(str::trim).filter(|id| !id.is_empty()) else {
            continue;
        };
        if str_field(entry, "value") == Some("default") {
            default = Some(id.to_string());
            continue;
        }
        let known = |family: &ModelFamily| family.models.iter().chain(&family.older).any(|model| model.id.as_deref() == Some(id));
        if families.iter().any(known) {
            continue;
        }
        let described = || str_field(entry, "description")?.split_once(" · ").and_then(|(name, _)| split_name(name));
        let Some((name, version)) = str_field(entry, "displayName").and_then(split_name).or_else(described) else {
            continue;
        };
        let at = families.iter().position(|family| family.label == name).unwrap_or_else(|| {
            families.push(ModelFamily { label: name.to_string(), models: Vec::new(), older: Vec::new() });
            families.len() - 1
        });
        let older = entry.get("overflow").and_then(Value::as_bool).unwrap_or(false);
        let list = if older { &mut families[at].older } else { &mut families[at].models };
        list.push(ModelChoice { id: Some(id.to_string()), label: version.to_string() });
    }
    let offered = |id: &String| families.iter().flat_map(|f| f.models.iter().chain(&f.older)).any(|model| model.id.as_ref() == Some(id));
    // `availableModels` can leave the default itself out
    let first = families.iter().flat_map(|f| f.models.iter().chain(&f.older)).find_map(|model| model.id.clone())?;
    Some(Listed { default: default.filter(offered).unwrap_or(first), families })
}

/// "Opus 5.6" as ("Opus", "5.6"), "Sonnet 5 (1M context)" as ("Sonnet", "5 (1M context)");
/// `None` for a name without a version.
fn split_name(name: &str) -> Option<(&str, &str)> {
    let name = name.trim();
    let at = name.find(|c: char| c.is_ascii_digit())?;
    let family = name[..at].strip_suffix(' ')?.trim_end();
    (!family.is_empty() && !family.contains('(')).then_some((family, &name[at..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str, label: &str) -> ModelChoice {
        ModelChoice { id: Some(id.into()), label: label.into() }
    }

    fn entry(value: &str, id: &str, name: &str, older: bool) -> Value {
        json!({ "value": value, "resolvedModel": id, "displayName": name, "overflow": older })
    }

    #[test]
    fn the_list_of_the_cli_is_grouped_by_family() {
        let listed = parse(&json!([
            entry("default", "claude-sonnet-6", "Default (recommended)", false),
            entry("opus", "claude-opus-6-1", "Opus 6.1", false),
            entry("sonnet", "claude-sonnet-6", "Sonnet 6", false),
            entry("sonnet[1m]", "claude-sonnet-6[1m]", "Sonnet 6 (1M context)", false),
            entry("claude-opus-5-6", "claude-opus-5-6", "Opus 5.6", true),
            // twice the same, a family of its own, and what can not be named or started
            entry("claude-opus-6-1", "claude-opus-6-1", "Opus 6.1", true),
            entry("claude-saga-1", "claude-saga-1", "Saga 1", true),
            entry("custom", "my-model", "My model", false),
            json!({ "value": "opus", "displayName": "Opus 7" }),
            json!(7),
        ]))
        .unwrap();
        assert_eq!(listed.default, "claude-sonnet-6");
        let family = |label: &str, models: Vec<ModelChoice>, older: Vec<ModelChoice>| ModelFamily { label: label.into(), models, older };
        assert_eq!(
            listed.families,
            [
                family("Opus", vec![model("claude-opus-6-1", "6.1")], vec![model("claude-opus-5-6", "5.6")]),
                family("Sonnet", vec![model("claude-sonnet-6", "6"), model("claude-sonnet-6[1m]", "6 (1M context)")], vec![]),
                family("Saga", vec![], vec![model("claude-saga-1", "1")]),
            ]
        );
    }

    #[test]
    fn a_default_that_is_not_offered_gives_way_to_the_first_model() {
        let listed = parse(&json!([
            entry("default", "claude-opus-5-6", "Default (recommended)", false),
            entry("haiku", "claude-haiku-5-5", "Haiku 5.5", false),
        ]));
        assert_eq!(listed.unwrap().default, "claude-haiku-5-5");
    }

    #[test]
    fn a_version_in_the_description_counts_too() {
        let listed = parse(&json!([
            { "value": "default", "resolvedModel": "claude-opus-5-6", "displayName": "Default (recommended)", "description": "Use the default model (currently Opus 5.6) · $4/$20 per Mtok" },
            { "value": "opus", "resolvedModel": "claude-opus-5-6", "displayName": "Opus", "description": "Opus 5.6 · For complex work and everyday tasks · $4/$20 per Mtok" },
        ]))
        .unwrap();
        assert_eq!(listed.default, "claude-opus-5-6");
        assert_eq!(listed.families, [ModelFamily { label: "Opus".into(), models: vec![model("claude-opus-5-6", "5.6")], older: vec![] }]);
    }

    #[test]
    fn a_list_without_versions_is_not_used() {
        // as an older CLI may name them
        assert_eq!(parse(&json!([{ "value": "opus", "displayName": "Opus" }])), None);
        for other in [json!([]), json!(null), json!({}), json!([entry("default", "claude-opus-5-6", "Default", false)])] {
            assert_eq!(parse(&other), None, "{other}");
        }
    }

    #[test]
    fn the_built_in_default_is_offered() {
        let listed = built_in();
        assert!(listed.families.iter().flat_map(|f| &f.models).any(|m| m.id.as_ref() == Some(&listed.default)));
    }
}
