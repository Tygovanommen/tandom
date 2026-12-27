//! What the welcome screen checks: is git there, and is at least one coding agent installed and
//! signed in. Each check is a guess from files on disk (the CLIs keep their logins in the
//! keychain or in files of their own); the CLIs themselves have the final word when a session
//! starts.

use std::path::{Path, PathBuf};

use crate::agent::Provider;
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

/// Whether an agent can be used on this computer, for the agent picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readiness {
    /// Nothing known that stops it. For an agent whose login Tandom can not see (Copilot, Kimi,
    /// Antigravity) this only says that it is installed.
    Ready,
    /// Installed, but no sign-in was found. A guess, so not a reason to refuse it.
    NotSignedIn,
    /// It needs an API key that is not there.
    NoKey,
    NotInstalled,
}

impl Readiness {
    /// Whether a session with it can be started at all.
    pub fn usable(self) -> bool {
        matches!(self, Readiness::Ready | Readiness::NotSignedIn)
    }
}

/// *blocking* (looks for the program and its login on disk; starts nothing once the PATH is
/// known). `connection`: as for [`check`].
pub fn readiness(provider: Provider, connection: ClaudeConnection) -> Readiness {
    if provider.find_program().is_none() {
        return Readiness::NotInstalled;
    }
    match provider {
        Provider::DeepSeek if crate::env::deepseek_key().is_none() => Readiness::NoKey,
        Provider::Claude if !claude_ready(connection) => Readiness::NotSignedIn,
        Provider::Codex if !codex_signed_in(&crate::codex::codex_home()) => Readiness::NotSignedIn,
        _ => Readiness::Ready,
    }
}

/// What gets an agent that is not [`Readiness::Ready`] going.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupStep {
    /// Run this in a terminal, where the user sees it and answers what it asks.
    Run(String),
    /// Open this page. `button`: what the button for it says; `then`: what to do there and after it.
    Open { button: &'static str, url: &'static str, then: &'static str },
}

/// How npm can install a program here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Npm {
    Missing,
    /// In its own global folder.
    Global,
    /// Its global folder is not the user's (Node.js from nodejs.org puts it in /usr/local, which
    /// is root's), so `npm install -g` would fail: into ~/.npm-global, which is on our PATH.
    OwnFolder,
}

/// *blocking* (runs `npm prefix`).
pub fn npm() -> Npm {
    let Some(npm) = crate::env::find("npm") else {
        return Npm::Missing;
    };
    let mut cmd = crate::env::command(npm);
    cmd.args(["prefix", "-g"]);
    let prefix = crate::proc::run(cmd, None, std::time::Duration::from_secs(5)).ok().filter(|done| done.status.is_some_and(|s| s.success())).map(|done| done.out());
    match prefix.as_deref().map(str::trim).filter(|prefix| !prefix.is_empty()) {
        Some(prefix) if !npm_can_write(Path::new(prefix)) => Npm::OwnFolder,
        // when it does not say, its own message in the terminal has to do
        _ => Npm::Global,
    }
}

/// npm puts the packages in `lib/node_modules` and links to them in `bin`; it makes what is missing.
fn npm_can_write(prefix: &Path) -> bool {
    [prefix.join("lib/node_modules"), prefix.join("bin")].iter().all(|dir| dir.ancestors().find(|dir| dir.exists()).is_some_and(writable))
}

fn writable(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    // SAFETY: `access` only reads the string, which ends in a zero.
    std::ffi::CString::new(dir.as_os_str().as_bytes()).is_ok_and(|dir| unsafe { libc::access(dir.as_ptr(), libc::W_OK) } == 0)
}

/// Installs `package` with npm, then signs in with `login`, a command of the program it brings.
fn with_npm(npm: Npm, package: &str, login: &str) -> SetupStep {
    match npm {
        Npm::Missing => SetupStep::Open {
            button: "Get Node.js",
            url: "https://nodejs.org/en/download",
            then: "This agent is installed with npm, which comes with Node.js. Install Node.js from the page that opened, then choose Check again in the agent menu.",
        },
        Npm::Global => SetupStep::Run(format!("npm install -g {package} && {login}")),
        Npm::OwnFolder => SetupStep::Run(format!("npm install -g --prefix ~/.npm-global {package} && ~/.npm-global/bin/{login}")),
    }
}

/// *blocking* (looks for the program). The step for `provider`; `None` when it is ready.
/// Installing goes on to signing in, so that one step is enough. Checked 2026-12-25: the npm
/// packages, the install script and Antigravity's page exist; the installs themselves were not run.
pub fn setup_step(provider: Provider, readiness: Readiness, npm: Npm) -> Option<SetupStep> {
    let install_claude = "curl -fsSL https://claude.ai/install.sh | bash";
    match readiness {
        Readiness::Ready => None,
        Readiness::NoKey => Some(SetupStep::Open {
            button: "Get a key",
            url: "https://platform.deepseek.com/api_keys",
            then: "Create a key on the page that opened. Then add export DEEPSEEK_API_KEY=... to your shell profile (~/.zshrc) and choose Check again in the agent menu.",
        }),
        Readiness::NotSignedIn => {
            let (name, args) = match provider {
                Provider::Codex => ("codex", "login"),
                _ => ("claude", "auth login"),
            };
            // the copy in the ChatGPT app is not on the PATH
            let program = match crate::env::find(name) {
                Some(_) => name.to_string(),
                None => provider.find_program().map_or(name.to_string(), |path| quoted(&path)),
            };
            Some(SetupStep::Run(format!("{program} {args}")))
        }
        Readiness::NotInstalled => Some(match provider {
            Provider::Claude => SetupStep::Run(format!("{install_claude} && ~/.local/bin/claude auth login")),
            // it runs in Claude Code, and needs no Claude account
            Provider::DeepSeek => SetupStep::Run(install_claude.to_string()),
            Provider::Codex => with_npm(npm, "@openai/codex", "codex login"),
            Provider::Copilot => with_npm(npm, "@github/copilot", "copilot login"),
            Provider::Kimi => with_npm(npm, "@moonshot-ai/kimi-code", "kimi login"),
            Provider::Antigravity => SetupStep::Open {
                button: "Install",
                url: "https://antigravity.google/docs/cli",
                then: "Install the Antigravity CLI as the page that opened says, then run agy login once in a terminal and choose Check again in the agent menu.",
            },
        }),
    }
}

/// `path` as one word of a shell command.
pub(crate) fn quoted(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', r"'\''"))
}

/// [`claude_signed_in`] for this user.
fn claude_ready(connection: ClaudeConnection) -> bool {
    let home = dirs::home_dir().unwrap_or_default();
    let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()).map(PathBuf::from);
    claude_signed_in(&home, config_dir.as_deref(), connection, crate::agent::api_key_in_env())
}

/// *blocking* (looks for programs). `connection`: how the user told Tandom Claude signs in.
pub fn check(connection: ClaudeConnection) -> SetupCheck {
    SetupCheck {
        git: ToolCheck { program: crate::env::find("git"), signed_in: true },
        claude: ToolCheck {
            program: crate::env::find("claude"),
            signed_in: claude_ready(connection),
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
    fn every_agent_that_is_not_ready_has_a_step() {
        for provider in Provider::ALL {
            assert!(setup_step(provider, Readiness::NotInstalled, Npm::Global).is_some());
            assert_eq!(setup_step(provider, Readiness::Ready, Npm::Global), None);
        }
        assert_eq!(quoted(Path::new("/A b/it's")), r"'/A b/it'\''s'");
    }

    #[test]
    fn installing_with_npm_depends_on_the_npm_there_is() {
        let codex = |npm| setup_step(Provider::Codex, Readiness::NotInstalled, npm);
        assert_eq!(codex(Npm::Global), Some(SetupStep::Run("npm install -g @openai/codex && codex login".into())));
        assert_eq!(codex(Npm::OwnFolder), Some(SetupStep::Run("npm install -g --prefix ~/.npm-global @openai/codex && ~/.npm-global/bin/codex login".into())));
        assert!(matches!(codex(Npm::Missing), Some(SetupStep::Open { button: "Get Node.js", .. })));
        // Claude Code has an installer of its own
        assert!(matches!(setup_step(Provider::Claude, Readiness::NotInstalled, Npm::Missing), Some(SetupStep::Run(_))));
    }

    #[test]
    fn npm_needs_a_folder_it_may_write_in() {
        use std::os::unix::fs::PermissionsExt as _;
        let prefix = tempfile::tempdir().unwrap();
        assert!(npm_can_write(prefix.path()), "it makes lib and bin itself");
        let modules = prefix.path().join("lib/node_modules");
        std::fs::create_dir_all(&modules).unwrap();
        std::fs::set_permissions(&modules, std::fs::Permissions::from_mode(0o555)).unwrap();
        assert!(!npm_can_write(prefix.path()));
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
