//! DeepSeek: Claude Code with DeepSeek's own endpoint for that protocol, so [`crate::claude`] runs
//! it unchanged. The variables are the ones on
//! <https://api-docs.deepseek.com/quick_start/agent_integrations/claude_code> (read on 2026-12-24),
//! without `CLAUDE_CODE_EFFORT_LEVEL`: the effort is chosen in Tandom.
//!
//! It gets a Claude Code folder of its own ([`config_dir`]). A conversation held with Claude is
//! then never offered to go on with DeepSeek, and the user's Claude login and settings stay out
//! of it. Their skills, commands, subagents and instructions are linked into it.
//!
//! The key is `DEEPSEEK_API_KEY`, from the app's environment or the user's login shell. Tandom
//! does not store it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::agent::ModelChoice;

const URL: &str = "https://api.deepseek.com/anthropic";
const FLASH: &str = "deepseek-flash";
/// The same with the whole context of 1M tokens.
const FLASH_LARGE: &str = "deepseek-flash[1m]";
const PRO: &str = "deepseek-v4-pro";

/// What of the user's own Claude Code folder also goes for DeepSeek.
const SHARED: [&str; 4] = ["skills", "commands", "agents", "CLAUDE.md"];

pub const NO_KEY: &str = "DeepSeek needs an API key: add export DEEPSEEK_API_KEY=... to your shell profile (~/.zshrc), then choose Check again in the agent menu";

pub fn models() -> Vec<ModelChoice> {
    let model = |id: Option<&str>, label: &str| ModelChoice { id: id.map(String::from), label: label.to_string() };
    vec![model(None, "Default"), model(Some(FLASH_LARGE), "DeepSeek Flash"), model(Some(PRO), "DeepSeek V4 Pro")]
}

/// Its Claude Code folder, next to Tandom's own state.
pub fn config_dir() -> PathBuf {
    crate::state::AppState::file().with_file_name("deepseek")
}

/// Where its conversations are stored.
pub fn projects_dir() -> PathBuf {
    config_dir().join("projects")
}

/// *blocking* (small files). The environment Claude Code runs in for DeepSeek.
pub fn environment() -> Result<Vec<(&'static str, OsString)>, String> {
    let key = crate::env::deepseek_key().ok_or(NO_KEY)?;
    let dir = config_dir();
    let own = crate::history::projects_dir();
    prepare(&dir, own.parent().unwrap_or(Path::new("/"))).map_err(|e| format!("Could not prepare {}: {e}", dir.display()))?;
    Ok(variables(key, dir))
}

fn variables(key: OsString, dir: PathBuf) -> Vec<(&'static str, OsString)> {
    vec![
        ("ANTHROPIC_BASE_URL", URL.into()),
        ("ANTHROPIC_AUTH_TOKEN", key),
        ("ANTHROPIC_MODEL", FLASH_LARGE.into()),
        ("ANTHROPIC_DEFAULT_OPUS_MODEL", FLASH_LARGE.into()),
        ("ANTHROPIC_DEFAULT_SONNET_MODEL", FLASH_LARGE.into()),
        ("ANTHROPIC_DEFAULT_HAIKU_MODEL", FLASH.into()),
        ("CLAUDE_CODE_SUBAGENT_MODEL", FLASH.into()),
        ("CLAUDE_CODE_AUTO_COMPACT_WINDOW", "786432".into()),
        ("CLAUDE_CONFIG_DIR", dir.into()),
    ]
}

/// Makes the folder, with links to what it shares with the user's own.
fn prepare(dir: &Path, own: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    for name in SHARED {
        let (from, to) = (own.join(name), dir.join(name));
        if from.exists() && to.symlink_metadata().is_err() {
            std::os::unix::fs::symlink(from, to)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_shares_the_skills_but_not_the_login_or_settings() {
        let tmp = tempfile::tempdir().unwrap();
        let (own, dir) = (tmp.path().join("claude"), tmp.path().join("deepseek"));
        std::fs::create_dir_all(own.join("skills/deploy")).unwrap();
        std::fs::write(own.join("settings.json"), "{}").unwrap();
        prepare(&dir, &own).unwrap();
        prepare(&dir, &own).unwrap();
        assert!(dir.join("skills/deploy").is_dir());
        assert!(!dir.join("settings.json").exists() && !dir.join("commands").exists());
    }

    #[test]
    fn nothing_of_it_goes_to_anthropic() {
        let variables = variables("key".into(), "/x/deepseek".into());
        let of = |name: &str| variables.iter().find(|(known, _)| *known == name).map(|(_, value)| value.to_string_lossy().into_owned());
        assert_eq!(of("ANTHROPIC_BASE_URL").as_deref(), Some(URL));
        assert_eq!(of("CLAUDE_CONFIG_DIR").as_deref(), Some("/x/deepseek"));
        assert!(variables.iter().filter(|(name, _)| name.contains("MODEL")).all(|(_, value)| value.to_string_lossy().starts_with("deepseek-")));
    }
}
