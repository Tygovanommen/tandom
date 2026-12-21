//! Cloning from a code host: listing the user's repos on GitHub, GitLab and Bitbucket, and
//! testing a URL before cloning it (PhpStorm's "Get from Version Control").
//!
//! The account is the one of the host's own CLI, `gh` for GitHub and `glab` for GitLab: they
//! keep their token in the keychain and work for GitHub Enterprise and self-hosted GitLab, so
//! this app stores no tokens. Bitbucket has no such CLI: there it is the login git's credential
//! helper keeps for bitbucket.org (see [`bitbucket`]). Without the CLI, or when it is not logged
//! in, the user gets the command to run, and can always paste a URL instead.

use std::io::Read;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use wait_timeout::ChildExt;

use crate::{env, git};

pub mod bitbucket;

const CLI_TIMEOUT: Duration = Duration::from_secs(60);
const TEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Forge {
    GitHub,
    GitLab,
    /// Bitbucket Cloud only (bitbucket.org).
    Bitbucket,
}

impl Forge {
    pub fn label(self) -> &'static str {
        match self {
            Forge::GitHub => "GitHub",
            Forge::GitLab => "GitLab",
            Forge::Bitbucket => "Bitbucket",
        }
    }

    /// The public host, used when the user leaves the host empty.
    pub fn default_host(self) -> &'static str {
        match self {
            Forge::GitHub => "github.com",
            Forge::GitLab => "gitlab.com",
            Forge::Bitbucket => bitbucket::HOST,
        }
    }

    /// The CLI that holds the account: git's credential helper for Bitbucket.
    pub fn cli(self) -> &'static str {
        match self {
            Forge::GitHub => "gh",
            Forge::GitLab => "glab",
            Forge::Bitbucket => "git",
        }
    }

    /// How to install the CLI (on macOS; the README of the CLI on other systems).
    pub fn install_hint(self) -> &'static str {
        match self {
            Forge::GitHub => "brew install gh",
            Forge::GitLab => "brew install glab",
            Forge::Bitbucket => "xcode-select --install",
        }
    }

    /// Whether the host can be another than [`Forge::default_host`] (Enterprise, self-hosted).
    pub fn has_host_field(self) -> bool {
        self != Forge::Bitbucket
    }

    /// The command that logs in to `host`, for a terminal.
    pub fn login_command(self, host: &str) -> String {
        if self == Forge::Bitbucket {
            return bitbucket::LOGIN_COMMAND.to_string();
        }
        let host = clean_host(self, host);
        format!("{} auth login --hostname {}", self.cli(), shell_word(&host))
    }
}

/// How a host's repos are cloned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Ssh,
    Https,
}

/// The account of a host's CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Account {
    /// The CLI is not installed (not on the login shell's PATH).
    NoCli,
    /// Installed, but not logged in to this host (or the active account's token is bad). The
    /// text is the CLI's own explanation; `others` as in `LoggedIn`, to switch to one of them.
    LoggedOut { why: String, others: Vec<String> },
    LoggedIn {
        user: String,
        /// The protocol the user chose in the CLI (`git_protocol`); SSH when unset.
        protocol: Protocol,
        /// The CLI's other accounts on this host, which [`switch_account`] can make the active
        /// one (`gh` keeps several per host; `glab` one, so this is empty for GitLab).
        others: Vec<String>,
    },
}

/// A repo the account can clone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRepo {
    /// `owner/name`, or `group/subgroup/name` on GitLab.
    pub full_name: String,
    pub description: String,
    pub private: bool,
    pub ssh_url: String,
    pub https_url: String,
}

impl RemoteRepo {
    pub fn url(&self, protocol: Protocol) -> &str {
        match protocol {
            Protocol::Ssh => &self.ssh_url,
            Protocol::Https => &self.https_url,
        }
    }
}

/// What a test of a URL found: it can be read, and which branch a clone checks out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteInfo {
    /// `None` for an empty repository.
    pub default_branch: Option<String>,
}

/// The host as typed, without a scheme or slashes; the public host when empty.
pub fn clean_host(forge: Forge, host: &str) -> String {
    let host = host.trim();
    let host = host.strip_prefix("https://").or_else(|| host.strip_prefix("http://")).unwrap_or(host);
    let host = host.trim_matches('/');
    if host.is_empty() {
        forge.default_host().to_string()
    } else {
        host.to_string()
    }
}

/// *blocking* (runs the CLI, a second or two). Who is logged in to `host`.
pub fn account(forge: Forge, host: &str) -> Account {
    if forge == Forge::Bitbucket {
        return bitbucket::account();
    }
    let Some(cli) = env::find(forge.cli()) else {
        return Account::NoCli;
    };
    let host = clean_host(forge, host);
    let (ok, out, err) = match forge {
        Forge::GitHub => run_cli(&cli, &["api", "--hostname", &host, "user"], None),
        Forge::GitLab | Forge::Bitbucket => run_cli(&cli, &["api", "user"], Some(&host)),
    };
    let others = || match forge {
        Forge::GitHub => {
            let (ok, out, _) = run_cli(&cli, &["auth", "status", "--json", "hosts", "--hostname", &host], None);
            if ok { other_github_accounts(&out, &host) } else { Vec::new() }
        }
        Forge::GitLab | Forge::Bitbucket => Vec::new(),
    };
    if !ok {
        let why = first_line(if err.trim().is_empty() { &out } else { &err });
        let why = if why.is_empty() { format!("Not logged in to {host}") } else { why };
        return Account::LoggedOut { why, others: others() };
    }
    let user = serde_json::from_str::<Value>(&out)
        .ok()
        .and_then(|v| v.get(if forge == Forge::GitHub { "login" } else { "username" })?.as_str().map(str::to_string))
        .unwrap_or_default();
    let protocol = match forge {
        Forge::GitHub => run_cli(&cli, &["config", "get", "git_protocol", "--host", &host], None),
        Forge::GitLab | Forge::Bitbucket => run_cli(&cli, &["config", "get", "git_protocol", "--host", &host], Some(&host)),
    };
    let protocol = if protocol.0 && protocol.1.trim() == "https" { Protocol::Https } else { Protocol::Ssh };
    Account::LoggedIn { user, protocol, others: others() }
}

/// The logins in `gh auth status --json hosts` for `host`, except the active one.
fn other_github_accounts(out: &str, host: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<Value>(out) else {
        return Vec::new();
    };
    let Some(accounts) = value.get("hosts").and_then(|hosts| hosts.get(host)).and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut others: Vec<String> = accounts
        .iter()
        .filter(|a| a.get("active").and_then(Value::as_bool) != Some(true))
        .filter_map(|a| a.get("login")?.as_str())
        .filter(|login| !login.is_empty())
        .map(str::to_string)
        .collect();
    others.sort_by_key(|login| login.to_lowercase());
    others.dedup();
    others
}

/// *blocking* (runs the CLI, under a second). Makes `user` the CLI's active account on `host`:
/// what every later `gh` call (listing repos, pull requests, `git push` over HTTPS through gh's
/// credential helper) uses, in Tandom and in the terminal alike.
pub fn switch_account(forge: Forge, host: &str, user: &str) -> Result<(), String> {
    if forge != Forge::GitHub {
        return Err(format!("{} keeps one account per host; log in again to change it.", forge.cli()));
    }
    let cli = env::find(forge.cli()).ok_or_else(|| format!("{} is not installed ({})", forge.cli(), forge.install_hint()))?;
    let host = clean_host(forge, host);
    let (ok, out, err) = run_cli(&cli, &["auth", "switch", "--hostname", &host, "--user", user], None);
    if ok {
        Ok(())
    } else {
        let why = first_line(if err.trim().is_empty() { &out } else { &err });
        Err(format!("Could not switch to {user} on {host}: {why}"))
    }
}

/// *blocking* (one request per 100 repos). The repos the account can clone: its own, its
/// organisations' and groups', and those it collaborates on; the most recently pushed first.
pub fn list_repos(forge: Forge, host: &str) -> Result<Vec<RemoteRepo>, String> {
    if forge == Forge::Bitbucket {
        return bitbucket::list_repos();
    }
    let cli = env::find(forge.cli()).ok_or_else(|| format!("{} is not installed ({})", forge.cli(), forge.install_hint()))?;
    let host = clean_host(forge, host);
    let (ok, out, err) = match forge {
        Forge::GitHub => run_cli(
            &cli,
            &["api", "--hostname", &host, "--paginate", "user/repos?per_page=100&sort=pushed&affiliation=owner,collaborator,organization_member"],
            None,
        ),
        Forge::GitLab | Forge::Bitbucket => run_cli(
            &cli,
            &["api", "--paginate", "projects?membership=true&per_page=100&order_by=last_activity_at&archived=false"],
            Some(&host),
        ),
    };
    if !ok {
        let why = first_line(if err.trim().is_empty() { &out } else { &err });
        return Err(format!("Could not list the repositories on {host}: {why}"));
    }
    parse_repos(forge, &out)
}

/// The repos in the CLI's output: one JSON array per page, one after the other.
fn parse_repos(forge: Forge, out: &str) -> Result<Vec<RemoteRepo>, String> {
    let mut repos = Vec::new();
    for page in serde_json::Deserializer::from_str(out).into_iter::<Value>() {
        let page = page.map_err(|e| format!("Unexpected answer from {}: {e}", forge.cli()))?;
        let Some(items) = page.as_array() else {
            continue;
        };
        for item in items {
            let text = |key: &str| item.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
            let repo = match forge {
                Forge::GitHub => RemoteRepo {
                    full_name: text("full_name"),
                    description: text("description"),
                    private: item.get("private").and_then(Value::as_bool).unwrap_or(false),
                    ssh_url: text("ssh_url"),
                    https_url: text("clone_url"),
                },
                Forge::GitLab | Forge::Bitbucket => RemoteRepo {
                    full_name: text("path_with_namespace"),
                    description: text("description"),
                    private: item.get("visibility").and_then(Value::as_str).is_some_and(|v| v != "public"),
                    ssh_url: text("ssh_url_to_repo"),
                    https_url: text("http_url_to_repo"),
                },
            };
            if !repo.full_name.is_empty() && !(repo.ssh_url.is_empty() && repo.https_url.is_empty()) && !repos.contains(&repo) {
                repos.push(repo);
            }
        }
    }
    Ok(repos)
}

/// *instant*. The repos whose name or description has every word of `query`, best first:
/// those whose own name (after the last `/`) starts with the query, then the rest in order.
pub fn filter_repos<'a>(repos: &'a [RemoteRepo], query: &str) -> Vec<&'a RemoteRepo> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return repos.iter().collect();
    }
    let words: Vec<&str> = query.split_whitespace().collect();
    let mut hits: Vec<(bool, &RemoteRepo)> = repos
        .iter()
        .filter(|r| {
            let hay = format!("{} {}", r.full_name, r.description).to_lowercase();
            words.iter().all(|w| hay.contains(w))
        })
        .map(|r| {
            let own = r.full_name.rsplit('/').next().unwrap_or("").to_lowercase();
            (!own.starts_with(&query), r)
        })
        .collect();
    hits.sort_by_key(|(later, _)| *later); // stable: keeps the host's order within each group
    hits.into_iter().map(|(_, r)| r).collect()
}

/// *blocking* (up to 30 s). Checks that `url` can be cloned (`git ls-remote`), with the same
/// ssh settings as the clone. The error says what to do for the usual problems.
pub fn test_url(url: &str) -> Result<RemoteInfo, String> {
    let url = url.trim();
    if url.is_empty() || url.starts_with('-') || url.contains(['\n', '\r']) {
        return Err(format!("Invalid URL: {url}"));
    }
    let dir = dirs::home_dir().unwrap_or_else(std::env::temp_dir);
    let result = git::run_remote(&dir, TEST_TIMEOUT, &["ls-remote", "--symref", "--", url, "HEAD"]);
    if !result.ok() {
        if result.code.is_none() {
            return Err(format!("No answer from {} within {} seconds", host_of(url), TEST_TIMEOUT.as_secs()));
        }
        return Err(explain_remote_error(url, &result.message()));
    }
    let default_branch = result
        .stdout
        .lines()
        .find_map(|l| l.strip_prefix("ref: refs/heads/")?.split_whitespace().next().map(str::to_string));
    Ok(RemoteInfo { default_branch })
}

/// The git error for a remote, with what to do about it when the cause is a common one.
pub fn explain_remote_error(url: &str, message: &str) -> String {
    let host = host_of(url);
    let lower = message.to_lowercase();
    let first = message.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with("Cloning into")).unwrap_or("");
    if lower.contains("permission denied (publickey") {
        format!("{host} did not accept your SSH key. Add your public key (~/.ssh/*.pub) to your account there, load it with ssh-add, or clone over HTTPS.")
    } else if lower.contains("host key verification failed") || lower.contains("remote host identification has changed") {
        format!("The SSH host key of {host} is not the one in ~/.ssh/known_hosts. Check it with your admin, then fix the entry (ssh-keygen -R {host}).")
    } else if lower.contains("could not resolve hostname") || lower.contains("could not resolve host") {
        format!("Can't find host {host}. Check the URL and your network or VPN.")
    } else if lower.contains("could not read username") || lower.contains("authentication failed") {
        format!("{host} wants a login for HTTPS. Clone over SSH, or log in with the host's CLI (gh auth login, glab auth login) or a credential helper (a Bitbucket API token).")
    } else if lower.contains("repository not found") || lower.contains("does not appear to be a git repository") || lower.contains("error: 404") {
        format!("No repository at {url}, or your account can't see it. {first}")
    } else if lower.contains("connection refused") || lower.contains("connection timed out") || lower.contains("operation timed out") {
        format!("{host} did not accept the connection. Check the port and your VPN. {first}")
    } else if first.is_empty() {
        "git could not reach the repository".to_string()
    } else {
        first.to_string()
    }
}

/// A failed clone's message (`<repo>: git clone failed: <git's words>`) with git's words
/// explained like [`explain_remote_error`]; other messages as they are.
pub fn explain_clone_error(url: &str, message: &str) -> String {
    match message.split_once("git clone failed: ") {
        Some((_, why)) => {
            let explained = explain_remote_error(url, why);
            // the rest of the message says what was undone, if anything
            if explained == why.trim() { message.to_string() } else { explained }
        }
        None => message.to_string(),
    }
}

/// The host in a git URL (`git@host:path`, `ssh://user@host:22/path`, `https://host/path`).
pub fn host_of(url: &str) -> String {
    let url = url.trim();
    let rest = match url.find("://") {
        Some(i) => &url[i + 3..],
        None => url,
    };
    let rest = rest.split('/').next().unwrap_or(rest);
    let rest = rest.rsplit('@').next().unwrap_or(rest);
    let host = if rest.starts_with('[') { rest.split(']').next().map(|h| &h[1..]).unwrap_or(rest) } else { rest.split(':').next().unwrap_or(rest) };
    if host.is_empty() {
        url.to_string()
    } else {
        host.to_string()
    }
}

/// Runs a CLI with `GITLAB_HOST` when given; (success, stdout, stderr).
pub(crate) fn run_cli(cli: &Path, args: &[&str], gitlab_host: Option<&str>) -> (bool, String, String) {
    let mut cmd = env::command(cli);
    cmd.args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GLAB_NO_PROMPT", "1")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(host) = gitlab_host {
        cmd.env("GITLAB_HOST", host);
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => return (false, String::new(), format!("could not run {}: {e}", cli.display())),
    };
    let mut so = child.stdout.take().unwrap();
    let mut se = child.stderr.take().unwrap();
    let t_out = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = so.read_to_end(&mut b);
        String::from_utf8_lossy(&b).into_owned()
    });
    let t_err = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.read_to_end(&mut b);
        String::from_utf8_lossy(&b).into_owned()
    });
    let ok = match child.wait_timeout(CLI_TIMEOUT) {
        Ok(Some(status)) => status.success(),
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            false
        }
    };
    (ok, t_out.join().unwrap_or_default(), t_err.join().unwrap_or_default())
}

pub(crate) fn first_line(text: &str) -> String {
    text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").to_string()
}

/// `text` as one word for a POSIX shell.
fn shell_word(text: &str) -> String {
    if !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':')) {
        text.to_string()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_of_urls() {
        assert_eq!(host_of("git@github.com:org/repo.git"), "github.com");
        assert_eq!(host_of("ssh://git@git.example.com:2222/team/app.git"), "git.example.com");
        assert_eq!(host_of("https://gitlab.com/group/sub/app.git"), "gitlab.com");
        assert_eq!(host_of("deploy@10.0.0.5:/srv/git/app.git"), "10.0.0.5");
        assert_eq!(host_of("ssh://git@[::1]:22/x.git"), "::1");
    }

    #[test]
    fn hosts_are_cleaned() {
        assert_eq!(clean_host(Forge::GitLab, ""), "gitlab.com");
        assert_eq!(clean_host(Forge::GitLab, " https://git.acme.nl/ "), "git.acme.nl");
        assert_eq!(Forge::GitHub.login_command(""), "gh auth login --hostname github.com");
        assert_eq!(Forge::GitLab.login_command("a b"), "glab auth login --hostname 'a b'");
    }

    #[test]
    fn other_github_accounts_are_read() {
        let out = r#"{"hosts":{"github.com":[{"state":"success","active":true,"host":"github.com","login":"me"},{"state":"error","active":false,"host":"github.com","login":"Work"},{"state":"success","active":false,"host":"github.com","login":"alt"}],"ghe.acme.nl":[{"login":"other"}]}}"#;
        assert_eq!(other_github_accounts(out, "github.com"), vec!["alt".to_string(), "Work".to_string()]);
        assert_eq!(other_github_accounts(out, "ghe.acme.nl"), vec!["other".to_string()]);
        assert!(other_github_accounts(out, "nope.example").is_empty());
        assert!(other_github_accounts("not json", "github.com").is_empty());
    }

    #[test]
    fn github_pages_are_read() {
        let out = r#"[{"full_name":"acme/api","description":null,"private":true,"ssh_url":"git@github.com:acme/api.git","clone_url":"https://github.com/acme/api.git"}][{"full_name":"me/site","description":"My site","private":false,"ssh_url":"git@github.com:me/site.git","clone_url":"https://github.com/me/site.git"}]"#;
        let repos = parse_repos(Forge::GitHub, out).unwrap();
        assert_eq!(repos.len(), 2);
        assert_eq!(repos[0].full_name, "acme/api");
        assert!(repos[0].private);
        assert_eq!(repos[1].url(Protocol::Https), "https://github.com/me/site.git");
        assert_eq!(repos[1].description, "My site");
    }

    #[test]
    fn gitlab_pages_are_read() {
        let out = r#"[{"path_with_namespace":"shop/backend","description":"","ssh_url_to_repo":"git@gitlab.com:shop/backend.git","http_url_to_repo":"https://gitlab.com/shop/backend.git"}]"#;
        let repos = parse_repos(Forge::GitLab, out).unwrap();
        assert_eq!(repos[0].url(Protocol::Ssh), "git@gitlab.com:shop/backend.git");
    }

    #[test]
    fn filtering_puts_name_matches_first() {
        let repo = |name: &str, description: &str| RemoteRepo {
            full_name: name.into(),
            description: description.into(),
            private: false,
            ssh_url: format!("git@h:{name}.git"),
            https_url: String::new(),
        };
        let repos = vec![repo("acme/website", "the api docs"), repo("acme/api", ""), repo("other/tool", "")];
        let hits: Vec<&str> = filter_repos(&repos, "api").iter().map(|r| r.full_name.as_str()).collect();
        assert_eq!(hits, ["acme/api", "acme/website"]);
        assert_eq!(filter_repos(&repos, "acme web").len(), 1);
        assert_eq!(filter_repos(&repos, "").len(), 3);
    }

    #[test]
    fn remote_errors_are_explained() {
        let e = explain_remote_error("git@git.acme.nl:x/y.git", "git@git.acme.nl: Permission denied (publickey).\nfatal: Could not read from remote repository.");
        assert!(e.starts_with("git.acme.nl did not accept your SSH key"), "{e}");
        let e = explain_remote_error("ssh://git@nope.invalid/x.git", "ssh: Could not resolve hostname nope.invalid: nodename nor servname provided");
        assert!(e.contains("Can't find host nope.invalid"), "{e}");
    }

    #[test]
    fn a_local_bare_repo_tests_fine() {
        let tmp = tempfile::tempdir().unwrap();
        let bare = tmp.path().join("r.git");
        assert!(git::run(tmp.path(), &["init", "-q", "--bare", "-b", "trunk", &bare.to_string_lossy()]).ok());
        let info = test_url(&bare.to_string_lossy()).unwrap();
        // empty: HEAD points at an unborn branch, ls-remote lists nothing
        assert_eq!(info.default_branch, None);
        assert!(test_url(&tmp.path().join("missing.git").to_string_lossy()).is_err());
    }
}
