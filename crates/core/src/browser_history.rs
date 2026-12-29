//! The web pages opened per workspace, so a new browser tab can offer the site and the CMS of the
//! project again (`<config dir>/tandom/browser-history.json`, readable only by the user).
//!
//! Reading and writing are blocking. A file that can not be read gives no history, never an error.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::dev_server;
use crate::isolate;
use crate::state::AppState;

/// Pages kept per workspace, and of one site in it: an afternoon in the CMS must not push the
/// other sites out.
const MAX_PAGES: usize = 200;
const MAX_PER_SITE: usize = 40;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    pub url: String,
    /// The page's `<title>`; empty when it has none.
    #[serde(default)]
    pub title: String,
    /// The worktree whose own port the page is on. Only that worktree shows it, and it goes with
    /// the worktree: the port is given to another one later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<PathBuf>,
}

/// Pages by workspace folder ([`AppState::key`]), the last visited first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BrowserHistory {
    workspaces: BTreeMap<String, Vec<Page>>,
}

impl BrowserHistory {
    /// Notes a visit in `worktree` of the workspace at `root`. A page visited before moves to the
    /// front. False when there was nothing to note.
    pub fn visit(&mut self, root: &Path, worktree: &Path, url: &str, title: &str) -> bool {
        let Some(url) = address_to_keep(url) else {
            return false;
        };
        let worktree = on_worktree_port(&url).then(|| worktree.to_path_buf());
        let page = Page { url, title: title.trim().to_string(), worktree };
        let pages = self.workspaces.entry(AppState::key(root)).or_default();
        if pages.first() == Some(&page) {
            return false;
        }
        pages.retain(|known| known.url != page.url);
        pages.insert(0, page);
        let mut per_site: BTreeMap<String, usize> = BTreeMap::new();
        pages.retain(|page| {
            let count = per_site.entry(site(&page.url).to_string()).or_default();
            *count += 1;
            *count <= MAX_PER_SITE
        });
        pages.truncate(MAX_PAGES);
        true
    }

    /// At most `max` pages to offer in `worktree`. Without a `query` the last page of each site
    /// comes first and then the others; with one, the pages that have all its words in their title
    /// or address.
    pub fn offer(&self, root: &Path, worktree: &Path, query: &str, max: usize) -> Vec<&Page> {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let pages = self.workspaces.get(&AppState::key(root)).map(Vec::as_slice).unwrap_or_default();
        let mut found: Vec<&Page> = pages
            .iter()
            .filter(|page| page.worktree.as_deref().is_none_or(|own| own == worktree))
            .filter(|page| {
                let text = format!("{} {}", page.title, page.url).to_lowercase();
                words.iter().all(|word| text.contains(word.as_str()))
            })
            .collect();
        if words.is_empty() {
            let mut seen = BTreeSet::new();
            let (mut first, others): (Vec<&Page>, Vec<&Page>) = found.into_iter().partition(|page| seen.insert(site(&page.url)));
            first.extend(others);
            found = first;
        }
        found.truncate(max);
        found
    }

    pub fn remove(&mut self, root: &Path, url: &str) {
        if let Some(pages) = self.workspaces.get_mut(&AppState::key(root)) {
            pages.retain(|page| page.url != url);
        }
    }

    /// Forgets every page of the workspace.
    pub fn clear(&mut self, root: &Path) {
        self.workspaces.remove(&AppState::key(root));
    }

    /// Forgets the pages on the ports of a worktree that is gone.
    pub fn forget_worktree(&mut self, worktree: &Path) {
        for pages in self.workspaces.values_mut() {
            pages.retain(|page| page.worktree.as_deref() != Some(worktree));
        }
    }
}

pub fn file() -> PathBuf {
    AppState::file().with_file_name("browser-history.json")
}

pub fn load() -> BrowserHistory {
    std::fs::read_to_string(file()).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

/// The folder is created by saving the app state, which always comes first.
pub fn save(history: &BrowserHistory) -> Result<(), String> {
    let text = serde_json::to_string(history).map_err(|e| e.to_string())?;
    crate::files::write_private(&file(), &text)
}

/// The address without its scheme and a closing slash, to show.
pub fn short_address(url: &str) -> &str {
    let rest = dev_server::split_scheme(url).map_or(url, |(_, rest)| rest);
    rest.strip_suffix('/').unwrap_or(rest)
}

/// Scheme, host and port of an address.
fn site(url: &str) -> &str {
    let start = url.find("://").map_or(0, |at| at + 3);
    let end = url[start..].find(['/', '?', '#']).map_or(url.len(), |at| start + at);
    &url[..end]
}

fn on_worktree_port(url: &str) -> bool {
    dev_server::local_port(url).is_some_and(isolate::is_worktree_port)
}

/// The address as it is kept: web pages only, without a name and password, and without a query or
/// fragment that logs someone in (a reset link, the way back from a login).
fn address_to_keep(url: &str) -> Option<String> {
    let (scheme, rest) = dev_server::split_scheme(url)?;
    if !["http", "https"].iter().any(|web| scheme.eq_ignore_ascii_case(web)) {
        return None;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    let host = authority.rsplit('@').next().unwrap_or(authority);
    if host.is_empty() {
        return None;
    }
    let (path, fragment) = path.split_once('#').map_or((path, None), |(path, fragment)| (path, Some(fragment)));
    let (path, query) = path.split_once('?').map_or((path, None), |(path, query)| (path, Some(query)));
    let mut kept = format!("{scheme}://{host}{path}");
    for (mark, part) in [('?', query), ('#', fragment)] {
        if let Some(part) = part.filter(|part| !holds_secret(part)) {
            kept.push(mark);
            kept.push_str(part);
        }
    }
    Some(kept)
}

fn holds_secret(part: &str) -> bool {
    part.split(['&', '?', ';']).filter_map(|pair| pair.split_once('=')).any(|(key, _)| {
        let key = key.to_lowercase();
        matches!(key.as_str(), "code" | "state" | "key" | "sig" | "jwt" | "otp" | "sid")
            || ["token", "secret", "passw", "signature", "session", "nonce", "api_key", "apikey", "samlre"].iter().any(|word| key.contains(word))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn urls(pages: Vec<&Page>) -> Vec<&str> {
        pages.into_iter().map(|page| page.url.as_str()).collect()
    }

    #[test]
    fn the_last_page_of_each_site_comes_first() {
        let (root, main) = (Path::new("/p/acme"), Path::new("/p/acme/main"));
        let mut history = BrowserHistory::default();
        assert!(history.visit(root, main, "http://localhost:3000/", "Acme"));
        for page in 0..100 {
            history.visit(root, main, &format!("https://cms.acme.test/entries/{page}"), "Entries");
        }
        assert_eq!(urls(history.offer(root, main, "", 3)), ["https://cms.acme.test/entries/99", "http://localhost:3000/", "https://cms.acme.test/entries/98"]);
        assert_eq!(history.offer(root, main, "", 500).len(), MAX_PER_SITE + 1);
        assert_eq!(urls(history.offer(root, main, "ENTRIES /97", 9)), ["https://cms.acme.test/entries/97"]);
        assert!(history.offer(Path::new("/p/other"), main, "", 9).is_empty());

        // again: to the front, once; the same page twice in a row is nothing new
        assert!(history.visit(root, main, "http://localhost:3000/", "Acme"));
        assert!(!history.visit(root, main, "http://localhost:3000/", "Acme"));
        assert_eq!(urls(history.offer(root, main, "", 1)), ["http://localhost:3000/"]);
        assert_eq!(history.offer(root, main, "localhost", 9).len(), 1);

        let text = serde_json::to_string(&history).unwrap();
        assert_eq!(serde_json::from_str::<BrowserHistory>(&text).unwrap(), history);

        history.remove(root, "http://localhost:3000/");
        assert!(history.offer(root, main, "localhost", 9).is_empty());
        history.clear(root);
        assert!(history.offer(root, main, "", 9).is_empty());
    }

    #[test]
    fn a_page_on_a_port_of_a_worktree_stays_with_it() {
        let (root, main, ticket) = (Path::new("/p/acme"), Path::new("/p/acme/main"), Path::new("/p/acme/LOGIN-42"));
        let mut history = BrowserHistory::default();
        history.visit(root, main, "http://localhost:3000/", "");
        history.visit(root, ticket, "http://localhost:20010/admin", "");
        history.visit(root, ticket, "https://acme.example:20010/", "");
        assert_eq!(history.offer(root, main, "", 9).len(), 2);
        assert_eq!(history.offer(root, ticket, "", 9).len(), 3);
        history.forget_worktree(ticket);
        assert_eq!(urls(history.offer(root, ticket, "", 9)), ["https://acme.example:20010/", "http://localhost:3000/"]);
    }

    #[test]
    fn only_web_pages_are_kept_and_no_secrets() {
        let kept = |url: &str| address_to_keep(url);
        for url in ["about:blank", "file:///a/b.pdf", "blob:http://x/1", "localhost:3000", "http:///x"] {
            assert_eq!(kept(url), None, "{url}");
        }
        for url in ["http://localhost:3000/wp-admin/post.php?post=1&action=edit", "https://x.test/#/content/2", "https://x.test"] {
            assert_eq!(kept(url).as_deref(), Some(url));
        }
        assert_eq!(kept("https://me:pw@x.test/a").as_deref(), Some("https://x.test/a"));
        assert_eq!(kept("https://x.test/reset?reset_token=abc&a=b#top").as_deref(), Some("https://x.test/reset#top"));
        assert_eq!(kept("https://x.test/back#access_token=abc").as_deref(), Some("https://x.test/back"));
        assert_eq!(kept("https://x.test/#/back?code=abc").as_deref(), Some("https://x.test/"));
    }

    #[test]
    fn an_address_is_shown_short() {
        assert_eq!(short_address("http://localhost:3000/"), "localhost:3000");
        assert_eq!(short_address("https://x.test/a?b=c"), "x.test/a?b=c");
    }
}
