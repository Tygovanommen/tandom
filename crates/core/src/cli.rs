//! The agents' CLIs as installed programs: which version is here, which is the latest, and how
//! this copy is updated and removed. For the "Version" row of an agent in the settings and for the
//! diagnostics.
//!
//! Tandom does not update or remove a CLI itself: how that goes depends on how it was installed, and the
//! installer knows best. It only says what to type ([`UpdateWay::Command`]), and the app types
//! that into a terminal tab where the user sees what happens.
//!
//! # What this was checked against (2026-12-20)
//!
//! - `claude --version` (v2.1.332) prints `2.1.332 (Claude Code)`; `codex --version` (the copy in
//!   the ChatGPT app) prints `codex-cli 0.177.4`.
//! - `claude update --help`: "Check for updates and install if available; package-manager
//!   installs update through the package manager". So `claude update` is right however Claude
//!   Code was installed.
//! - `https://registry.npmjs.org/<package>/latest` answers with the package's manifest, whose
//!   `version` is the latest release (`@anthropic-ai/claude-code` 2.1.353, `@openai/codex`
//!   0.179.0 on that day). Claude Code's own installer and Homebrew may be a little behind npm.
//! - NOT run: the npm and Homebrew commands for Codex (it was installed neither way where this
//!   was written). They are the ones Codex's README gives for installing it.
//! - Removing (2026-12-27): only Claude Code documents it (code.claude.com/docs/en/setup). For the
//!   others [`uninstall_command`] takes away what their install scripts put there, read that day.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::Value;

use crate::agent::Provider;
use crate::env;
use crate::setup::quoted;
use crate::update::{first_line, is_newer, parse_version, run};

/// `--version` answers at once; a CLI that hangs is not waited for.
const VERSION_TIMEOUT: Duration = Duration::from_secs(8);
const LATEST_TIMEOUT: Duration = Duration::from_secs(10);

/// An agent's CLI as it is installed here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledCli {
    pub provider: Provider,
    /// Where it was found; `None`: not installed.
    pub program: Option<PathBuf>,
    /// Its version (`2.1.332`); `None` when it is not installed or did not say.
    pub version: Option<String>,
    /// How this copy is updated; [`UpdateWay::Unknown`] when it is not installed.
    pub update: UpdateWay,
    /// What removes this copy, to type into a terminal; `None` when that is not known (or it is
    /// part of another app).
    pub uninstall: Option<String>,
}

/// How a copy of a CLI gets a newer version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateWay {
    /// By typing this into a terminal.
    Command(String),
    /// It is part of this app (`ChatGPT`) and updates with it.
    WithApp(String),
    /// Not known: the way it was installed.
    Unknown,
}

/// The npm package a CLI is published as; its `latest` tag is the newest release.
fn package(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude | Provider::DeepSeek => "@anthropic-ai/claude-code",
        Provider::Codex => "@openai/codex",
        Provider::Copilot => "@github/copilot",
        Provider::Kimi => "@moonshot-ai/kimi-code",
        // not on npm: see `latest`
        Provider::Antigravity => "",
    }
}

/// *blocking* (runs the CLI's `--version`). The CLI of `provider` as found on this computer.
pub fn installed(provider: Provider) -> InstalledCli {
    let program = provider.find_program();
    let version = program.as_deref().and_then(|program| {
        let (ok, out, _) = run(program, ["--version"], VERSION_TIMEOUT);
        ok.then(|| version_in(&out)).flatten()
    });
    // what the name on the PATH points at tells how it was installed
    let real = program.as_deref().map(|program| std::fs::canonicalize(program).unwrap_or_else(|_| program.to_path_buf()));
    let update = real.as_deref().map_or(UpdateWay::Unknown, |real| update_way(provider, real));
    let uninstall = program.as_deref().zip(real.as_deref()).and_then(|(program, real)| uninstall_command(provider, program, real));
    let found = InstalledCli { provider, program, version, update, uninstall };
    remember(&found);
    found
}

/// What [`installed`] last found, one entry per provider at most.
static FOUND: Mutex<Vec<InstalledCli>> = Mutex::new(Vec::new());

fn remember(cli: &InstalledCli) {
    let Ok(mut found) = FOUND.lock() else {
        return;
    };
    match found.iter_mut().find(|other| other.provider == cli.provider) {
        Some(other) => *other = cli.clone(),
        None => found.push(cli.clone()),
    }
}

/// *blocking* the first time per provider (it runs the CLI's `--version`), free afterwards:
/// what [`installed`] last found, looked up once if it has not run yet. For a screen that only
/// wants the version in passing and should not start a CLI every time it is drawn; the settings
/// re-check with [`installed`] and this follows along.
pub fn installed_once(provider: Provider) -> InstalledCli {
    let known = FOUND.lock().ok().and_then(|found| found.iter().find(|cli| cli.provider == provider).cloned());
    known.unwrap_or_else(|| installed(provider))
}

/// *blocking* (one request, a second or so). The latest released version of `provider`'s CLI.
pub fn latest(provider: Provider) -> Result<String, String> {
    let name = provider.cli_name();
    let Some(curl) = env::find("curl") else {
        return Err("curl is not installed".to_string());
    };
    let url = match provider {
        Provider::Antigravity => ACP_REGISTRY.to_string(),
        _ => format!("https://registry.npmjs.org/{}/latest", package(provider)),
    };
    let (ok, out, err) = run(&curl, ["-fsSL", "-H", "Accept: application/json", "-H", "User-Agent: Tandom", &url], LATEST_TIMEOUT);
    if !ok {
        return Err(format!("Could not look up the latest {name}: {}", first_line(&err)));
    }
    let found = if provider == Provider::Antigravity { listed_in(&out, "antigravity-acp") } else { latest_in(&out) };
    found.ok_or_else(|| format!("Could not look up the latest {name}: the answer names no version"))
}

/// The list of agents that speak the Agent Client Protocol, with the latest version of each.
const ACP_REGISTRY: &str = "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";

/// The version of agent `id` in [`ACP_REGISTRY`]'s answer.
fn listed_in(json: &str, id: &str) -> Option<String> {
    let registry: Value = serde_json::from_str(json).ok()?;
    let agent = registry.get("agents")?.as_array()?.iter().find(|agent| agent.get("id").and_then(Value::as_str) == Some(id))?;
    latest_in(&agent.to_string())
}

/// The `version` of a package manifest as the npm registry gives it.
fn latest_in(json: &str) -> Option<String> {
    let manifest: Value = serde_json::from_str(json).ok()?;
    let version = manifest.get("version")?.as_str()?.trim();
    parse_version(version).map(|_| version.to_string())
}

/// The version in what `--version` prints: the first word that is one (`2.1.332 (Claude Code)`,
/// `codex-cli 0.177.4`).
pub fn version_in(output: &str) -> Option<String> {
    output
        .split_whitespace()
        .map(|word| word.trim_start_matches(['v', 'V']).trim_end_matches(['.', ',']))
        .find(|word| word.starts_with(|c: char| c.is_ascii_digit()) && word.contains('.') && parse_version(word).is_some())
        .map(String::from)
}

/// Whether `latest` is a newer version than the `installed` one.
pub fn update_available(installed: &str, latest: &str) -> bool {
    is_newer(latest, installed)
}

/// How the copy at `program` (links followed) is updated. Most CLIs update themselves however
/// they were installed (their `--help`, 2026-12-24). Codex has no such command: the folder it is in tells who installed it.
pub fn update_way(provider: Provider, program: &Path) -> UpdateWay {
    let own = match provider {
        Provider::Claude | Provider::DeepSeek => Some("claude update"),
        Provider::Copilot => Some("copilot update"),
        Provider::Kimi => Some("kimi upgrade"),
        Provider::Antigravity => Some("agy update"),
        Provider::Codex => None,
    };
    if let Some(command) = own {
        return UpdateWay::Command(command.to_string());
    }
    let parts: Vec<String> = program.components().map(|part| part.as_os_str().to_string_lossy().into_owned()).collect();
    let has = |name: &str| parts.iter().any(|part| part == name);
    if let Some(app) = parts.iter().find_map(|part| part.strip_suffix(".app")) {
        return UpdateWay::WithApp(app.to_string());
    }
    if has("node_modules") {
        return UpdateWay::Command(format!("npm install -g {}@latest", package(provider)));
    }
    if has("Cellar") || has("Caskroom") || has("homebrew") || has("linuxbrew") {
        return UpdateWay::Command("brew upgrade codex".to_string());
    }
    UpdateWay::Unknown
}

/// What removes the copy found at `program`, which is `real` with links followed. Only the program:
/// the agent's settings, sign-in and sessions stay. `None` for a place no installer we know uses,
/// as a guess here would delete the wrong thing.
pub fn uninstall_command(provider: Provider, program: &Path, real: &Path) -> Option<String> {
    let parts: Vec<&str> = real.iter().filter_map(|part| part.to_str()).collect();
    if parts.iter().any(|part| part.ends_with(".app")) {
        return None;
    }
    let up_to = |count: usize| parts[..count].iter().collect::<PathBuf>();
    if let Some(at) = parts.iter().position(|part| *part == "node_modules") {
        // pnpm and bun have a node_modules of their own, not in a `lib`
        let package = package(provider);
        let npms = at > 0 && parts[at - 1] == "lib" && !package.is_empty() && parts[at + 1..].join("/").starts_with(&format!("{package}/"));
        // the npm in the terminal may be that of another Node.js, so it is told where
        return npms.then(|| format!("npm uninstall -g --prefix {} {package}", quoted(&up_to(at - 1))));
    }
    for (folder, command) in [("Caskroom", "brew uninstall --cask"), ("Cellar", "brew uninstall")] {
        if let Some(at) = parts.iter().position(|part| *part == folder) {
            return parts.get(at + 1).map(|name| format!("{command} {name}"));
        }
    }
    // the agents' own install scripts
    let within = |folders: [&str; 2]| parts.windows(2).position(|pair| pair == folders).map(|at| up_to(at + 2));
    match provider {
        Provider::Claude | Provider::DeepSeek => {
            let versions = within(["claude", "versions"])?;
            Some(format!("rm -f {} && rm -rf {}", quoted(program), quoted(versions.parent()?)))
        }
        Provider::Codex => {
            let releases = within(["packages", "standalone"])?;
            let helper = program.with_file_name("codex-code-mode-host");
            Some(format!("rm -f {} {} && rm -rf {}", quoted(program), quoted(&helper), quoted(&releases)))
        }
        // next to its settings and sessions, in ~/.kimi-code; the .bak is the version before
        Provider::Kimi if real.ends_with(".kimi-code/bin/kimi") => Some(format!("rm -f {} {}", quoted(program), quoted(&real.with_file_name("kimi.bak")))),
        // a single file
        Provider::Copilot if real.ends_with(".local/bin/copilot") => Some(format!("rm -f {}", quoted(real))),
        Provider::Antigravity if real.ends_with(".local/bin/agy") => Some(format!("rm -f {}", quoted(real))),
        Provider::Kimi | Provider::Copilot | Provider::Antigravity => None,
    }
}

/// One line about an installed CLI for the diagnostics: where it is and its version.
pub fn describe(cli: &InstalledCli) -> String {
    match (&cli.program, &cli.version) {
        (None, _) => "not found".to_string(),
        (Some(program), Some(version)) => format!("{} ({version})", program.display()),
        (Some(program), None) => format!("{} (version unknown)", program.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_is_the_first_word_that_is_one() {
        assert_eq!(version_in("2.1.332 (Claude Code)\n").as_deref(), Some("2.1.332"));
        assert_eq!(version_in("codex-cli 0.177.4").as_deref(), Some("0.177.4"));
        assert_eq!(version_in("codex v1.2.0-beta.3").as_deref(), Some("1.2.0-beta.3"));
        assert_eq!(version_in("GitHub Copilot CLI 1.0.129.\nRun 'copilot update'").as_deref(), Some("1.0.129"));
        assert_eq!(version_in("command not found"), None);
        assert_eq!(version_in("build 42"), None);
        assert_eq!(version_in(""), None);
    }

    #[test]
    fn the_latest_version_is_read_from_the_registry_answer() {
        assert_eq!(latest_in(r#"{"name":"@openai/codex","version":"0.179.0","bin":{}}"#).as_deref(), Some("0.179.0"));
        assert_eq!(latest_in(r#"{"name":"x","version":"latest"}"#), None);
        assert_eq!(latest_in(r#"{"name":"x"}"#), None);
        assert_eq!(latest_in("Not found"), None);
    }

    #[test]
    fn the_latest_version_is_read_from_the_agent_registry() {
        let registry = r#"{"agents":[{"id":"gemini","version":"0.74.1"},{"id":"antigravity-acp","version":"1.6.2"}]}"#;
        assert_eq!(listed_in(registry, "antigravity-acp").as_deref(), Some("1.6.2"));
        assert_eq!(listed_in(registry, "other"), None);
    }

    #[test]
    fn an_update_is_a_newer_version_only() {
        assert!(update_available("2.1.332", "2.1.353"));
        assert!(update_available("0.99.0", "0.177.4"));
        assert!(!update_available("2.1.353", "2.1.353"));
        // a build ahead of the registry (Homebrew, a preview) is not offered an older one
        assert!(!update_available("2.2.0", "2.1.353"));
        assert!(!update_available("unknown", "2.1.353"));
    }

    #[test]
    fn how_to_update_follows_from_where_the_cli_is() {
        let way = |provider, path: &str| update_way(provider, Path::new(path));
        let command = |text: &str| UpdateWay::Command(text.to_string());
        // Claude Code updates itself, wherever it is
        assert_eq!(way(Provider::Claude, "/Users/t/.local/share/claude/versions/2.1.332"), command("claude update"));
        assert_eq!(way(Provider::Claude, "/opt/homebrew/lib/node_modules/@anthropic-ai/claude-code/cli.js"), command("claude update"));

        assert_eq!(
            way(Provider::Codex, "/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex"),
            UpdateWay::WithApp("ChatGPT".to_string())
        );
        assert_eq!(
            way(Provider::Codex, "/Users/t/.nvm/versions/node/v22.1.0/lib/node_modules/@openai/codex/bin/codex.js"),
            command("npm install -g @openai/codex@latest")
        );
        // npm's own folder under Homebrew is still npm's
        assert_eq!(
            way(Provider::Codex, "/opt/homebrew/lib/node_modules/@openai/codex/bin/codex.js"),
            command("npm install -g @openai/codex@latest")
        );
        assert_eq!(way(Provider::Codex, "/opt/homebrew/Cellar/codex/0.177.0/bin/codex"), command("brew upgrade codex"));
        assert_eq!(way(Provider::Codex, "/opt/homebrew/Caskroom/codex/0.177.0/codex"), command("brew upgrade codex"));
        assert_eq!(way(Provider::Codex, "/usr/local/bin/codex"), UpdateWay::Unknown);
    }

    #[test]
    fn how_to_uninstall_follows_from_where_the_cli_is() {
        let command = |provider, program: &str, real: &str| uninstall_command(provider, Path::new(program), Path::new(real));
        let some = |text: &str| Some(text.to_string());
        // npm, in the folder of that Node.js (Herd's has a space in it)
        assert_eq!(
            command(Provider::Kimi, "/U/t/App Support/v24/bin/kimi", "/U/t/App Support/v24/lib/node_modules/@moonshot-ai/kimi-code/dist/main.mjs"),
            some("npm uninstall -g --prefix '/U/t/App Support/v24' @moonshot-ai/kimi-code")
        );
        assert_eq!(command(Provider::Codex, "/b/codex", "/x/lib/node_modules/@openai/codex-other/bin/codex.js"), None, "another package");
        assert_eq!(command(Provider::Codex, "/b/codex", "/U/t/.bun/install/global/node_modules/@openai/codex/bin/codex.js"), None, "not npm's");
        // Homebrew
        assert_eq!(
            command(Provider::Claude, "/opt/homebrew/bin/claude", "/opt/homebrew/Caskroom/claude-code@latest/2.1.332/claude"),
            some("brew uninstall --cask claude-code@latest")
        );
        assert_eq!(command(Provider::Copilot, "/opt/homebrew/bin/copilot", "/opt/homebrew/Cellar/copilot-cli/1.0/bin/copilot"), some("brew uninstall copilot-cli"));
        // their own install scripts
        assert_eq!(
            command(Provider::Claude, "/U/t/.local/bin/claude", "/U/t/.local/share/claude/versions/2.1.332"),
            some("rm -f '/U/t/.local/bin/claude' && rm -rf '/U/t/.local/share/claude'")
        );
        assert_eq!(
            command(Provider::Codex, "/U/t/.local/bin/codex", "/U/t/.codex/packages/standalone/releases/0.179.0/bin/codex"),
            some("rm -f '/U/t/.local/bin/codex' '/U/t/.local/bin/codex-code-mode-host' && rm -rf '/U/t/.codex/packages/standalone'")
        );
        assert_eq!(
            command(Provider::Kimi, "/U/t/.kimi-code/bin/kimi", "/U/t/.kimi-code/bin/kimi"),
            some("rm -f '/U/t/.kimi-code/bin/kimi' '/U/t/.kimi-code/bin/kimi.bak'")
        );
        assert_eq!(command(Provider::Antigravity, "/U/t/.local/bin/agy", "/U/t/.local/bin/agy"), some("rm -f '/U/t/.local/bin/agy'"));
        // part of an app, or put there by who knows what
        assert_eq!(command(Provider::Codex, "/A/ChatGPT.app/C/codex", "/A/ChatGPT.app/C/codex"), None);
        for provider in Provider::ALL {
            assert_eq!(command(provider, "/usr/local/bin/x", "/usr/local/bin/x"), None);
        }
    }

    #[test]
    fn a_cli_is_described_by_its_place_and_version() {
        let cli = |program: Option<&str>, version: Option<&str>| InstalledCli {
            provider: Provider::Claude,
            program: program.map(PathBuf::from),
            version: version.map(String::from),
            update: UpdateWay::Unknown,
            uninstall: None,
        };
        assert_eq!(describe(&cli(None, None)), "not found");
        assert_eq!(describe(&cli(Some("/bin/claude"), Some("2.1.332"))), "/bin/claude (2.1.332)");
        assert_eq!(describe(&cli(Some("/bin/claude"), None)), "/bin/claude (version unknown)");
    }
}
