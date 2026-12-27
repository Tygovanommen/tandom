//! Jira Cloud (`<site>.atlassian.net`): finding issues for the New worktree dialog (a list by a [`View`]
//! and a search through all of them), the text of one for an agent, and moving one to "in progress".
//!
//! The user signs in to one or more sites in Settings → Extensions → Jira ([`Settings`]); a workspace uses the one of its
//! `issueUrl` ([`Settings::site_for`]). The login is an Atlassian API token with the
//! account's email, kept by git's credential helper for `https://<site>` as Bitbucket's is
//! ([`crate::forge::bitbucket`]): this app stores nothing, and a token only goes to the site it was
//! given for. Jira on a server of one's own has another API and other logins; it is not supported.
//!
//! All functions block (network) unless they say *instant*.

mod adf;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::forge::first_line;
use crate::forge::login::{credential, git_credential, Credential};
use crate::http::{self, encode, Answer};

/// Where the user makes an API token (one without scopes: those work on another address).
pub const TOKEN_PAGE: &str = "https://id.atlassian.com/manage-profile/security/api-tokens";
const CLOUD: &str = ".atlassian.net";
/// At most this many issues, the ones changed last.
const MAX_ISSUES: usize = 100;
/// At most this many issues for what the user types.
const MAX_FOUND: usize = 50;
/// Projects come in pages of this many, and at most this many pages.
const PROJECTS_PAGE: usize = 100;
const MAX_PROJECT_PAGES: usize = 10;
/// How much of a title goes in a worktree's name.
const MAX_SLUG: usize = 40;
/// How many characters of an issue's text go in a prompt.
const MAX_TEXT: usize = 20_000;
/// All fields with text, those of the site's own too; not the long lists that are no part of the question.
const TEXT_FIELDS: &str = "*all,-comment,-attachment,-worklog,-issuelinks,-subtasks";
/// What the field for acceptance criteria is called: Jira has none itself, sites add their own.
const CRITERIA: [&str; 2] = ["acceptance criteria", "acceptatiecriteria"];

/// Settings → Extensions → Jira, stored in [`crate::state::UiSettings`]. No logins: git's credential helper has those.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Added in Settings → Extensions. Without it Jira is nowhere else in the app.
    pub installed: bool,
    /// Turned off, it keeps its sites and settings.
    pub enabled: bool,
    /// The sites the user signed in to (`acme.atlassian.net`).
    pub sites: Vec<String>,
    /// The user's own filter, for [`Who::Filter`]. Empty: there is none.
    pub jql: String,
    pub naming: Naming,
    pub start_work: StartWork,
    /// A new worktree starts with the text of its issue in the agent's input, not sent.
    pub text_in_prompt: bool,
    /// A pull request starts with the title of the issue its worktree was made for.
    pub title_in_pulls: bool,
    /// Opening the pull requests of a worktree moves its issue to "in review".
    pub review_on_pull: bool,
    /// What New worktree lists, by the workspace's root. Not in here: the default.
    pub views: BTreeMap<PathBuf, View>,
}

/// Which issues New worktree lists before anything is typed; it keeps one per workspace.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct View {
    pub who: Who,
    /// The key of the only project to look in (`SHOP`); empty for all.
    pub project: String,
    /// Only those in a sprint that runs now.
    pub sprint: bool,
    /// Only those nobody works on yet.
    pub to_do: bool,
}

/// Whose issues.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Who {
    #[default]
    Me,
    Nobody,
    Everyone,
    /// The user's own filter ([`Settings::jql`]) instead of a [`View`]'s parts.
    Filter,
}

/// The name a worktree gets from an issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Naming {
    #[default]
    Key,
    KeyAndTitle,
}

/// Whether making a worktree moves its issue to "in progress".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StartWork {
    /// There is a checkbox, off.
    #[default]
    Ask,
    /// There is a checkbox, on.
    Always,
    Never,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { installed: false, enabled: true, sites: Vec::new(), jql: String::new(), naming: Naming::Key, start_work: StartWork::Ask, text_in_prompt: true, title_in_pulls: true, review_on_pull: false, views: BTreeMap::new() }
    }
}

impl Settings {
    /// *instant*. Installed and turned on.
    pub fn active(&self) -> bool {
        self.installed && self.enabled
    }

    /// *instant*. The site a workspace with this `issueUrl` picks issues from: the one in it, or without one
    /// the only site there is. `None` when the user is not signed in to it, it is no Jira, or Jira is not in use.
    pub fn site_for(&self, issue_url: Option<&str>) -> Option<String> {
        if !self.active() {
            return None;
        }
        match (issue_url, self.sites.as_slice()) {
            (Some(url), sites) => site(url).filter(|site| sites.contains(site)),
            (None, [only]) => Some(only.clone()),
            _ => None,
        }
    }

    /// *instant*. The name for a worktree of `issue`.
    pub fn name_for(&self, issue: &Issue) -> String {
        let slug = slug(&issue.title);
        match self.naming {
            Naming::KeyAndTitle if !slug.is_empty() => format!("{}-{slug}", issue.key),
            _ => issue.key.clone(),
        }
    }

    /// *instant*. What New worktree lists for the workspace at `root`.
    pub fn view(&self, root: &Path) -> View {
        let view = self.views.get(root).cloned().unwrap_or_default();
        match view.who {
            Who::Filter if self.jql.trim().is_empty() => View { who: Who::Me, ..view },
            _ => view,
        }
    }

    pub fn set_view(&mut self, root: &Path, view: View) {
        if view == View::default() {
            self.views.remove(root);
        } else {
            self.views.insert(root.to_path_buf(), view);
        }
    }

    /// *instant*. The JQL for `view`.
    pub fn query(&self, view: &View) -> String {
        if view.who == Who::Filter {
            return newest_first(self.jql.trim());
        }
        let mut parts = Vec::new();
        if !view.project.is_empty() {
            parts.push(format!("project = {}", quoted(&view.project)));
        }
        match view.who {
            Who::Me => parts.push("assignee = currentUser()".into()),
            Who::Nobody => parts.push("assignee IS EMPTY".into()),
            Who::Everyone | Who::Filter => {}
        }
        if view.sprint {
            parts.push("sprint in openSprints()".into());
        }
        parts.push(if view.to_do { "statusCategory = \"To Do\"" } else { "statusCategory != Done" }.into());
        newest_first(&parts.join(" AND "))
    }
}

/// `jql`, with the issues that changed last first unless it has an order of its own.
fn newest_first(jql: &str) -> String {
    match jql.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ").contains("order by ") {
        true => jql.into(),
        false => format!("{jql} ORDER BY updated DESC"),
    }
}

/// `text` as a string in JQL.
fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The JQL for issues with the words of `text` in their title, the last one maybe half typed. `None`
/// when there is too little to look for.
fn words_query(text: &str, project: &str) -> Option<String> {
    // the rest is syntax to Jira's text search; so are AND, OR and NOT, in capitals
    let text = text.to_lowercase();
    let words = text.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ");
    if words.chars().count() < 2 {
        return None;
    }
    let project = if project.is_empty() { String::new() } else { format!("project = {} AND ", quoted(project)) };
    // both: a word with * is only compared with the words' stems ("dialogs*" does not find "dialog")
    Some(format!("{project}(summary ~ \"{words}\" OR summary ~ \"{words}*\") ORDER BY updated DESC"))
}

/// *instant*. The key `text` is: `login-42`, the address of its page, or `42` within `project`.
pub fn typed_key(text: &str, project: &str) -> Option<String> {
    let text = text.trim();
    let text = text.split_once("/browse/").map_or(text, |(_, rest)| rest.split(['?', '#', '/']).next().unwrap_or_default());
    let key = crate::model::issue_key(text).filter(|key| key == text)?;
    match key.contains('-') {
        true => Some(key),
        false if project.is_empty() => None,
        false => Some(format!("{project}-{key}")),
    }
}

/// `Login form (é)!` as `login-form-e`, whole words up to [`MAX_SLUG`].
fn slug(title: &str) -> String {
    let plain = |c: char| match c {
        'à'..='å' => 'a',
        'ç' => 'c',
        'è'..='ë' => 'e',
        'ì'..='ï' => 'i',
        'ñ' => 'n',
        'ò'..='ö' | 'ø' => 'o',
        'ù'..='ü' => 'u',
        c => c,
    };
    let title: String = title.to_lowercase().chars().map(plain).collect();
    let mut slug = String::new();
    for word in title.split(|c: char| !c.is_ascii_alphanumeric()).filter(|word| !word.is_empty()) {
        if !slug.is_empty() && slug.len() + 1 + word.len() > MAX_SLUG {
            break;
        }
        if !slug.is_empty() {
            slug.push('-');
        }
        slug.push_str(&word[..word.len().min(MAX_SLUG)]);
    }
    slug
}

/// An issue as the picker shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub key: String,
    pub title: String,
    /// The status by its name on the board ("Selected for development").
    pub status: String,
    /// Nobody works on it yet, so it can still be moved to "in progress".
    pub to_do: bool,
    pub done: bool,
}

/// The issues of a [`View`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Found {
    pub issues: Vec<Issue>,
    /// There are more than these.
    pub more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    /// `SHOP`
    pub key: String,
    pub name: String,
}

/// Why there is no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// There is no login for the site, or Jira does not accept it any more.
    SignIn,
    Other(String),
}

/// *instant*. The Jira Cloud site in what the user typed or a workspace's `issueUrl`: `acme.atlassian.net`
/// for `https://acme.atlassian.net/browse/{ticket}`. `None` for any other address.
pub fn site(address: &str) -> Option<String> {
    let address = address.trim();
    let rest = match address.split_once("://") {
        Some((scheme, rest)) => scheme.eq_ignore_ascii_case("https").then_some(rest)?,
        None => address,
    };
    let host = rest.split(['/', '?', '#']).next()?.to_ascii_lowercase();
    let name = host.strip_suffix(CLOUD)?;
    let valid = !name.is_empty() && !name.starts_with('-') && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    valid.then_some(host)
}

/// *instant*. The `issueUrl` of a workspace on `site`.
pub fn issue_url(site: &str) -> String {
    format!("https://{site}/browse/{{ticket}}")
}

/// Checks the token with Jira and hands it to git's credential helper, in place of the login it had.
/// The name of the account.
pub fn sign_in(site: &str, email: &str, token: &str) -> Result<String, String> {
    let (email, token) = (email.trim(), token.trim());
    let odd = |text: &str| text.is_empty() || text.contains(|c: char| c.is_whitespace() || c.is_control());
    if odd(email) || !email.contains('@') {
        return Err("Fill in the email address of your Atlassian account.".into());
    }
    if odd(token) {
        return Err("That is not an API token.".into());
    }
    let client = Client::new(site, Credential { user: email.into(), secret: token.into() });
    let name = client.name().map_err(|e| match e {
        Error::SignIn => "Jira does not accept this email address and token.".to_string(),
        Error::Other(why) => why,
    })?;
    git_credential("reject", site, None);
    git_credential("approve", site, Some(&client.credential));
    match credential(site) {
        Some(kept) if kept.secret == token => Ok(name),
        _ => Err("git did not keep the token: it has no credential helper (git config --global credential.helper osxkeychain).".into()),
    }
}

/// Makes git's credential helper forget the login for `site`.
pub fn sign_out(site: &str) {
    git_credential("reject", site, None);
}

/// The name of the account that is signed in to `site`.
pub fn account(site: &str) -> Result<String, Error> {
    Client::signed_in(site)?.name()
}

/// The issues `query` ([`Settings::query`]) finds.
pub fn issues(site: &str, query: &str) -> Result<Found, Error> {
    Client::signed_in(site)?.issues(query, MAX_ISSUES)
}

/// The issues the user may mean with `text`, whoever has them: the one with that key, or else those with
/// these words in their title, in `project` unless that is empty. The ones that are done come last.
pub fn search(site: &str, text: &str, project: &str) -> Result<Vec<Issue>, Error> {
    Client::signed_in(site)?.search(text, project)
}

/// The issue with this key; `None` when there is none, or the user may not see it.
pub fn issue(site: &str, key: &str) -> Result<Option<Issue>, Error> {
    Client::signed_in(site)?.issue(key)
}

/// The projects the user can see, the ones with the newest changes first.
pub fn projects(site: &str) -> Result<Vec<Project>, Error> {
    Client::signed_in(site)?.projects()
}

/// How many issues the user's own filter finds, about; or what Jira has against it.
pub fn count(site: &str, jql: &str) -> Result<u64, Error> {
    Client::signed_in(site)?.count(jql)
}

/// A prompt with issue `key`: its title, address, description and acceptance criteria.
pub fn prompt(site: &str, key: &str) -> Result<String, String> {
    let text = Client::signed_in(site).and_then(|client| client.text(key));
    let text = text.map_err(|e| match e {
        Error::SignIn => format!("The text of {key} was not read: not signed in to Jira."),
        Error::Other(why) => format!("The text of {key} was not read: {why}"),
    })?;
    Ok(prompt_of(key, &issue_url(site).replace("{ticket}", key), &text))
}

/// Moves issue `key` to the first status that counts as "in progress".
pub fn start_work(site: &str, key: &str) -> Result<(), String> {
    let moved = Client::signed_in(site).and_then(|client| client.start_work(key));
    moved.map_err(|e| match e {
        Error::SignIn => format!("{key} was not moved: not signed in to Jira."),
        Error::Other(why) => format!("{key} was not moved to in progress: {why}"),
    })
}

/// Moves issue `key` to the status for a review, and gives that status. `None` when it already is in one, or done.
pub fn to_review(site: &str, key: &str) -> Result<Option<String>, String> {
    let moved = Client::signed_in(site).and_then(|client| client.to_review(key));
    moved.map_err(|e| match e {
        Error::SignIn => format!("{key} was not moved: not signed in to Jira."),
        Error::Other(why) => format!("{key} was not moved to review: {why}"),
    })
}

struct Client {
    /// `https://acme.atlassian.net`
    root: String,
    credential: Credential,
}

impl Client {
    fn new(site: &str, credential: Credential) -> Client {
        Client { root: format!("https://{site}"), credential }
    }

    fn signed_in(site: &str) -> Result<Client, Error> {
        Ok(Client::new(site, credential(site).ok_or(Error::SignIn)?))
    }

    /// The JSON of a good answer; null when it is empty.
    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, Error> {
        Self::read(self.send(method, path, body))
    }

    fn send(&self, method: &str, path: &str, body: Option<&Value>) -> Answer {
        let login = format!("{}:{}", self.credential.user, self.credential.secret);
        let basic = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, login);
        let url = format!("{}/rest/api/3{path}", self.root);
        http::request(method, &url, &[format!("Authorization: Basic {basic}")], body.map(Value::to_string).as_deref())
    }

    fn read(answer: Answer) -> Result<Value, Error> {
        match answer.status {
            200..=299 if answer.body.trim().is_empty() => Ok(Value::Null),
            200..=299 => serde_json::from_str(&answer.body).map_err(|e| Error::Other(format!("Unexpected answer from Jira: {e}"))),
            401 => Err(Error::SignIn),
            _ => Err(Error::Other(why(&answer))),
        }
    }

    fn name(&self) -> Result<String, Error> {
        let me = self.call("GET", "/myself", None)?;
        let name = me.get("displayName").and_then(Value::as_str).filter(|name| !name.is_empty());
        Ok(name.unwrap_or(&self.credential.user).to_string())
    }

    /// Jira answers a login it does not know with nothing found, not with an error: so after nothing,
    /// this asks whether it knows this one.
    fn check_login(&self) -> Result<(), Error> {
        self.call("GET", "/myself", None).map(|_| ())
    }

    fn issues(&self, query: &str, most: usize) -> Result<Found, Error> {
        let found = self.call("GET", &format!("/search/jql?jql={}&fields=summary,status&maxResults={most}", encode(query)), None)?;
        let issues = parse_issues(&found);
        if issues.is_empty() {
            self.check_login()?;
        }
        Ok(Found { issues, more: found.get("nextPageToken").is_some_and(Value::is_string) })
    }

    fn issue(&self, key: &str) -> Result<Option<Issue>, Error> {
        let answer = self.send("GET", &format!("/issue/{}?fields=summary,status", encode(key)), None);
        if answer.status == 404 {
            return self.check_login().map(|_| None);
        }
        Ok(parse_issue(&Self::read(answer)?))
    }

    /// The fields of an issue, with their names next to them.
    fn text(&self, key: &str) -> Result<Value, Error> {
        self.call("GET", &format!("/issue/{}?fields={}&expand=names", encode(key), encode(TEXT_FIELDS)), None)
    }

    fn search(&self, text: &str, project: &str) -> Result<Vec<Issue>, Error> {
        if let Some(key) = typed_key(text, project) {
            if let Some(issue) = self.issue(&key)? {
                return Ok(vec![issue]);
            }
        }
        let Some(query) = words_query(text, project) else {
            return Ok(Vec::new());
        };
        let mut issues = self.issues(&query, MAX_FOUND)?.issues;
        issues.sort_by_key(|issue| issue.done);
        Ok(issues)
    }

    fn projects(&self) -> Result<Vec<Project>, Error> {
        let mut projects = Vec::new();
        for page in 0..MAX_PROJECT_PAGES {
            let path = format!("/project/search?orderBy=-lastIssueUpdatedTime&maxResults={PROJECTS_PAGE}&startAt={}", page * PROJECTS_PAGE);
            let found = self.call("GET", &path, None)?;
            let text = |item: &Value, at: &str| item.get(at).and_then(Value::as_str).unwrap_or_default().to_string();
            let values = found.get("values").and_then(Value::as_array).into_iter().flatten();
            projects.extend(values.map(|item| Project { key: text(item, "key"), name: text(item, "name") }).filter(|project| !project.key.is_empty()));
            if found.get("isLast").and_then(Value::as_bool) != Some(false) {
                break;
            }
        }
        if projects.is_empty() {
            self.check_login()?;
        }
        Ok(projects)
    }

    fn count(&self, jql: &str) -> Result<u64, Error> {
        let found = self.call("POST", "/search/approximate-count", Some(&json!({ "jql": jql })))?;
        let count = found.get("count").and_then(Value::as_u64).unwrap_or_default();
        if count == 0 {
            self.check_login()?;
        }
        Ok(count)
    }

    fn start_work(&self, key: &str) -> Result<(), Error> {
        let path = format!("/issue/{}/transitions", encode(key));
        let id = to_in_progress(&self.call("GET", &path, None)?)
            .ok_or_else(|| Error::Other("its workflow has no such step from here.".into()))?;
        self.call("POST", &path, Some(&json!({ "transition": { "id": id } }))).map(|_| ())
    }

    fn to_review(&self, key: &str) -> Result<Option<String>, Error> {
        let issue = self.issue(key)?.ok_or_else(|| Error::Other("Jira does not have it, or you may not see it.".into()))?;
        if issue.done || issue.status.to_lowercase().contains("review") {
            return Ok(None);
        }
        let path = format!("/issue/{}/transitions", encode(key));
        let (id, status) = review_step(&self.call("GET", &path, None)?)
            .ok_or_else(|| Error::Other(format!("from {} its workflow has no step to a review.", issue.status)))?;
        self.call("POST", &path, Some(&json!({ "transition": { "id": id } })))?;
        Ok(Some(status))
    }
}

/// Jira's own words for a failed request.
fn why(answer: &Answer) -> String {
    let said = serde_json::from_str::<Value>(&answer.body).ok().map(|v| {
        let general = v.get("errorMessages").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
        let fields = v.get("errors").and_then(Value::as_object).into_iter().flat_map(|e| e.values()).filter_map(Value::as_str);
        general.chain(fields).collect::<Vec<_>>().join(" ")
    });
    match (answer.status, said.filter(|said| !said.is_empty())) {
        (0, _) => first_line(&answer.body),
        (_, Some(said)) => said,
        (403, None) => "Jira refused: your account may not do this.".into(),
        (404, None) => "Jira does not know this address.".into(),
        (429, None) => "Jira gets too many requests. Try again in a minute.".into(),
        (status, None) => format!("Jira answered HTTP {status}."),
    }
}

fn parse_issues(found: &Value) -> Vec<Issue> {
    found.get("issues").and_then(Value::as_array).into_iter().flatten().filter_map(parse_issue).collect()
}

fn parse_issue(item: &Value) -> Option<Issue> {
    let text = |at: &str| item.pointer(at).and_then(Value::as_str).unwrap_or_default().trim().to_string();
    let category = text("/fields/status/statusCategory/key");
    let issue = Issue {
        key: text("/key"),
        title: text("/fields/summary"),
        status: text("/fields/status/name"),
        to_do: category == "new",
        done: category == "done",
    };
    // the key becomes a folder and a branch
    (crate::model::issue_key(&issue.key).as_deref() == Some(issue.key.as_str())).then_some(issue)
}

/// The prompt for the answer to [`Client::text`].
fn prompt_of(key: &str, address: &str, issue: &Value) -> String {
    // a field is a document, or plain text when it has one line
    let text = |field: &Value| field.as_str().map(|text| text.trim().to_string()).unwrap_or_else(|| adf::markdown(field));
    let field = |id: &str| issue.get("fields").and_then(|fields| fields.get(id)).map(text).unwrap_or_default();
    let mut body = vec![field("description")];
    for (id, name) in issue.get("names").and_then(Value::as_object).into_iter().flatten() {
        let name = name.as_str().unwrap_or_default().trim();
        let is_criteria = CRITERIA.iter().any(|criteria| name.to_lowercase().contains(criteria));
        let text = if is_criteria { field(id) } else { String::new() };
        if !text.is_empty() {
            body.push(format!("## {name}\n\n{text}"));
        }
    }
    body.retain(|part| !part.is_empty());
    let mut body = body.join("\n\n");
    if let Some((end, _)) = body.char_indices().nth(MAX_TEXT) {
        body.truncate(end);
        body.push_str("\n\n(The rest is in Jira.)");
    }
    format!("{key}: {}\n{address}\n\n{body}", field("summary")).trim_end().to_string()
}

/// The step to a status that counts as "in progress": the one called so when there are more ("In review").
fn to_in_progress(answer: &Value) -> Option<String> {
    let steps = answer.get("transitions").and_then(Value::as_array)?;
    let mut steps = steps.iter().filter(|step| step.pointer("/to/statusCategory/key").and_then(Value::as_str) == Some("indeterminate"));
    let first = steps.clone().next()?;
    let named = steps.find(|step| step.pointer("/to/name").and_then(Value::as_str).is_some_and(|name| name.to_lowercase().contains("progress")));
    Some(named.unwrap_or(first).get("id")?.as_str()?.to_string())
}

/// The step to a status for a review ("In review", "Code review") and that status. "Reviewed" is past it.
fn review_step(answer: &Value) -> Option<(String, String)> {
    answer.get("transitions").and_then(Value::as_array)?.iter().find_map(|step| {
        let status = step.pointer("/to/name").and_then(Value::as_str)?;
        let name = status.to_lowercase();
        let done = step.pointer("/to/statusCategory/key").and_then(Value::as_str) == Some("done");
        (!done && name.contains("review") && !name.contains("reviewed")).then(|| Some((step.get("id")?.as_str()?.to_string(), status.to_string())))?
    })
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};

    use super::*;

    #[test]
    fn only_a_jira_cloud_site_is_one() {
        assert_eq!(site("https://acme.atlassian.net/browse/{ticket}").as_deref(), Some("acme.atlassian.net"));
        assert_eq!(site(" Acme-1.atlassian.net ").as_deref(), Some("acme-1.atlassian.net"));
        assert_eq!(site(&issue_url("acme.atlassian.net")).as_deref(), Some("acme.atlassian.net"));
        for other in [
            "",
            ".atlassian.net",
            "http://acme.atlassian.net",
            "https://github.com/acme/shop/issues/",
            "https://acme.atlassian.net.evil.com/browse/",
            "https://evil.com/acme.atlassian.net",
            "https://evil.com#.atlassian.net",
            "https://evil.com\\.atlassian.net",
            "https://me@acme.atlassian.net",
            "https://acme.atlassian.net:8443",
        ] {
            assert_eq!(site(other), None, "{other}");
        }
    }

    #[test]
    fn a_workspace_uses_its_own_site_or_the_only_one() {
        let mut settings = Settings { installed: true, sites: vec!["acme.atlassian.net".into()], ..Settings::default() };
        assert_eq!(settings.site_for(None).as_deref(), Some("acme.atlassian.net"));
        assert_eq!(settings.site_for(Some("https://github.com/acme/shop/issues/")), None);
        assert_eq!(settings.site_for(Some("https://other.atlassian.net/browse/{ticket}")), None, "not signed in to it");
        settings.sites.push("other.atlassian.net".into());
        assert_eq!(settings.site_for(None), None);
        assert_eq!(settings.site_for(Some("https://other.atlassian.net/browse/{ticket}")).as_deref(), Some("other.atlassian.net"));
        settings.enabled = false;
        assert_eq!(settings.site_for(Some("https://other.atlassian.net/browse/{ticket}")), None, "turned off");
    }

    #[test]
    fn the_name_is_one_a_worktree_can_have() {
        let named = |title: &str| {
            let issue = Issue { key: "LOGIN-42".into(), title: title.into(), status: String::new(), to_do: true, done: false };
            let name = Settings { naming: Naming::KeyAndTitle, ..Settings::default() }.name_for(&issue);
            assert!(crate::model::is_valid_ticket_key(&name), "{name}");
            assert_eq!(crate::model::issue_key(&name).as_deref(), Some("LOGIN-42"));
            assert_eq!(Settings::default().name_for(&issue), "LOGIN-42");
            name
        };
        assert_eq!(named("Login form: caf\u{e9} / m\u{fc}nchen!"), "LOGIN-42-login-form-cafe-munchen");
        assert_eq!(named("Login form keeps the email address after a failed attempt"), "LOGIN-42-login-form-keeps-the-email-address-after");
        assert_eq!(named("\u{65e5}\u{672c}"), "LOGIN-42");
        assert_eq!(named(&"x".repeat(90)).len(), "LOGIN-42-".len() + MAX_SLUG);
    }

    #[test]
    fn the_query_is_the_chosen_one() {
        let settings = Settings { jql: " project = A ".into(), ..Settings::default() };
        let query = |view: View| settings.query(&view);
        assert_eq!(query(View::default()), "assignee = currentUser() AND statusCategory != Done ORDER BY updated DESC");
        assert_eq!(
            query(View { who: Who::Nobody, project: "SHOP".into(), sprint: true, to_do: true }),
            "project = \"SHOP\" AND assignee IS EMPTY AND sprint in openSprints() AND statusCategory = \"To Do\" ORDER BY updated DESC"
        );
        // Jira refuses a search without any restriction
        assert_eq!(query(View { who: Who::Everyone, ..View::default() }), "statusCategory != Done ORDER BY updated DESC");
        assert_eq!(query(View { who: Who::Filter, project: "SHOP".into(), ..View::default() }), "project = A ORDER BY updated DESC");
        assert_eq!(newest_first("project = A order  by key"), "project = A order  by key");
    }

    #[test]
    fn each_workspace_keeps_its_view() {
        let mut settings = Settings { jql: "x = y".into(), ..Settings::default() };
        let (shop, blog) = (Path::new("/p/shop"), Path::new("/p/blog"));
        settings.set_view(shop, View { who: Who::Filter, sprint: true, ..View::default() });
        assert_eq!((settings.view(shop).who, settings.view(blog)), (Who::Filter, View::default()));
        settings.jql.clear();
        assert_eq!(settings.view(shop).who, Who::Me, "there is no own filter any more");
        settings.set_view(shop, View::default());
        assert!(settings.views.is_empty());
    }

    #[test]
    fn typed_text_becomes_a_key_or_words() {
        assert_eq!(typed_key(" login-42 ", "").as_deref(), Some("login-42"));
        assert_eq!(typed_key("https://acme.atlassian.net/browse/LOGIN-42?focusedId=1", "").as_deref(), Some("LOGIN-42"));
        assert_eq!(typed_key("42", "SHOP").as_deref(), Some("SHOP-42"));
        for other in ["42", "login", "login-42 form", ""] {
            assert_eq!(typed_key(other, ""), None, "{other}");
        }
        assert_eq!(
            words_query("Save \"the\" (form) OR caf\u{e9}", "SHOP").as_deref(),
            Some("project = \"SHOP\" AND (summary ~ \"save the form or caf\u{e9}\" OR summary ~ \"save the form or caf\u{e9}*\") ORDER BY updated DESC")
        );
        assert_eq!(words_query("a", ""), None);
        assert_eq!(words_query("\" ) *", ""), None);
    }

    #[test]
    fn the_step_called_in_progress_is_taken() {
        let step = |id: &str, name: &str, category: &str| json!({ "id": id, "to": { "name": name, "statusCategory": { "key": category } } });
        let of = |steps: &[Value]| to_in_progress(&json!({ "transitions": steps }));
        assert_eq!(of(&[step("1", "To Do", "new"), step("2", "In Review", "indeterminate"), step("3", "In Progress", "indeterminate")]).as_deref(), Some("3"));
        assert_eq!(of(&[step("1", "Klaar", "done"), step("2", "Mee bezig", "indeterminate")]).as_deref(), Some("2"));
        assert_eq!(of(&[step("1", "Done", "done")]), None);
    }

    /// Answers one request after the other on a local port: a client for it, and what was asked.
    fn jira(answers: &'static [(u16, &'static str)]) -> (Client, std::thread::JoinHandle<Vec<String>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let root = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let mut asked = Vec::new();
            for (status, reply) in answers {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut head, mut length) = (String::new(), 0);
                while !head.ends_with("\r\n\r\n") {
                    let start = head.len();
                    reader.read_line(&mut head).unwrap();
                    if let Some(n) = head[start..].to_ascii_lowercase().strip_prefix("content-length:") {
                        length = n.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                write!(stream, "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).unwrap();
                asked.push(head + &String::from_utf8(body).unwrap());
            }
            asked
        });
        (Client { root, credential: Credential { user: "me@acme.nl".into(), secret: "tok".into() } }, server)
    }

    #[test]
    fn my_issues_are_read() {
        let (client, server) = jira(&[(
            200,
            r#"{"issues":[
                {"key":"LOGIN-42","fields":{"summary":" Login form ","status":{"name":"Triage","statusCategory":{"key":"new"}}}},
                {"key":"API-7","fields":{"summary":"Slow","status":{"name":"In Progress","statusCategory":{"key":"indeterminate"}}}},
                {"key":"../x","fields":{"summary":"no key"}}],"nextPageToken":"x","isLast":false}"#,
        )]);
        let Found { issues, more } = client.issues("assignee = currentUser() AND x", MAX_ISSUES).unwrap();
        assert!(more);
        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0], Issue { key: "LOGIN-42".into(), title: "Login form".into(), status: "Triage".into(), to_do: true, done: false });
        assert!(!issues[1].to_do);
        let asked = &server.join().unwrap()[0];
        assert!(asked.starts_with("GET /rest/api/3/search/jql?jql=assignee%20%3D%20currentUser%28%29%20AND"), "{asked}");
        assert!(asked.contains("Authorization: Basic bWVAYWNtZS5ubDp0b2s="), "{asked}");
    }

    #[test]
    fn nothing_found_is_only_true_for_a_login_jira_knows() {
        let (client, server) = jira(&[(200, r#"{"issues":[],"isLast":true}"#), (401, "Client must be authenticated to access this resource.")]);
        assert_eq!(client.issues("assignee = currentUser() AND x", MAX_ISSUES), Err(Error::SignIn));
        server.join().unwrap();
        let (client, server) = jira(&[(200, r#"{"issues":[]}"#), (200, r#"{"accountId":"1"}"#)]);
        assert_eq!(client.issues("assignee = currentUser() AND x", MAX_ISSUES), Ok(Found::default()));
        server.join().unwrap();
    }

    #[test]
    fn a_search_is_for_the_key_and_then_for_words() {
        let one = r#"{"key":"LOGIN-42","fields":{"summary":"Login form","status":{"name":"Done","statusCategory":{"key":"done"}}}}"#;
        let (client, server) = jira(Box::leak(Box::new([(200, one)])));
        assert_eq!(client.search("login-42", "").unwrap().len(), 1);
        assert!(server.join().unwrap()[0].starts_with("GET /rest/api/3/issue/login-42?fields=summary,status "));

        let two = r#"{"issues":[
            {"key":"A-1","fields":{"summary":"utf-8 old","status":{"name":"Done","statusCategory":{"key":"done"}}}},
            {"key":"A-2","fields":{"summary":"utf-8 new","status":{"name":"Open","statusCategory":{"key":"new"}}}}]}"#;
        let (client, server) = jira(Box::leak(Box::new([(404, "{}"), (200, "{}"), (200, two)])));
        let keys: Vec<String> = client.search("utf-8", "").unwrap().into_iter().map(|issue| issue.key).collect();
        assert_eq!(keys, ["A-2", "A-1"], "the ones that are done come last");
        assert!(server.join().unwrap()[2].contains("summary%20~%20%22utf%208%2A%22"));

        let (client, server) = jira(&[(404, "{}"), (401, "")]);
        assert_eq!(client.issue("LOGIN-42"), Err(Error::SignIn), "not known to Jira is not the same as not there");
        server.join().unwrap();
    }

    #[test]
    fn all_pages_of_projects_are_read() {
        let (client, server) = jira(&[
            (200, r#"{"isLast":false,"values":[{"key":"SHOP","name":"Web shop"}]}"#),
            (200, r#"{"isLast":true,"values":[{"key":"API","name":"Backend"}]}"#),
        ]);
        assert_eq!(client.projects().unwrap(), [Project { key: "SHOP".into(), name: "Web shop".into() }, Project { key: "API".into(), name: "Backend".into() }]);
        assert!(server.join().unwrap()[1].contains("startAt=100"));
    }

    #[test]
    fn a_filter_is_counted_or_refused() {
        let (client, server) = jira(&[(200, r#"{"count":23}"#), (400, r#"{"errorMessages":["Expecting either 'OR' or 'AND'."],"errors":{}}"#)]);
        assert_eq!(client.count("project = \"A\""), Ok(23));
        assert_eq!(client.count("project A"), Err(Error::Other("Expecting either 'OR' or 'AND'.".into())));
        assert!(server.join().unwrap()[0].ends_with(r#"{"jql":"project = \"A\""}"#));
    }

    #[test]
    fn the_text_of_an_issue_is_a_prompt() {
        let (client, server) = jira(&[(
            200,
            r#"{"key":"LOGIN-42","names":{"summary":"Summary","description":"Description","customfield_1":"Acceptance Criteria","customfield_2":"Team","customfield_3":"Acceptance criteria (old)"},
                "fields":{"summary":" Login form ","customfield_2":"Web","customfield_3":null,
                "customfield_1":{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"Wrong password says so"}]}]},
                "description":{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"Users can log in."}]}]}}}"#,
        )]);
        let prompt = prompt_of("LOGIN-42", "https://acme.atlassian.net/browse/LOGIN-42", &client.text("LOGIN-42").unwrap());
        assert_eq!(prompt, "LOGIN-42: Login form\nhttps://acme.atlassian.net/browse/LOGIN-42\n\nUsers can log in.\n\n## Acceptance Criteria\n\nWrong password says so");
        let asked = &server.join().unwrap()[0];
        assert!(asked.starts_with("GET /rest/api/3/issue/LOGIN-42?fields=%2Aall%2C-comment"), "{asked}");
        assert!(asked.contains("&expand=names "), "{asked}");

        let of = |description: &str| prompt_of("A-1", "https://x", &json!({ "fields": { "summary": "T", "description": description } }));
        assert_eq!(of(""), "A-1: T\nhttps://x", "an issue without a description");
        let long = of(&"é".repeat(MAX_TEXT + 1));
        assert!(long.ends_with("é\n\n(The rest is in Jira.)") && long.chars().count() < MAX_TEXT + 100);
    }

    #[test]
    fn an_issue_is_moved_to_review_once() {
        let issue = r#"{"key":"LOGIN-42","fields":{"summary":"Login","status":{"name":"In Progress","statusCategory":{"key":"indeterminate"}}}}"#;
        let steps = r#"{"transitions":[{"id":"11","to":{"name":"Reviewed","statusCategory":{"key":"indeterminate"}}},
            {"id":"31","to":{"name":"Code Review","statusCategory":{"key":"indeterminate"}}}]}"#;
        let (client, server) = jira(Box::leak(Box::new([(200, issue), (200, steps), (204, "")])));
        assert_eq!(client.to_review("LOGIN-42"), Ok(Some("Code Review".into())));
        assert!(server.join().unwrap()[2].ends_with(r#"{"transition":{"id":"31"}}"#));

        // the second repo's pull request: it is there already
        let there = r#"{"key":"LOGIN-42","fields":{"summary":"Login","status":{"name":"Code Review","statusCategory":{"key":"indeterminate"}}}}"#;
        let (client, server) = jira(Box::leak(Box::new([(200, there)])));
        assert_eq!(client.to_review("LOGIN-42"), Ok(None));
        server.join().unwrap();

        let (client, server) = jira(Box::leak(Box::new([(200, issue), (200, r#"{"transitions":[]}"#)])));
        assert_eq!(client.to_review("LOGIN-42"), Err(Error::Other("from In Progress its workflow has no step to a review.".into())));
        server.join().unwrap();
    }

    #[test]
    fn an_issue_is_moved() {
        let steps = r#"{"transitions":[{"id":"21","to":{"name":"In Progress","statusCategory":{"key":"indeterminate"}}}]}"#;
        let (client, server) = jira(Box::leak(Box::new([(200, steps), (204, "")])));
        assert_eq!(client.start_work("LOGIN-42"), Ok(()));
        let asked = server.join().unwrap();
        assert!(asked[1].starts_with("POST /rest/api/3/issue/LOGIN-42/transitions "), "{}", asked[1]);
        assert!(asked[1].ends_with(r#"{"transition":{"id":"21"}}"#), "{}", asked[1]);

        let (client, server) = jira(Box::leak(Box::new([(200, steps), (400, r#"{"errorMessages":[],"errors":{"resolution":"Resolution is required."}}"#)])));
        assert_eq!(client.start_work("LOGIN-42"), Err(Error::Other("Resolution is required.".into())));
        server.join().unwrap();
    }
}
