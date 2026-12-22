//! Signing in to a code host from the app, without a terminal.
//!
//! - **GitHub, GitLab**: the browser login of the host's own CLI (`gh auth login --web`, `glab auth
//!   login --web`), run in the background. The account is the CLI's, so the terminal has it too.
//! - **Bitbucket** has no CLI: an API token the user pastes goes to git's credential helper
//!   ([`super::bitbucket::sign_in`]).
//!
//! [`git_env`] lets git use the CLI's account for an HTTPS remote it has no login for itself.

use std::io::Read;
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use regex::Regex;

use super::{bitbucket, clean_host, first_line, host_of, run_cli, Forge};
use crate::{env, git};

/// How long `gh` gets to come up with its code.
const CODE_WAIT: Duration = Duration::from_secs(30);
/// How long the user gets in the browser; GitHub's code works for as long.
const BROWSER_WAIT: Duration = Duration::from_secs(900);
const CREDENTIAL_TIMEOUT: Duration = Duration::from_secs(15);

/// *instant*. Whether the app can sign in to `host` itself. A self-hosted GitLab needs an OAuth
/// application of its own first, or a token: that is for `glab auth login` in a terminal.
pub fn can_sign_in(forge: Forge, host: &str) -> bool {
    forge != Forge::GitLab || clean_host(forge, host) == forge.default_host()
}

/// A CLI's login that waits for the user in the browser. Dropping it stops the CLI.
pub struct SignIn {
    forge: Forge,
    child: Option<Child>,
    said: Arc<Mutex<String>>,
    page: Option<(String, String)>,
}

impl Drop for SignIn {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            crate::proc::terminate_owned(child);
        }
    }
}

/// *blocking* (`gh` asks GitHub for a code first). Starts the browser login of the host's CLI.
pub fn start(forge: Forge, host: &str) -> Result<SignIn, String> {
    let host = clean_host(forge, host);
    let cli = env::find(forge.cli()).ok_or_else(|| format!("{} is not installed ({}).", forge.cli(), forge.install_hint()))?;
    let args: Vec<String> = match forge {
        // `workflow`: without it GitHub refuses a push that changes a workflow file
        Forge::GitHub => ["auth", "login", "--hostname", &host, "--scopes", "workflow", "--skip-ssh-key", "--web"].map(String::from).to_vec(),
        Forge::GitLab => {
            let (ok, out, _) = run_cli(&cli, &["config", "get", "git_protocol", "--host", &host], Some(&host));
            let protocol = if ok && out.trim() == "https" { "https" } else { "ssh" };
            ["auth", "login", "--hostname", &host, "--git-protocol", protocol, "--web"].map(String::from).to_vec()
        }
        Forge::Bitbucket => return Err("Bitbucket needs an API token.".into()),
    };
    start_cli(forge, &host, &cli, &args)
}

fn start_cli(forge: Forge, host: &str, cli: &Path, args: &[String]) -> Result<SignIn, String> {
    let mut child = env::command(cli)
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GLAB_NO_PROMPT", "1")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run {}: {e}", cli.display()))?;
    let said = Arc::new(Mutex::new(String::new()));
    let pipes: [Option<Box<dyn Read + Send>>; 2] = [child.stdout.take().map(|p| Box::new(p) as _), child.stderr.take().map(|p| Box::new(p) as _)];
    for mut pipe in pipes.into_iter().flatten() {
        let said = said.clone();
        std::thread::spawn(move || {
            let mut chunk = [0u8; 1024];
            while let Ok(n @ 1..) = pipe.read(&mut chunk) {
                said.lock().unwrap_or_else(|e| e.into_inner()).push_str(&String::from_utf8_lossy(&chunk[..n]));
            }
        });
    }
    let mut sign_in = SignIn { forge, child: Some(child), said, page: None };
    // glab opens the browser itself; gh leaves that to who reads its code
    if forge == Forge::GitHub {
        let ends = Instant::now() + CODE_WAIT;
        while sign_in.page.is_none() {
            sign_in.page = parse_page(&sign_in.output(), host);
            if sign_in.page.is_none() {
                if let Some(result) = sign_in.ended() {
                    return Err(result.err().unwrap_or_else(|| "gh gave no code to sign in with.".into()));
                }
                if Instant::now() >= ends {
                    return Err(format!("No answer from {host}."));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
    Ok(sign_in)
}

/// The code and the page to type it on, in what `gh` prints.
fn parse_page(said: &str, host: &str) -> Option<(String, String)> {
    static CODE: OnceLock<Regex> = OnceLock::new();
    let code = CODE.get_or_init(|| Regex::new(r"\b[A-Z0-9]{4}-[A-Z0-9]{4}\b").unwrap()).find(said)?.as_str();
    let start = format!("https://{host}/");
    // a whole line, so the address is not cut off half-way
    let line = said.split_inclusive('\n').find(|l| l.ends_with('\n') && l.contains(&start))?;
    let url = line[line.find(&start)?..].split_whitespace().next()?;
    Some((code.to_string(), url.to_string()))
}

impl SignIn {
    /// The code to type, and the page to open for it. `None`: the CLI has opened a page that needs none.
    pub fn page(&self) -> Option<(&str, &str)> {
        self.page.as_ref().map(|(code, url)| (code.as_str(), url.as_str()))
    }

    fn output(&self) -> String {
        self.said.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// How the CLI ended; `None` while it runs.
    fn ended(&mut self) -> Option<Result<(), String>> {
        let status = match self.child.as_mut()?.try_wait() {
            Ok(None) => return None,
            Ok(Some(status)) => status,
            Err(e) => return Some(Err(e.to_string())),
        };
        self.child = None;
        if status.success() {
            return Some(Ok(()));
        }
        std::thread::sleep(Duration::from_millis(100)); // its last words are still being read
        let said = self.output();
        let why = said.lines().map(str::trim).rfind(|l| !l.is_empty() && *l != "ERROR" && !l.contains("Update available"));
        Some(Err(why.map(str::to_string).unwrap_or_else(|| format!("{} could not sign in.", self.forge.cli()))))
    }

    /// *blocking* (until the user is done in the browser, or `cancel` is set).
    pub fn finish(mut self, cancel: &AtomicBool) -> Result<(), String> {
        let ends = Instant::now() + BROWSER_WAIT;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err("Cancelled.".into());
            }
            if let Some(result) = self.ended() {
                return result;
            }
            if Instant::now() >= ends {
                return Err("You were not done in the browser within 15 minutes. Try again.".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// *blocking* (runs the CLI, or git). Signs `user` out: the terminal's login too, as it is the same one.
pub fn sign_out(forge: Forge, host: &str, user: &str) -> Result<(), String> {
    if forge == Forge::Bitbucket {
        return bitbucket::sign_out();
    }
    let host = clean_host(forge, host);
    let cli = env::find(forge.cli()).ok_or_else(|| format!("{} is not installed.", forge.cli()))?;
    let (ok, out, err) = match forge {
        Forge::GitHub => run_cli(&cli, &["auth", "logout", "--hostname", &host, "--user", user], None),
        _ => run_cli(&cli, &["auth", "logout", "--hostname", &host], None),
    };
    if ok {
        Ok(())
    } else {
        Err(format!("Could not sign out: {}", first_line(if err.trim().is_empty() { &out } else { &err })))
    }
}

// ----- git's own logins ------------------------------------------------------------------------------

/// A login git's credential helper keeps.
pub(super) struct Credential {
    pub user: String,
    pub secret: String,
}

/// *blocking*. Runs `git credential <action>` for `https://host`; what it says when it worked.
/// Never prompts: no terminal, no askpass program, no Git Credential Manager window.
pub(super) fn git_credential(action: &str, host: &str, login: Option<&Credential>) -> Option<String> {
    let mut cmd = env::command(git::git_program());
    cmd.args(["-c", "core.askPass=", "credential", action])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .env_remove("GIT_ASKPASS")
        .env_remove("SSH_ASKPASS");
    let mut input = format!("protocol=https\nhost={host}\n");
    if let Some(login) = login {
        input.push_str(&format!("username={}\npassword={}\n", login.user, login.secret));
    }
    let done = crate::proc::run(cmd, Some((input + "\n").into_bytes()), CREDENTIAL_TIMEOUT).ok()?;
    done.ok().then(|| done.out())
}

/// *blocking*. The login git has for `host`.
pub(super) fn credential(host: &str) -> Option<Credential> {
    parse_credential(&git_credential("fill", host, None)?)
}

fn parse_credential(out: &str) -> Option<Credential> {
    let field = |key: &str| out.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).unwrap_or("").to_string();
    let secret = field("password");
    (!secret.is_empty()).then(|| Credential { user: field("username"), secret })
}

/// `host[:port]` of an `https://` URL.
fn https_authority(url: &str) -> Option<&str> {
    let rest = url.trim().strip_prefix("https://")?;
    let authority = rest.split('/').next()?;
    Some(authority.rsplit('@').next().unwrap_or(authority)).filter(|a| !a.is_empty())
}

/// *blocking* for a command that talks to an HTTPS remote. The environment that makes `gh` or `glab`
/// git's credential helper there, when git has no login for the host itself: the app's sign-in is
/// then enough to clone, fetch and push. Only for this one command; the user's git config is not touched.
pub(crate) fn git_env(dir: &Path, args: &[&str]) -> Vec<(String, String)> {
    let command = args.iter().enumerate().find(|(ix, a)| !a.starts_with('-') && (*ix == 0 || args[ix - 1] != "-c")).map(|(_, a)| *a);
    // the tests must not ask the credential helper of whoever runs them
    if cfg!(test) || !matches!(command, Some("fetch" | "push" | "pull" | "clone" | "ls-remote")) {
        return Vec::new();
    }
    let mut urls: Vec<String> = args.iter().filter(|a| a.contains("://")).map(|a| a.to_string()).collect();
    if urls.is_empty() {
        let remotes = git::run(dir, &["config", "--get-regexp", r"^remote\..*\.(push)?url$"]);
        urls = remotes.stdout.lines().filter_map(|l| l.split_once(' ')).map(|(_, url)| url.to_string()).collect();
    }
    let mut hosts: Vec<&str> = urls.iter().filter_map(|url| https_authority(url)).collect();
    hosts.sort();
    hosts.dedup();
    let helpers: Vec<(String, String)> = hosts
        .into_iter()
        .filter_map(|host| {
            let name = host_of(&format!("https://{host}")).to_lowercase();
            let forge = [(Forge::GitHub, "github"), (Forge::GitLab, "gitlab")].into_iter().find(|(_, word)| name.contains(word))?.0;
            let cli = env::find(forge.cli())?;
            credential(host).is_none().then(|| (host.to_string(), cli.to_string_lossy().into_owned()))
        })
        .collect();
    let first = std::env::var("GIT_CONFIG_COUNT").ok().and_then(|n| n.parse().ok()).unwrap_or(0);
    helper_env(&helpers, first)
}

/// `helpers`: hosts with the CLI for each. `first`: how many settings the environment has already.
fn helper_env(helpers: &[(String, String)], first: usize) -> Vec<(String, String)> {
    let mut env = Vec::new();
    let mut count = first;
    for (host, cli) in helpers {
        // The empty one drops the user's own helpers for this command: they have no login, and git
        // would give them the CLI's to keep, which then stays behind when the account changes.
        for value in [String::new(), format!("!'{}' auth git-credential", cli.replace('\'', "'\\''"))] {
            env.push((format!("GIT_CONFIG_KEY_{count}"), format!("credential.https://{host}.helper")));
            env.push((format!("GIT_CONFIG_VALUE_{count}"), value));
            count += 1;
        }
    }
    if !env.is_empty() {
        env.push(("GIT_CONFIG_COUNT".into(), count.to_string()));
    }
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in for a CLI.
    fn cli(dir: &Path, script: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let file = dir.join("it's a cli");
        std::fs::write(&file, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        file
    }

    const ASKS: &str = "echo '! One-time code (1639-34EF) copied to clipboard' >&2; echo 'Open this URL to continue in your web browser: https://github.com/login/device' >&2";

    #[test]
    fn the_code_is_read_and_the_cli_waited_for() {
        let tmp = tempfile::tempdir().unwrap();
        let sign_in = start_cli(Forge::GitHub, "github.com", &cli(tmp.path(), &format!("{ASKS}; sleep 0.3")), &[]).unwrap();
        assert_eq!(sign_in.page(), Some(("1639-34EF", "https://github.com/login/device")));
        assert_eq!(sign_in.finish(&AtomicBool::new(false)), Ok(()));
        // older versions of gh
        let old = "! First copy your one-time code: AB12-CD34\nOpen this URL to continue in your web browser: https://ghe.acme.nl/login/device\n";
        assert_eq!(parse_page(old, "ghe.acme.nl").unwrap(), ("AB12-CD34".to_string(), "https://ghe.acme.nl/login/device".to_string()));
        assert!(parse_page(old, "github.com").is_none());
        assert!(parse_page(&old[..old.len() - 4], "ghe.acme.nl").is_none());
    }

    #[test]
    fn a_failed_login_says_why() {
        let tmp = tempfile::tempdir().unwrap();
        let program = cli(tmp.path(), "echo 'error connecting to github.com' >&2; exit 1");
        assert_eq!(start_cli(Forge::GitHub, "github.com", &program, &[]).err().unwrap(), "error connecting to github.com");
        let program = cli(tmp.path(), "printf -- '- Signing into gitlab.com\\n\\n   ERROR  \\n\\n  Access was denied.   \\n\\n'; exit 1");
        let sign_in = start_cli(Forge::GitLab, "gitlab.com", &program, &[]).unwrap();
        assert_eq!(sign_in.page(), None);
        assert_eq!(sign_in.finish(&AtomicBool::new(false)).unwrap_err(), "Access was denied.");
    }

    #[test]
    fn cancelling_stops_the_cli() {
        let tmp = tempfile::tempdir().unwrap();
        let sign_in = start_cli(Forge::GitHub, "github.com", &cli(tmp.path(), &format!("{ASKS}; exec sleep 60")), &[]).unwrap();
        let pid = sign_in.child.as_ref().unwrap().id() as i32;
        assert!(sign_in.finish(&AtomicBool::new(true)).is_err());
        // SAFETY: signal 0 only asks whether the process is there
        assert_ne!(unsafe { libc::kill(pid, 0) }, 0);
    }

    #[test]
    fn only_a_self_hosted_gitlab_needs_the_terminal() {
        assert!(can_sign_in(Forge::GitHub, "ghe.acme.nl") && can_sign_in(Forge::GitLab, "") && can_sign_in(Forge::Bitbucket, ""));
        assert!(!can_sign_in(Forge::GitLab, "git.acme.nl"));
    }

    #[test]
    fn credentials_are_read() {
        let c = parse_credential("protocol=https\nhost=bitbucket.org\nusername=x-bitbucket-api-token-auth\npassword=ATBB=x\n").unwrap();
        assert_eq!(c.user, "x-bitbucket-api-token-auth");
        assert_eq!(c.secret, "ATBB=x");
        assert!(parse_credential("protocol=https\nhost=bitbucket.org\n").is_none());
    }

    #[test]
    fn git_asks_the_cli_for_its_login() {
        assert_eq!(https_authority("https://me@git.acme.nl:8443/a/b.git"), Some("git.acme.nl:8443"));
        assert_eq!(https_authority("git@github.com:a/b.git"), None);
        let tmp = tempfile::tempdir().unwrap();
        let program = cli(tmp.path(), r#"[ "$*" = "auth git-credential get" ] && printf 'username=me\npassword=tok\n'"#);
        let env = helper_env(&[("github.com".into(), program.to_string_lossy().into_owned())], 0);
        let mut cmd = env::command(git::git_program());
        cmd.args(["credential", "fill"]).current_dir(tmp.path()).envs(env).env("GIT_TERMINAL_PROMPT", "0").env("GIT_CONFIG_GLOBAL", "/dev/null");
        let done = crate::proc::run(cmd, Some(b"protocol=https\nhost=github.com\n\n".to_vec()), CREDENTIAL_TIMEOUT).unwrap();
        assert!(done.out().contains("username=me\npassword=tok\n"), "{} {}", done.out(), done.err());
    }
}
