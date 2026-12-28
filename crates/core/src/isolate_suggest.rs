//! What a repo needs so that its worktrees can run next to each other (`isolate.rs`), worked out from
//! its files: the ports in its `.env`, what starts its server, Docker Compose, its database. Only a
//! proposal: the user sees it, changes it and saves it, or not.

use std::path::Path;
use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde_json::Value;

use crate::config::{DatabaseConfig, DatabaseMode};
use crate::database::{self, Connection, Engine};
use crate::dotenv::Env;
use crate::isolate::{self, check_database_name, PORTS_PER_REPO};
use crate::links;
use crate::model::{Workspace, MAIN};

/// One setting of a repo that a new worktree gets another value for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
    pub key: String,
    /// With places to fill in: `http://localhost:{port}`.
    pub value: String,
    /// What main has; `None` when it does not have it.
    pub main: Option<String>,
    /// Saved, or proposed while nothing is saved yet.
    pub on: bool,
}

/// The database of a repo.
#[derive(Debug, Clone, PartialEq)]
pub struct DatabasePlan {
    /// "MySQL on 127.0.0.1:3306", or "SQLite".
    pub server: String,
    /// The name of main's, or its file.
    pub main: String,
    /// A file: it needs no name of its own.
    pub file: bool,
    /// What a new one is called when nothing else is saved, with places to fill in.
    pub name: String,
    pub saved: Option<DatabaseConfig>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RepoPlan {
    pub repo: String,
    pub settings: Vec<Setting>,
    pub database: Option<DatabasePlan>,
    pub teardown: String,
    /// What the user has to know or do, one sentence or two each.
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plans {
    pub repos: Vec<RepoPlan>,
    /// The workspace has this saved already; otherwise all of it is a proposal.
    pub saved: bool,
}

impl Plans {
    /// One line on what new worktrees get now. What is only proposed does not count.
    pub fn summary(&self) -> String {
        let settings = || self.repos.iter().flat_map(|repo| &repo.settings);
        let databases: Vec<Option<DatabaseMode>> =
            self.repos.iter().filter_map(|repo| Some(repo.database.as_ref()?.saved.as_ref().map(|saved| saved.mode))).collect();
        let on: Vec<&Setting> = settings().filter(|setting| self.saved && setting.on).collect();
        let own = match on.as_slice() {
            [] => None,
            on if on.iter().any(|setting| setting.value.contains("{port")) => Some("Own ports"),
            _ => Some("Own settings"),
        };
        let database = match databases.as_slice() {
            [] => None,
            [first, rest @ ..] if rest.iter().all(|mode| mode == first) => first.map(|mode| match mode {
                DatabaseMode::New => "a new, empty database",
                DatabaseMode::Copy => "a copy of main's database",
            }),
            _ => Some("a database of their own for some repos"),
        };
        match (own, database) {
            (Some(own), Some(database)) => format!("{own} and {database}."),
            (Some(own), None) if databases.is_empty() => format!("{own}."),
            (Some(own), None) => format!("{own}, and main's database."),
            (None, Some(database)) if settings().next().is_none() => format!("{}{}.", database[..1].to_uppercase(), &database[1..]),
            (None, Some(database)) => format!("Main's ports, and {database}."),
            (None, None) => match (settings().next().is_some(), !databases.is_empty()) {
                (true, true) => "New worktrees share main's ports and database.",
                (true, false) => "New worktrees share main's ports.",
                (false, true) => "New worktrees share main's database.",
                (false, false) => "No ports or databases found.",
            }
            .into(),
        }
    }
}

/// What starts the server of a repo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Server {
    name: &'static str,
    port: u16,
    /// The setting it reads its port from; `None`: it needs an argument.
    reads: Option<&'static str>,
}

/// What is known about a repo in main.
struct Found {
    repo: String,
    env: Env,
    /// The ports it uses in main; the place in the list is what is added to `{port}`.
    ports: Vec<u16>,
    server: Option<Server>,
    compose: Option<Compose>,
    /// Its folder name for Herd and Valet.
    host: Option<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Compose {
    file: &'static str,
    /// Ports set through a variable, as (variable, port in main).
    ports: Vec<(String, u16)>,
    /// Ports written as a number.
    fixed: Vec<u16>,
}

/// *blocking* (reads files). The plan of each repo of `ws`.
pub fn plans(ws: &Workspace) -> Plans {
    let names = crate::api::main_repos(ws);
    let saved = crate::ops::isolation(&ws.tickets_root, &names);
    let has_saved = saved.iter().any(|(_, isolation)| *isolation != Default::default());
    let main = ws.tickets.iter().find(|ticket| ticket.is_main);
    let scope = links::LinkScope { root: &ws.root, name: &ws.name, single_repo: ws.single_repo };
    let found: Vec<Found> = main
        .into_iter()
        .flat_map(|main| &main.repos)
        .map(|repo| {
            let host = (links::enabled() && !ws.folder).then(|| links::link_name(&scope, MAIN, &repo.name));
            look(&repo.name, &repo.dir, host)
        })
        .collect();
    let repos = found
        .iter()
        .zip(saved)
        .map(|(repo, (_, saved))| {
            let mut plan = propose(repo, &found);
            for setting in &mut plan.settings {
                setting.on = !has_saved;
            }
            for (key, value) in saved.env {
                let main = shown(&repo.env, &key);
                let setting = Setting { key: key.clone(), value, main, on: true };
                match plan.settings.iter_mut().find(|setting| setting.key == key) {
                    Some(proposed) => *proposed = setting,
                    None => plan.settings.push(setting),
                }
            }
            if has_saved {
                plan.teardown = saved.teardown;
            }
            if let Some(database) = &mut plan.database {
                database.saved = saved.database;
            }
            plan
        })
        .collect();
    Plans { repos, saved: has_saved }
}

/// The value of `key` in main, without a login that is in it.
fn shown(env: &Env, key: &str) -> Option<String> {
    let value = env.get(key)?;
    Some(if value.contains('@') { "…".into() } else { value })
}

fn look(repo: &str, dir: &Path, host: Option<String>) -> Found {
    let env = isolate::read_env(dir);
    let compose = compose(dir, &env);
    let server = server(dir, &env);
    let number = |key: &str| env.filled(key).and_then(|value| value.parse::<u16>().ok()).filter(|port| *port > 0);
    let mut ports: Vec<u16> = Vec::new();
    let composed = compose.iter().flat_map(|compose| &compose.ports);
    let own = ["PORT", "SERVER_PORT", "APP_PORT"].into_iter().filter_map(number);
    // the main one first: `{port}` is it
    for port in own.chain(server.map(|server| server.port)).chain(composed.map(|(_, port)| *port)) {
        if !ports.contains(&port) && ports.len() < usize::from(PORTS_PER_REPO) {
            ports.push(port);
        }
    }
    Found { repo: repo.to_string(), env, ports, server, compose, host }
}

/// Settings of a server, by the package that starts it; the first that is there counts.
const PACKAGES: &[(&str, Server)] = &[
    ("next", Server { name: "Next.js", port: 3000, reads: Some("PORT") }),
    ("nuxt", Server { name: "Nuxt", port: 3000, reads: Some("PORT") }),
    ("react-scripts", Server { name: "Create React App", port: 3000, reads: Some("PORT") }),
    ("@angular/core", Server { name: "Angular", port: 4200, reads: None }),
    ("astro", Server { name: "Astro", port: 4321, reads: None }),
    ("@vue/cli-service", Server { name: "Vue CLI", port: 8080, reads: Some("PORT") }),
    ("vite", Server { name: "Vite", port: 5173, reads: None }),
    ("@nestjs/core", Server { name: "Nest", port: 3000, reads: Some("PORT") }),
    ("express", Server { name: "Express", port: 3000, reads: Some("PORT") }),
    ("fastify", Server { name: "Fastify", port: 3000, reads: Some("PORT") }),
];

static SCRIPT_PORT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:--port[= ]|\s-p[= ]?|\bPORT=)(\d{2,5})\b").unwrap());
static CONFIG_PORT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bport\s*:\s*(\d{2,5})\b").unwrap());

fn server(dir: &Path, env: &Env) -> Option<Server> {
    if dir.join("artisan").is_file() {
        // Herd, Valet and Docker serve it without `artisan serve`
        let url = env.filled("APP_URL").unwrap_or_default();
        let port = local_port(&url);
        let served = port.is_some() || url.is_empty() || BARE_URL.is_match(&url);
        let sail = ["compose.yaml", "compose.yml", "docker-compose.yaml", "docker-compose.yml"].iter().any(|file| dir.join(file).is_file());
        return (served && !sail).then(|| Server { name: "Laravel", port: port.unwrap_or(8000), reads: Some("SERVER_PORT") });
    }
    let read = |file: &str| std::fs::read_to_string(dir.join(file)).ok();
    if let Some(package) = read("package.json").and_then(|text| serde_json::from_str::<Value>(&text).ok()) {
        let uses = |name: &str| ["dependencies", "devDependencies"].iter().any(|part| package.get(part).and_then(|all| all.get(name)).is_some());
        let mut server = PACKAGES.iter().find(|(name, _)| uses(name)).map(|(_, server)| *server)?;
        let scripts = ["dev", "start", "serve"].iter().filter_map(|name| package.get("scripts")?.get(name)?.as_str());
        let config = ["vite.config.ts", "vite.config.js", "vite.config.mts", "vite.config.mjs", "astro.config.mjs", "astro.config.ts"].into_iter().find_map(read).unwrap_or_default();
        let in_script = scripts.filter_map(|script| SCRIPT_PORT.captures(script)).next();
        if server.reads.is_none() && config.contains("PORT") {
            server.reads = Some("PORT");
        }
        // an argument wins over what is in the settings
        if in_script.is_some() {
            server.reads = None;
        }
        if let Some(port) = in_script.or_else(|| CONFIG_PORT.captures(&config)).and_then(|found| found[1].parse().ok()) {
            server.port = port;
        }
        return Some(server);
    }
    if read("Gemfile").is_some_and(|text| text.contains("rails")) {
        return Some(Server { name: "Rails", port: 3000, reads: Some("PORT") });
    }
    dir.join("manage.py").is_file().then_some(Server { name: "Django", port: 8000, reads: None })
}

static VARIABLE_PORT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"^\s*(?:-|published:)\s*["']?(?:[\d.]+:)?\$\{?([A-Za-z_][A-Za-z0-9_]*)(?::?-(\d+))?\}?["']?(?::|\s*$)"#).unwrap());
static FIXED_PORT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^\s*(?:-\s*["']?(?:\d+\.\d+\.\d+\.\d+:)?(\d{2,5}):\d{2,5}(?:/tcp)?["']?|published:\s*["']?(\d{2,5})["']?)\s*(?:#.*)?$"#).unwrap());

fn compose(dir: &Path, env: &Env) -> Option<Compose> {
    let (file, text) = ["compose.yaml", "compose.yml", "docker-compose.yaml", "docker-compose.yml"]
        .into_iter()
        .find_map(|file| Some((file, std::fs::read_to_string(dir.join(file)).ok()?)))?;
    let mut found = Compose { file, ..Compose::default() };
    for line in text.lines() {
        if let Some(port) = VARIABLE_PORT.captures(line) {
            let main = env.filled(&port[1]).or_else(|| port.get(2).map(|port| port.as_str().to_string())).and_then(|port| port.parse().ok());
            // a volume can be a variable too: only one that is a number is a port
            if let Some(main) = main.filter(|_| !found.ports.iter().any(|(name, _)| *name == port[1])) {
                found.ports.push((port[1].to_string(), main));
            }
        } else if let Some(port) = FIXED_PORT.captures(line).and_then(|port| port.get(1).or(port.get(2))?.as_str().parse().ok()) {
            found.fixed.push(port);
        }
    }
    Some(found)
}

static LOCAL_PORT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(localhost|127\.0\.0\.1|0\.0\.0\.0):(\d{2,5})\b").unwrap());
/// An address without a port, so with the default one.
static BARE_URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(https?://(?:localhost|127\.0\.0\.1))(/|,|;|\s|$)").unwrap());
static TEST_HOST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b([a-z0-9][a-z0-9-]*)\.test\b").unwrap());

fn local_port(text: &str) -> Option<u16> {
    LOCAL_PORT.captures(text)?[2].parse().ok()
}

/// `{port}` for the first port of `repo` itself, `{port:other+1}` for the second of another.
fn port_place(port: u16, repo: &Found, all: &[Found]) -> Option<String> {
    let of = |found: &Found| found.ports.iter().position(|own| *own == port);
    let plus = |ix: usize| if ix == 0 { String::new() } else { format!("+{ix}") };
    if let Some(ix) = of(repo) {
        return Some(format!("{{port{}}}", plus(ix)));
    }
    all.iter().find_map(|other| Some(format!("{{port:{}{}}}", other.repo, plus(of(other)?))))
}

/// `value` with the ports and hosts of the repos in it replaced by their places; `None` when there
/// are none.
fn with_places(value: &str, repo: &Found, all: &[Found]) -> Option<String> {
    let ported = LOCAL_PORT.replace_all(value, |found: &Captures| match found[2].parse().ok().and_then(|port| port_place(port, repo, all)) {
        Some(place) => format!("{}:{place}", &found[1]),
        None => found[0].to_string(),
    });
    // `http://localhost` of a repo that `artisan serve` or Docker serves
    let bare = BARE_URL.replace_all(&ported, |found: &Captures| {
        let place = port_place(80, repo, all).or_else(|| repo.server.filter(|server| server.name == "Laravel").map(|_| "{port}".into()));
        match place {
            Some(place) => format!("{}:{place}{}", &found[1], &found[2]),
            None => found[0].to_string(),
        }
    });
    let hosted = TEST_HOST.replace_all(&bare, |found: &Captures| {
        let owner = all.iter().find(|other| other.host.as_deref().is_some_and(|host| host.eq_ignore_ascii_case(&found[1])));
        match owner {
            Some(owner) if owner.repo == repo.repo => "{host}.test".to_string(),
            Some(owner) => format!("{{host:{}}}.test", owner.repo),
            None => found[0].to_string(),
        }
    });
    (hosted != value).then(|| hosted.into_owned())
}

fn propose(repo: &Found, all: &[Found]) -> RepoPlan {
    let mut plan = RepoPlan { repo: repo.repo.clone(), ..RepoPlan::default() };
    let add = |plan: &mut RepoPlan, key: &str, value: String| {
        if !plan.settings.iter().any(|setting| setting.key == key) {
            plan.settings.push(Setting { key: key.to_string(), value, main: shown(&repo.env, key), on: true });
        }
    };
    let composed = |port: u16| repo.compose.as_ref().is_some_and(|compose| compose.ports.iter().any(|(_, main)| *main == port));
    if repo.compose.is_some() {
        // without it, the project is called after the folder: the same in every worktree
        add(&mut plan, "COMPOSE_PROJECT_NAME", format!("{{workspace}}_{{name}}_{}", isolate::safe_name(&repo.repo)));
    }
    if let Some(key) = repo.server.and_then(|server| server.reads) {
        add(&mut plan, key, "{port}".into());
    }
    for (key, port) in repo.compose.iter().flat_map(|compose| &compose.ports) {
        if let Some(place) = port_place(*port, repo, all) {
            add(&mut plan, key, place);
        }
    }
    for key in repo.env.keys() {
        let Some(value) = repo.env.filled(key).filter(|value| value.len() < 500) else {
            continue;
        };
        let database = key.starts_with("DB_") || key.starts_with("REDIS_") || key.starts_with("MAIL_");
        let place = match value.parse::<u16>() {
            Ok(port) if key.ends_with("PORT") && repo.ports.contains(&port) && (!database || composed(port)) => port_place(port, repo, all),
            Ok(_) => None,
            // a login stays in the .env
            Err(_) if value.contains('@') => None,
            Err(_) => with_places(&value, repo, all),
        };
        if let Some(value) = place {
            add(&mut plan, key, value);
        }
    }
    if let Some(server) = repo.server.filter(|server| server.reads.is_none()) {
        // for its config to read, and so that there is a $TANDOM_PORT
        add(&mut plan, "PORT", "{port}".into());
        plan.notes.push(format!("{} does not read its port from .env. Start it with --port $TANDOM_PORT, or have its config use process.env.PORT.", server.name));
        if server.name == "Django" {
            plan.notes.pop();
            plan.notes.push("Django does not read its port from .env. Start it with: python manage.py runserver $TANDOM_PORT".into());
        }
    }
    if let Some(compose) = &repo.compose {
        plan.teardown = "docker compose -p \"${COMPOSE_PROJECT_NAME:?}\" down --volumes".into();
        if !compose.fixed.is_empty() {
            let ports: Vec<String> = compose.fixed.iter().map(u16::to_string).collect();
            plan.notes.push(format!(
                "{} has a fixed port ({}), which only one worktree can use at a time. Write it as \"${{APP_PORT:-{}}}:…\" to give each its own.",
                compose.file,
                ports.join(", "),
                ports[0]
            ));
        }
    }
    match Connection::from_env(&repo.env) {
        Some(main) if main.engine != Engine::Sqlite && repo.compose.is_some() && (!main.is_local() || composed(main.port)) => {
            plan.notes.push("The database runs in Docker Compose, so each worktree gets its own, empty at first.".into());
        }
        Some(main) if !main.is_local() => plan.notes.push(format!("The database server {} is not on this computer, so worktrees keep sharing its database.", main.host)),
        Some(main) => {
            let file = main.engine == Engine::Sqlite;
            let name = [format!("{}_{{name}}", main.database), format!("{}_{{name}}", isolate::safe_name(&main.database)), "{workspace}_{name}".to_string()]
                .into_iter()
                .find(|name| check_database_name(name).is_ok())
                .unwrap_or_default();
            let server = if file { "SQLite".into() } else { main.server() };
            plan.database = Some(DatabasePlan { server, main: main.database.clone(), file, name, saved: None });
        }
        None => {}
    }
    debug_assert!(plan.database.as_ref().is_none_or(|database| database.file || database::check_name(&database.name.replace("{name}", "x").replace("{workspace}", "x")).is_ok()));
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{RepoKind, Ticket, TicketRepo};
    use crate::test_support::write;

    /// A workspace with these repos in main, each with its files.
    fn workspace(repos: &[(&str, &[(&str, &str)])]) -> (tempfile::TempDir, Workspace) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("acme");
        write(&root.join(crate::config::FILE_NAME), r#"{"name":"acme","repos":{}}"#);
        let mut list = Vec::new();
        for (name, files) in repos {
            let dir = root.join(MAIN).join(name);
            std::fs::create_dir_all(&dir).unwrap();
            for (file, text) in *files {
                write(&dir.join(file), text);
            }
            list.push(TicketRepo { name: name.to_string(), dir, kind: RepoKind::Worktree });
        }
        let main = Ticket { name: MAIN.into(), dir: root.join(MAIN), is_main: true, repos: list };
        let ws = Workspace { name: "acme".into(), root: root.clone(), single_repo: false, folder: false, tickets_root: root, tickets: vec![main], issue_url: None };
        (tmp, ws)
    }

    fn settings(plan: &RepoPlan) -> Vec<String> {
        plan.settings.iter().map(|setting| format!("{}={}", setting.key, setting.value)).collect()
    }

    #[test]
    fn a_backend_and_a_frontend_that_know_each_other() {
        let (_tmp, ws) = workspace(&[
            (
                "backend",
                &[
                    ("artisan", ""),
                    (".env", "APP_NAME=Acme\nAPP_URL=http://localhost:8000\nFRONTEND_URL=http://localhost:5173\nSANCTUM_STATEFUL_DOMAINS=localhost:5173,127.0.0.1:5173,localhost:9999\nDB_CONNECTION=mysql\nDB_HOST=127.0.0.1\nDB_PORT=3306\nDB_DATABASE=acme\nREDIS_PORT=6379\n"),
                ],
            ),
            ("frontend", &[("package.json", r#"{"scripts":{"dev":"vite"},"devDependencies":{"vite":"^7"}}"#), (".env", "VITE_API_URL=http://localhost:8000/api\nVITE_TOKEN=x\n")]),
        ]);
        let all = plans(&ws);
        assert!(!all.saved);
        assert_eq!(
            settings(&all.repos[0]),
            [
                "SERVER_PORT={port}",
                "APP_URL=http://localhost:{port}",
                "FRONTEND_URL=http://localhost:{port:frontend}",
                "SANCTUM_STATEFUL_DOMAINS=localhost:{port:frontend},127.0.0.1:{port:frontend},localhost:9999",
            ]
        );
        let database = all.repos[0].database.as_ref().unwrap();
        assert_eq!((database.server.as_str(), database.name.as_str(), database.file), ("MySQL on 127.0.0.1:3306", "acme_{name}", false));
        assert_eq!(settings(&all.repos[1]), ["VITE_API_URL=http://localhost:{port:backend}/api", "PORT={port}"]);
        assert!(all.repos[1].notes[0].starts_with("Vite does not read"));
        for plan in &all.repos {
            for setting in &plan.settings {
                crate::isolate::check_setting(&setting.key, &setting.value, &["backend".into(), "frontend".into()]).unwrap();
            }
        }
    }

    #[test]
    fn the_summary_says_what_is_saved_and_not_what_is_proposed() {
        let setting = |value: &str, on| Setting { key: "APP_URL".into(), value: value.into(), main: None, on };
        let plan = |settings: Vec<Setting>, database: Option<Option<DatabaseMode>>| RepoPlan {
            settings,
            database: database.map(|mode| DatabasePlan {
                server: "SQLite".into(),
                main: "acme".into(),
                file: true,
                name: String::new(),
                saved: mode.map(|mode| DatabaseConfig { mode, name: None }),
            }),
            ..Default::default()
        };
        let says = |saved, repos| Plans { repos, saved }.summary();
        let port = |on| vec![setting("http://localhost:{port}", on)];
        let (new, copy) = (Some(Some(DatabaseMode::New)), Some(Some(DatabaseMode::Copy)));
        assert_eq!(says(false, vec![plan(vec![], None)]), "No ports or databases found.");
        assert_eq!(says(false, vec![plan(port(true), Some(None))]), "New worktrees share main's ports and database.");
        assert_eq!(says(false, vec![plan(port(true), None)]), "New worktrees share main's ports.");
        assert_eq!(says(false, vec![plan(vec![], Some(None))]), "New worktrees share main's database.");
        assert_eq!(says(true, vec![plan(port(true), copy)]), "Own ports and a copy of main's database.");
        assert_eq!(says(true, vec![plan(port(true), Some(None))]), "Own ports, and main's database.");
        assert_eq!(says(true, vec![plan(port(false), new)]), "Main's ports, and a new, empty database.");
        assert_eq!(says(true, vec![plan(vec![], new)]), "A new, empty database.");
        assert_eq!(says(true, vec![plan(vec![setting("https://{host}.test", true)], None)]), "Own settings.");
        assert_eq!(says(true, vec![plan(port(true), new), plan(vec![], Some(None))]), "Own ports and a database of their own for some repos.");
    }

    #[test]
    fn sites_of_herd_and_valet() {
        let (_tmp, ws) = workspace(&[
            ("backend", &[("artisan", ""), (".env", "APP_URL=https://acme-backend.test\nSESSION_DOMAIN=.acme-backend.test\nSHOP=https://other.test\n")]),
            ("site", &[(".env", "API=https://acme-backend.test/api\n")]),
        ]);
        let all = plans(&ws);
        assert_eq!(settings(&all.repos[0]), ["APP_URL=https://{host}.test", "SESSION_DOMAIN=.{host}.test"]);
        assert_eq!(settings(&all.repos[1]), ["API=https://{host:backend}.test/api"]);
    }

    #[test]
    fn docker_compose() {
        let compose = "services:\n  app:\n    ports:\n      - '${APP_PORT:-80}:80'\n      - \"8443:443\"\n    volumes:\n      - '.:/var/www'\n  mysql:\n    ports:\n      - '${FORWARD_DB_PORT:-3306}:3306'\n";
        let (_tmp, ws) = workspace(&[("api", &[("artisan", ""), ("compose.yaml", compose), (".env", "APP_URL=http://localhost\nDB_HOST=mysql\nDB_CONNECTION=mysql\nDB_DATABASE=a\n")])]);
        let plan = &plans(&ws).repos[0];
        assert_eq!(settings(plan), ["COMPOSE_PROJECT_NAME={workspace}_{name}_api", "APP_PORT={port}", "FORWARD_DB_PORT={port+1}", "APP_URL=http://localhost:{port}"]);
        assert!(plan.database.is_none());
        assert!(plan.teardown.contains("${COMPOSE_PROJECT_NAME:?}"), "never the project that is called after the folder");
        assert!(plan.notes.iter().any(|note| note.contains("8443")) && plan.notes.iter().any(|note| note.contains("Docker Compose, so")), "{:?}", plan.notes);

        // the app runs outside, its database inside
        let (_tmp, ws) = workspace(&[("api", &[("compose.yml", "    ports:\n      - ${DB_PORT}:5432\n"), (".env", "PORT=4000\nDB_HOST=localhost\nDB_PORT=5432\nDB_NAME=a\n")])]);
        let plan = &plans(&ws).repos[0];
        assert_eq!(settings(plan), ["COMPOSE_PROJECT_NAME={workspace}_{name}_api", "DB_PORT={port+1}", "PORT={port}"]);
        assert!(plan.database.is_none());
    }

    #[test]
    fn other_servers() {
        let one = |files: &[(&str, &str)]| {
            let (_tmp, ws) = workspace(&[("app", files)]);
            plans(&ws).repos.remove(0)
        };
        assert_eq!(settings(&one(&[("package.json", r#"{"dependencies":{"next":"15"}}"#)])), ["PORT={port}"]);
        let plan = one(&[("package.json", r#"{"dependencies":{"next":"15"},"scripts":{"dev":"next dev -p 3100"}}"#), (".env", "NEXT_PUBLIC_URL=http://localhost:3100\n")]);
        assert_eq!(settings(&plan), ["NEXT_PUBLIC_URL=http://localhost:{port}", "PORT={port}"]);
        assert_eq!(plan.notes.len(), 1, "the argument in the script wins");
        let plan = one(&[("package.json", r#"{"devDependencies":{"vite":"7"}}"#), ("vite.config.ts", "server: { port: Number(process.env.PORT) || 5174 }")]);
        assert_eq!((settings(&plan), plan.notes.len()), (vec!["PORT={port}".to_string()], 0));
        assert!(one(&[("manage.py", "")]).notes[0].contains("runserver $TANDOM_PORT"));
        // nothing that is known: nothing proposed
        assert_eq!(one(&[("README.md", "x"), (".env", "KEY=1\nURL=http://localhost:9000\n")]), RepoPlan { repo: "app".into(), ..RepoPlan::default() });
        let far = one(&[(".env", "DATABASE_URL=postgres://u:secret@db.example.com/a\n")]);
        assert!(far.database.is_none() && far.notes[0].contains("db.example.com"));
    }

    #[test]
    fn logins_are_never_proposed() {
        let (_tmp, ws) = workspace(&[("app", &[("package.json", r#"{"dependencies":{"express":"5"}}"#), (".env", "PORT=3000\nHOOK=http://jan:secret@localhost:3000/x\nDATABASE_URL=mysql://root:secret@localhost/shop\n")])]);
        assert!(!format!("{:?}", plans(&ws)).contains("secret"));
    }

    #[test]
    fn what_is_saved_wins() {
        let (_tmp, ws) = workspace(&[("app", &[("package.json", r#"{"dependencies":{"express":"5"}}"#), (".env", "PORT=3000\nURL=http://localhost:3000\nDB_PORT=3306\nDB_DATABASE=shop\n")])]);
        let database = DatabaseConfig { mode: crate::config::DatabaseMode::Copy, name: Some("s_{name}".into()) };
        let isolation = crate::ops::Isolation { env: vec![("PORT".into(), "{port+2}".into()), ("X".into(), "1".into())], database: Some(database.clone()), teardown: "make down".into() };
        crate::api::set_isolation(&ws, &[("app".into(), isolation)]).unwrap();
        let all = plans(&ws);
        assert!(all.saved);
        let rows: Vec<_> = all.repos[0].settings.iter().map(|s| (s.key.as_str(), s.value.as_str(), s.on)).collect();
        assert_eq!(rows, [("PORT", "{port+2}", true), ("URL", "http://localhost:{port}", false), ("X", "1", true)]);
        assert_eq!(all.repos[0].database.as_ref().unwrap().saved, Some(database));
        assert_eq!(all.repos[0].teardown, "make down");
    }
}
