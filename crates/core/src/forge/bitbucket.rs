//! Bitbucket Cloud (bitbucket.org): its REST API with the login git already has for the host.
//!
//! Bitbucket has no CLI like `gh` or `glab` to borrow an account from, so the account is the one
//! git's credential helper (the macOS Keychain, Git Credential Manager, …) keeps for
//! `https://bitbucket.org`: `git credential fill` hands it over, and this app stores nothing. That
//! is a Bitbucket API token (git user `x-bitbucket-api-token-auth`, or the Bitbucket username),
//! sent as `Authorization: Bearer`; an old app password only works as Basic auth with the
//! username, so that is tried when Bearer is refused. [`LOGIN_COMMAND`] stores a token for git.
//!
//! Requests go through `curl` with the token in a config read from stdin, never on the command
//! line where `ps` would show it. All functions block (network).

use std::io::{Read, Write};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{json, Value};
use wait_timeout::ChildExt;

use crate::forge::{first_line, Account, Protocol, RemoteRepo};
use crate::{env, git};

/// The only host: self-hosted Bitbucket Data Center has another API.
pub const HOST: &str = "bitbucket.org";
const API: &str = "https://api.bitbucket.org/2.0";
const TIMEOUT: Duration = Duration::from_secs(30);
const CREDENTIAL_TIMEOUT: Duration = Duration::from_secs(15);
/// At most this many pages of 100 repos.
const MAX_PAGES: usize = 30;

/// Where the user makes an API token (scopes: account, repositories and pull requests).
pub const TOKEN_PAGE: &str = "https://id.atlassian.com/manage-profile/security/api-tokens";

/// A terminal command that asks for an API token and hands it to git's credential helper for
/// `https://bitbucket.org`, so `git push` over HTTPS and this app both use it.
pub const LOGIN_COMMAND: &str = "printf 'Bitbucket API token: ' && read -rs t && echo && printf 'protocol=https\\nhost=bitbucket.org\\nusername=x-bitbucket-api-token-auth\\npassword=%s\\n\\n' \"$t\" | git credential approve && echo 'Saved for git. Refresh in Tandom.'";

/// The login git has for bitbucket.org.
struct Credential {
    user: String,
    secret: String,
}

/// *blocking* (git's credential helper). `None` when git has no login for the host. Never
/// prompts: no terminal, no askpass program, no Git Credential Manager window.
fn credential() -> Option<Credential> {
    let mut cmd = env::command(git::git_program());
    cmd.args(["-c", "core.askPass=", "credential", "fill"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .env_remove("GIT_ASKPASS")
        .env_remove("SSH_ASKPASS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(format!("protocol=https\nhost={HOST}\n\n").as_bytes());
    }
    let mut so = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = so.read_to_end(&mut b);
        String::from_utf8_lossy(&b).into_owned()
    });
    let ok = match child.wait_timeout(CREDENTIAL_TIMEOUT) {
        Ok(Some(status)) => status.success(),
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            false
        }
    };
    let out = reader.join().unwrap_or_default();
    if !ok {
        return None;
    }
    parse_credential(&out)
}

fn parse_credential(out: &str) -> Option<Credential> {
    let field = |key: &str| out.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).unwrap_or("").to_string();
    let secret = field("password");
    (!secret.is_empty()).then(|| Credential { user: field("username"), secret })
}

/// An answer of the API: its HTTP status and body.
struct Answer {
    status: u16,
    body: String,
}

impl Answer {
    fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    fn json(&self) -> Result<Value, String> {
        serde_json::from_str(&self.body).map_err(|e| format!("Unexpected answer from Bitbucket: {e}"))
    }

    /// Bitbucket's own words for a failed request.
    fn error(&self) -> String {
        let detail = serde_json::from_str::<Value>(&self.body).ok().and_then(|v| {
            let error = v.get("error")?;
            let message = error.get("message").and_then(Value::as_str).unwrap_or_default().to_string();
            // {"error": {"message": "…", "fields": {"source": ["…"]}}}
            let fields: Vec<String> = error
                .get("fields")
                .and_then(Value::as_object)
                .map(|f| f.values().filter_map(|v| v.as_array()).flatten().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            let all = [vec![message], fields].concat().into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(": ");
            (!all.is_empty()).then_some(all)
        });
        match (self.status, detail) {
            (401, _) => format!("Bitbucket did not accept the login git has for {HOST}: store a new API token (Clone repository → Bitbucket)."),
            (403, Some(d)) => format!("Bitbucket refused: {d} (does the API token have the scope for this?)"),
            (403, None) => "Bitbucket refused: the API token lacks a scope for this.".into(),
            (0, _) => first_line(&self.body),
            (_, Some(d)) => d,
            (status, None) => format!("Bitbucket answered HTTP {status}."),
        }
    }
}

/// A logged-in client for the API.
struct Client {
    credential: Credential,
    curl: std::path::PathBuf,
}

fn no_login() -> String {
    format!("git has no login for https://{HOST}. Store a Bitbucket API token for git (Clone repository → Bitbucket shows how).")
}

/// *blocking* (git's credential helper). Whether git has a login for bitbucket.org, said as an
/// error when not.
pub fn check_login() -> Result<(), String> {
    credential().map(|_| ()).ok_or_else(no_login)
}

impl Client {
    fn new() -> Result<Client, String> {
        let curl = env::find("curl").ok_or("curl is not installed.")?;
        let credential = credential().ok_or_else(no_login)?;
        Ok(Client { credential, curl })
    }

    /// `path` below the API root (`/user`) or a full URL (the `next` page); `body` is sent as
    /// JSON with a POST.
    fn request(&self, path: &str, body: Option<&Value>) -> Answer {
        let url = if path.starts_with("https://") { path.to_string() } else { format!("{API}{path}") };
        let bearer = self.send(&url, body, &format!("Authorization: Bearer {}", self.credential.secret));
        let username = !self.credential.user.is_empty() && !self.credential.user.starts_with("x-");
        if bearer.status == 401 && username {
            // an app password: Basic auth with the Bitbucket username
            let basic = base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                format!("{}:{}", self.credential.user, self.credential.secret),
            );
            return self.send(&url, body, &format!("Authorization: Basic {basic}"));
        }
        bearer
    }

    fn send(&self, url: &str, body: Option<&Value>, authorization: &str) -> Answer {
        let mut config = String::new();
        let mut line = |key: &str, value: &str| config.push_str(&format!("{key} = \"{}\"\n", curl_quote(value)));
        line("url", url);
        line("header", authorization);
        line("header", "Accept: application/json");
        line("max-time", &TIMEOUT.as_secs().to_string());
        line("write-out", "\n%{http_code}");
        if let Some(body) = body {
            line("request", "POST");
            line("header", "Content-Type: application/json");
            line("data-binary", &body.to_string());
        }
        let mut cmd = env::command(&self.curl);
        cmd.args(["--silent", "--show-error", "--config", "-"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => return Answer { status: 0, body: format!("could not run curl: {e}") },
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(config.as_bytes());
        }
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
        let done = match child.wait_timeout(TIMEOUT + Duration::from_secs(5)) {
            Ok(Some(_)) => true,
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                false
            }
        };
        let out = t_out.join().unwrap_or_default();
        let err = t_err.join().unwrap_or_default();
        let (body, code) = out.rsplit_once('\n').unwrap_or(("", out.as_str()));
        match code.trim().parse::<u16>() {
            Ok(status) if done && status != 0 => Answer { status, body: body.to_string() },
            _ if !done => Answer { status: 0, body: format!("No answer from {HOST} within {} seconds", TIMEOUT.as_secs()) },
            _ => {
                let why = first_line(&err);
                Answer { status: 0, body: if why.is_empty() { format!("Could not reach {HOST}.") } else { format!("Could not reach {HOST}: {why}") } }
            }
        }
    }

    /// Every item of a paged list, following `next`.
    fn all_pages(&self, path: &str) -> Result<Vec<Value>, String> {
        let mut items = Vec::new();
        let mut next = Some(path.to_string());
        for _ in 0..MAX_PAGES {
            let Some(page) = next.take() else {
                break;
            };
            let answer = self.request(&page, None);
            if !answer.ok() {
                return Err(answer.error());
            }
            let json = answer.json()?;
            items.extend(json.get("values").and_then(Value::as_array).cloned().unwrap_or_default());
            next = json.get("next").and_then(Value::as_str).map(str::to_string);
        }
        Ok(items)
    }
}

/// A value inside a double-quoted string of a curl config file.
fn curl_quote(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "\\r").replace('\t', "\\t")
}

/// `text` for a URL path or query: everything but unreserved characters is percent-encoded.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// `workspace/repo` for the API path, each part encoded.
fn repo_path(path: &str) -> String {
    path.split('/').map(encode).collect::<Vec<_>>().join("/")
}

// ----- account and repos ---------------------------------------------------------------------------

/// *blocking*. Who git's login for bitbucket.org is. HTTPS is the protocol to clone with, since
/// that is the login known to work.
pub fn account() -> Account {
    let client = match Client::new() {
        Ok(client) => client,
        Err(_) if credential().is_none() => return Account::LoggedOut { why: format!("git has no login for https://{HOST} yet."), others: Vec::new() },
        Err(why) => return Account::LoggedOut { why, others: Vec::new() },
    };
    let answer = client.request("/user", None);
    let user = if answer.ok() {
        answer.json().ok().map(|v| user_name(&v)).unwrap_or_default()
    } else if answer.status == 403 {
        // a repository or workspace access token can not read a user, but may list repos
        client.credential.user.clone()
    } else {
        return Account::LoggedOut { why: answer.error(), others: Vec::new() };
    };
    Account::LoggedIn { user, protocol: Protocol::Https, others: Vec::new() }
}

fn user_name(user: &Value) -> String {
    ["username", "nickname", "display_name"]
        .iter()
        .find_map(|key| user.get(*key).and_then(Value::as_str).filter(|s| !s.is_empty()))
        .unwrap_or_default()
        .to_string()
}

/// *blocking* (one request per 100 repos). The repos the login is a member of, the most recently
/// updated first.
pub fn list_repos() -> Result<Vec<RemoteRepo>, String> {
    let client = Client::new()?;
    let items = client
        .all_pages("/repositories?role=member&pagelen=100&sort=-updated_on&fields=next,values.full_name,values.description,values.is_private,values.links.clone")
        .map_err(|e| format!("Could not list the repositories on {HOST}: {e}"))?;
    Ok(parse_repos(&items))
}

fn parse_repos(items: &[Value]) -> Vec<RemoteRepo> {
    let mut repos = Vec::new();
    for item in items {
        let text = |key: &str| item.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
        let clone = |name: &str| {
            item.pointer("/links/clone")
                .and_then(Value::as_array)
                .and_then(|links| links.iter().find(|l| l.get("name").and_then(Value::as_str) == Some(name)))
                .and_then(|l| l.get("href").and_then(Value::as_str))
                .unwrap_or_default()
                .to_string()
        };
        let repo = RemoteRepo {
            full_name: text("full_name"),
            description: text("description"),
            private: item.get("is_private").and_then(Value::as_bool).unwrap_or(false),
            ssh_url: clone("ssh"),
            https_url: without_user(&clone("https")),
        };
        if !repo.full_name.is_empty() && !(repo.ssh_url.is_empty() && repo.https_url.is_empty()) && !repos.contains(&repo) {
            repos.push(repo);
        }
    }
    repos
}

/// `https://me@bitbucket.org/a/b.git` without `me@`: Bitbucket puts the account's name in the
/// URL, and git would then only look for a login under that name.
fn without_user(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
            let host = authority.rsplit('@').next().unwrap_or(authority);
            format!("{scheme}://{host}/{path}")
        }
        None => url.to_string(),
    }
}

// ----- pull requests -------------------------------------------------------------------------------

use crate::pulls::{Checks, NewPull, PrState, PullRequest, Review};

const PR_FIELDS: &str = "values.id,values.title,values.state,values.draft,values.links.html,values.destination.branch.name,values.participants.state,values.participants.approved";

/// *blocking* (one or two requests). The pull requests of `branch` in repo `path`
/// (`workspace/repo`), newest first, the open one with its checks.
pub fn pulls_of(path: &str, branch: &str) -> Result<Vec<PullRequest>, String> {
    let client = Client::new()?;
    let query = encode(&format!("source.branch.name=\"{}\"", branch.replace('\\', "\\\\").replace('"', "\\\"")));
    let list = format!(
        "/repositories/{}/pullrequests?q={query}&state=OPEN&state=MERGED&state=DECLINED&state=SUPERSEDED&sort=-updated_on&pagelen=20&fields={PR_FIELDS}",
        repo_path(path)
    );
    let answer = client.request(&list, None);
    if !answer.ok() {
        return Err(answer.error());
    }
    let json = answer.json()?;
    let mut prs: Vec<PullRequest> = json.get("values").and_then(Value::as_array).map(|items| items.iter().map(parse_pull).collect()).unwrap_or_default();
    // the list has no build statuses; the open one's are asked for
    if let Some(pr) = prs.iter_mut().find(|pr| pr.is_open()) {
        let statuses = format!("/repositories/{}/pullrequests/{}/statuses?pagelen=100", repo_path(path), pr.number);
        let answer = client.request(&statuses, None);
        if let Some(json) = answer.ok().then(|| answer.json().ok()).flatten() {
            pr.checks = checks(&json);
        }
    }
    Ok(prs)
}

/// *blocking*. Opens a pull request of `new.branch` into `new.base` in repo `path`.
pub fn create_pull(path: &str, new: &NewPull) -> Result<PullRequest, String> {
    let client = Client::new()?;
    let body = json!({
        "title": new.title.trim(),
        "description": new.body,
        "source": { "branch": { "name": new.branch } },
        "destination": { "branch": { "name": new.base } },
        "draft": new.draft,
    });
    let answer = client.request(&format!("/repositories/{}/pullrequests", repo_path(path)), Some(&body));
    if !answer.ok() {
        return Err(answer.error());
    }
    Ok(parse_pull(&answer.json()?))
}

fn parse_pull(item: &Value) -> PullRequest {
    let draft = item.get("draft").and_then(Value::as_bool).unwrap_or(false);
    let state = match item.get("state").and_then(Value::as_str).unwrap_or_default() {
        "MERGED" => PrState::Merged,
        "DECLINED" | "SUPERSEDED" => PrState::Closed,
        _ if draft => PrState::Draft,
        _ => PrState::Open,
    };
    let participants = item.get("participants").and_then(Value::as_array).cloned().unwrap_or_default();
    let has = |state: &str| participants.iter().any(|p| p.get("state").and_then(Value::as_str) == Some(state));
    let review = if has("changes_requested") {
        Some(Review::ChangesRequested)
    } else if has("approved") || participants.iter().any(|p| p.get("approved").and_then(Value::as_bool) == Some(true)) {
        Some(Review::Approved)
    } else {
        None
    };
    PullRequest {
        forge: crate::forge::Forge::Bitbucket,
        number: item.get("id").and_then(Value::as_u64).unwrap_or(0),
        title: item.get("title").and_then(Value::as_str).unwrap_or_default().to_string(),
        url: item.pointer("/links/html/href").and_then(Value::as_str).unwrap_or_default().to_string(),
        base: item.pointer("/destination/branch/name").and_then(Value::as_str).unwrap_or_default().to_string(),
        state,
        checks: Checks::None,
        review,
    }
}

/// The build statuses of a pull request's last commit together: failing when one failed or was
/// stopped, else running when one is in progress, else passing.
fn checks(json: &Value) -> Checks {
    let Some(values) = json.get("values").and_then(Value::as_array).filter(|v| !v.is_empty()) else {
        return Checks::None;
    };
    let states: Vec<&str> = values.iter().filter_map(|v| v.get("state").and_then(Value::as_str)).collect();
    if states.iter().any(|s| matches!(*s, "FAILED" | "STOPPED")) {
        Checks::Failing
    } else if states.contains(&"INPROGRESS") {
        Checks::Pending
    } else {
        Checks::Passing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_are_read() {
        let c = parse_credential("protocol=https\nhost=bitbucket.org\nusername=x-bitbucket-api-token-auth\npassword=ATBB=x\n").unwrap();
        assert_eq!(c.user, "x-bitbucket-api-token-auth");
        assert_eq!(c.secret, "ATBB=x");
        assert!(parse_credential("protocol=https\nhost=bitbucket.org\n").is_none());
    }

    #[test]
    fn curl_values_are_quoted() {
        assert_eq!(curl_quote(r#"{"a":"b\nc"}"#), r#"{\"a\":\"b\\nc\"}"#);
    }

    #[test]
    fn repos_are_read() {
        let items: Vec<Value> = serde_json::from_str(
            r#"[{"full_name":"acme/api","description":"The API","is_private":true,"links":{"clone":[{"name":"https","href":"https://me@bitbucket.org/acme/api.git"},{"name":"ssh","href":"git@bitbucket.org:acme/api.git"}]}},
                {"full_name":"acme/empty","links":{"clone":[]}}]"#,
        )
        .unwrap();
        let repos = parse_repos(&items);
        assert_eq!(repos.len(), 1);
        assert!(repos[0].private);
        assert_eq!(repos[0].url(Protocol::Https), "https://bitbucket.org/acme/api.git");
        assert_eq!(repos[0].url(Protocol::Ssh), "git@bitbucket.org:acme/api.git");
    }

    #[test]
    fn pulls_are_read() {
        let item: Value = serde_json::from_str(
            r#"{"id":7,"title":"Fix it","state":"OPEN","draft":false,"links":{"html":{"href":"https://bitbucket.org/acme/api/pull-requests/7"}},
                "destination":{"branch":{"name":"main"}},"participants":[{"state":"approved","approved":true},{"state":null,"approved":false}]}"#,
        )
        .unwrap();
        let pr = parse_pull(&item);
        assert_eq!(pr.reference(), "#7");
        assert_eq!(pr.state, PrState::Open);
        assert_eq!(pr.base, "main");
        assert_eq!(pr.review, Some(Review::Approved));
        assert_eq!(pr.url, "https://bitbucket.org/acme/api/pull-requests/7");
        let declined: Value = serde_json::from_str(r#"{"id":3,"state":"DECLINED","participants":[{"state":"changes_requested"}]}"#).unwrap();
        assert_eq!(parse_pull(&declined).state, PrState::Closed);
        let statuses: Value = serde_json::from_str(r#"{"values":[{"state":"SUCCESSFUL"},{"state":"INPROGRESS"}]}"#).unwrap();
        assert_eq!(checks(&statuses), Checks::Pending);
        assert_eq!(checks(&serde_json::from_str(r#"{"values":[]}"#).unwrap()), Checks::None);
    }

    /// One request to a local server: what curl sent, and what `send` made of the answer.
    #[test]
    fn requests_go_through_curl() {
        use std::io::{BufRead, BufReader};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = n.trim().parse().unwrap();
                }
                if line == "\r\n" {
                    break;
                }
                head.push_str(&line);
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let reply = r#"{"error":{"message":"Bad branch","fields":{"source":["no such branch"]}}}"#;
            let mut stream = stream;
            write!(stream, "HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).unwrap();
            (head, String::from_utf8(body).unwrap())
        });
        let Some(curl) = env::find("curl") else {
            return;
        };
        let client = Client { credential: Credential { user: "x-bitbucket-api-token-auth".into(), secret: "tok\"en".into() }, curl };
        let body = json!({ "title": "a \"quoted\"\nline \\ here" });
        let answer = client.send(&format!("http://127.0.0.1:{port}/2.0/x?q=a%20b"), Some(&body), "Authorization: Bearer tok\"en");
        let (head, sent) = server.join().unwrap();
        assert!(head.starts_with("POST /2.0/x?q=a%20b HTTP/1.1"), "{head}");
        assert!(head.contains("Authorization: Bearer tok\"en"), "{head}");
        assert_eq!(serde_json::from_str::<Value>(&sent).unwrap(), body);
        assert_eq!(answer.status, 400);
        assert_eq!(answer.error(), "Bad branch: no such branch");
    }

    #[test]
    fn paths_are_encoded() {
        assert_eq!(repo_path("acme/my repo"), "acme/my%20repo");
        assert_eq!(without_user("https://a@b@bitbucket.org/x/y.git"), "https://bitbucket.org/x/y.git");
    }
}
