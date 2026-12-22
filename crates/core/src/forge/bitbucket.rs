//! Bitbucket Cloud (bitbucket.org): its REST API with the login git already has for the host.
//!
//! Bitbucket has no CLI like `gh` or `glab` to borrow an account from, so the account is the one
//! git's credential helper (the macOS Keychain, Git Credential Manager, …) keeps for
//! `https://bitbucket.org`: `git credential fill` hands it over, and this app stores nothing. That
//! is a Bitbucket API token (git user `x-bitbucket-api-token-auth`, or the Bitbucket username),
//! sent as `Authorization: Bearer`; an old app password only works as Basic auth with the
//! username, so that is tried when Bearer is refused. [`sign_in`] gives a token to git.
//!
//! All functions block (network).

use serde_json::{json, Value};

use crate::forge::login::{credential, git_credential, Credential};
use crate::forge::{first_line, Account, Protocol, RemoteRepo};
use crate::http::{self, encode};

/// The only host: self-hosted Bitbucket Data Center has another API.
pub const HOST: &str = "bitbucket.org";
const API: &str = "https://api.bitbucket.org/2.0";
/// At most this many pages of 100 repos.
const MAX_PAGES: usize = 30;

/// Where the user makes an API token (scopes: account, repositories and pull requests).
pub const TOKEN_PAGE: &str = "https://id.atlassian.com/manage-profile/security/api-tokens";

/// A terminal command that asks for an API token and hands it to git's credential helper for
/// `https://bitbucket.org`, so `git push` over HTTPS and this app both use it.
pub const LOGIN_COMMAND: &str = "printf 'Bitbucket API token: ' && read -rs t && echo && printf 'protocol=https\\nhost=bitbucket.org\\nusername=x-bitbucket-api-token-auth\\npassword=%s\\n\\n' \"$t\" | git credential approve && echo 'Saved for git. Refresh in Tandom.'";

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
            (401, _) => format!("Bitbucket does not accept the login for {HOST} any more. Sign in again in Settings → Git accounts."),
            (403, Some(d)) => format!("Bitbucket refused: {d} (does the login have the scope for this?)"),
            (403, None) => "Bitbucket refused: the login lacks a scope for this.".into(),
            (0, _) => first_line(&self.body),
            (_, Some(d)) => d,
            (status, None) => format!("Bitbucket answered HTTP {status}."),
        }
    }
}

/// A logged-in client for the API.
pub(crate) struct Client {
    credential: Credential,
}

fn no_login() -> String {
    format!("Not signed in to {HOST}. Sign in in Settings → Git accounts.")
}

/// *blocking* (git's credential helper). Whether there is a login for bitbucket.org, said as an
/// error when not.
pub fn check_login() -> Result<(), String> {
    login().map(|_| ())
}

fn login() -> Result<Credential, String> {
    credential(HOST).ok_or_else(no_login)
}

/// *blocking*. Checks an API token with Bitbucket and hands it to git's credential helper, in place
/// of the login it had.
pub fn sign_in(token: &str) -> Result<(), String> {
    let token = token.trim();
    if token.is_empty() || token.contains(|c: char| c.is_whitespace() || c.is_control()) {
        return Err("That is not an API token.".into());
    }
    let client = Client { credential: Credential { user: "x-bitbucket-api-token-auth".into(), secret: token.to_string() } };
    let answer = client.request("/user", None);
    // 403: a token that may not read the user can still be fine for repos
    if !answer.ok() && answer.status != 403 {
        return Err(if answer.status == 401 { "Bitbucket does not accept this token.".into() } else { answer.error() });
    }
    git_credential("reject", HOST, None);
    git_credential("approve", HOST, Some(&client.credential));
    match credential(HOST) {
        Some(kept) if kept.secret == token => Ok(()),
        _ => Err("git did not keep the token: it has no credential helper (git config --global credential.helper osxkeychain).".into()),
    }
}

/// *blocking*. Makes git's credential helper forget its login for bitbucket.org.
pub fn sign_out() -> Result<(), String> {
    git_credential("reject", HOST, None);
    match credential(HOST) {
        None => Ok(()),
        Some(_) => Err("git still has a login for bitbucket.org. Remove it from its credential helper.".into()),
    }
}

impl Client {
    pub(crate) fn new() -> Result<Client, String> {
        Ok(Client { credential: login()? })
    }

    /// `path` below the API root (`/user`) or a full URL (the `next` page); `body` is sent as
    /// JSON with a POST.
    fn request(&self, path: &str, body: Option<&Value>) -> Answer {
        self.request_with(if body.is_some() { "POST" } else { "GET" }, path, body)
    }

    /// [`Self::request`] with any method; the body of a good answer as it came.
    pub(crate) fn answer(&self, method: &str, path: &str, body: Option<&Value>) -> Result<String, String> {
        let answer = self.request_with(method, path, body);
        if answer.ok() {
            Ok(answer.body)
        } else {
            Err(answer.error())
        }
    }

    /// [`Self::answer`] as JSON; null when it is empty.
    pub(crate) fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
        let answer = self.answer(method, path, body)?;
        if answer.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&answer).map_err(|e| format!("Unexpected answer from Bitbucket: {e}"))
    }

    fn request_with(&self, method: &str, path: &str, body: Option<&Value>) -> Answer {
        let url = if path.starts_with("https://") { path.to_string() } else { format!("{API}{path}") };
        let bearer = self.send(method, &url, body, &format!("Authorization: Bearer {}", self.credential.secret));
        let username = !self.credential.user.is_empty() && !self.credential.user.starts_with("x-");
        if bearer.status == 401 && username {
            // an app password: Basic auth with the Bitbucket username
            let basic = base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                format!("{}:{}", self.credential.user, self.credential.secret),
            );
            return self.send(method, &url, body, &format!("Authorization: Basic {basic}"));
        }
        bearer
    }

    fn send(&self, method: &str, url: &str, body: Option<&Value>, authorization: &str) -> Answer {
        let answer = http::request(method, url, &[authorization.to_string()], body.map(Value::to_string).as_deref());
        Answer { status: answer.status, body: answer.body }
    }

    /// Every item of a paged list, following `next`.
    pub(crate) fn all_pages(&self, path: &str) -> Result<Vec<Value>, String> {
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

/// `workspace/repo` for the API path, each part encoded.
pub(crate) fn repo_path(path: &str) -> String {
    path.split('/').map(encode).collect::<Vec<_>>().join("/")
}

// ----- account and repos ---------------------------------------------------------------------------

/// *blocking*. Who git's login for bitbucket.org is. HTTPS is the protocol to clone with, since
/// that is the login known to work.
pub fn account() -> Account {
    let client = match Client::new() {
        Ok(client) => client,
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

pub(crate) fn parse_pull(item: &Value) -> PullRequest {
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
    fn curl_values_are_quoted() {
        assert_eq!(http::quote(r#"{"a":"b\nc"}"#), r#"{\"a\":\"b\\nc\"}"#);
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
        use std::io::{BufRead, BufReader, Read, Write};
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
        let client = Client { credential: Credential { user: "x-bitbucket-api-token-auth".into(), secret: "tok\"en".into() } };
        let body = json!({ "title": "a \"quoted\"\nline \\ here" });
        let answer = client.send("POST", &format!("http://127.0.0.1:{port}/2.0/x?q=a%20b"), Some(&body), "Authorization: Bearer tok\"en");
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
