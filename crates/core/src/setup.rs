//! What the welcome screen checks: is git there, and is at least one coding agent installed and
//! signed in. Each check is a guess from files on disk (the CLIs keep their logins in the
//! keychain or in files of their own); the CLIs themselves have the final word when a session
//! starts.

use std::path::{Path, PathBuf};

use crate::state::ClaudeConnection;

/// One tool the app relies on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCheck {
    /// Where it was found; `None`: not installed (not on the PATH or in the usual places).
    pub program: Option<PathBuf>,
    /// For the agents: whether a sign-in was found. Always true for git.
    pub signed_in: bool,
}

impl ToolCheck {
    pub fn ready(&self) -> bool {
        self.program.is_some() && self.signed_in
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupCheck {
    pub git: ToolCheck,
    pub claude: ToolCheck,
    pub codex: ToolCheck,
    /// Another agent is installed; whether it is signed in shows with its first prompt.
    pub other_agent: bool,
}

impl SetupCheck {
    /// Git and at least one agent are ready: nothing to set up.
    pub fn complete(&self) -> bool {
        self.git.ready() && (self.claude.ready() || self.codex.ready() || self.other_agent)
    }
}

/// *blocking* (looks for programs). `connection`: how the user told Tandom Claude signs in.
pub fn check(connection: ClaudeConnection) -> SetupCheck {
    let home = dirs::home_dir().unwrap_or_default();
    let claude_dir = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()).map(PathBuf::from);
    SetupCheck {
        git: ToolCheck { program: crate::env::find("git"), signed_in: true },
        claude: ToolCheck {
            program: crate::env::find("claude"),
            signed_in: claude_signed_in(&home, claude_dir.as_deref(), connection, crate::agent::api_key_in_env()),
        },
        codex: ToolCheck { program: crate::codex::find_program(), signed_in: codex_signed_in(&crate::codex::codex_home()) },
        other_agent: crate::acp::AGENTS.iter().any(|agent| agent.provider.find_program().is_some())
            || (crate::env::deepseek_key().is_some() && crate::env::find("claude").is_some()),
    }
}

/// Claude Code keeps who is logged in under `oauthAccount` in `~/.claude.json` (or
/// `$CLAUDE_CONFIG_DIR/.claude.json`) and the token in the keychain (macOS) or
/// `.credentials.json`. With an API key from the environment no login is needed.
fn claude_signed_in(home: &Path, config_dir: Option<&Path>, connection: ClaudeConnection, key_in_env: bool) -> bool {
    if connection == ClaudeConnection::ApiKeyEnv && key_in_env {
        return true;
    }
    let dir = config_dir.map(Path::to_path_buf);
    let config = dir.as_ref().map_or_else(|| home.join(".claude.json"), |dir| dir.join(".claude.json"));
    let has_account = std::fs::read_to_string(&config)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .is_some_and(|json| json.get("oauthAccount").is_some_and(|account| !account.is_null()));
    let credentials = dir.unwrap_or_else(|| home.join(".claude")).join(".credentials.json");
    has_account || credentials.is_file()
}

/// `codex login` writes `auth.json` in the Codex home.
fn codex_signed_in(codex_home: &Path) -> bool {
    codex_home.join("auth.json").is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_sign_in_is_found_in_its_config() {
        let home = tempfile::tempdir().unwrap();
        let signed = |dir: Option<&Path>, connection, key| claude_signed_in(home.path(), dir, connection, key);
        assert!(!signed(None, ClaudeConnection::Login, false));
        assert!(signed(None, ClaudeConnection::ApiKeyEnv, true), "an API key needs no login");
        assert!(!signed(None, ClaudeConnection::Login, true), "a key in the environment is not used for Login");

        std::fs::write(home.path().join(".claude.json"), r#"{"oauthAccount": null}"#).unwrap();
        assert!(!signed(None, ClaudeConnection::Login, false));
        std::fs::write(home.path().join(".claude.json"), r#"{"oauthAccount": {"emailAddress": "a@b"}}"#).unwrap();
        assert!(signed(None, ClaudeConnection::Login, false));

        let other = home.path().join("other");
        std::fs::create_dir(&other).unwrap();
        assert!(!signed(Some(&other), ClaudeConnection::Login, false), "CLAUDE_CONFIG_DIR wins over the home folder");
        std::fs::write(other.join(".credentials.json"), "{}").unwrap();
        assert!(signed(Some(&other), ClaudeConnection::Login, false));
    }

    #[test]
    fn codex_sign_in_is_its_auth_file() {
        let home = tempfile::tempdir().unwrap();
        assert!(!codex_signed_in(home.path()));
        std::fs::write(home.path().join("auth.json"), "{}").unwrap();
        assert!(codex_signed_in(home.path()));
    }

    #[test]
    fn complete_needs_git_and_one_ready_agent() {
        let tool = |found: bool, signed_in: bool| ToolCheck { program: found.then(|| PathBuf::from("/bin/x")), signed_in };
        let check = |git, claude, codex| SetupCheck { git, claude, codex, other_agent: false };
        assert!(check(tool(true, true), tool(true, true), tool(false, false)).complete());
        assert!(check(tool(true, true), tool(false, false), tool(true, true)).complete());
        assert!(!check(tool(true, true), tool(true, false), tool(false, false)).complete());
        assert!(!check(tool(false, true), tool(true, true), tool(true, true)).complete());
    }
}
