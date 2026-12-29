//! What lets worktrees run next to each other: ports, settings and a database of their own.
//!
//! A new worktree gets a copy of main's `.env`, and with it main's ports and main's database. What a
//! repo has in `.workspace.json` changes that copy:
//!
//! ```json
//! "backend": {
//!   "env": { "APP_URL": "http://localhost:{port}", "FRONTEND_URL": "http://localhost:{port:frontend}" },
//!   "database": { "mode": "copy", "name": "acme_{name}" },
//!   "teardown": "docker compose down --volumes"
//! }
//! ```
//!
//! | place | for repo `backend` of worktree `LOGIN-42` |
//! |---|---|
//! | `{port}`, `{port+1}` … `{port+9}` | its ports |
//! | `{port:frontend}`, `{port:frontend+1}` | those of another repo of the worktree |
//! | `{host}`, `{host:frontend}` | `acme-login-42-backend`: its folder name for Herd and Valet |
//! | `{ticket}`, `{name}` | `LOGIN-42`, `login_42` |
//! | `{workspace}`, `{dir}` | `acme`, the folder of the worktree |
//!
//! A setting that needs another repo that is not in the worktree keeps the value of main, because
//! that repo is then used from main too.
//!
//! Which ports and databases a worktree got is written down with it in `.workspace.json`
//! (`ports`, `databases`); [`drop_databases`] drops only those. `main` is never changed.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::config::{self, DatabaseConfig, DatabaseMode, WorkspaceConfig, FILE_NAME};
use crate::database::{self, Client, Connection, Engine};
use crate::dotenv::{self, Env};
use crate::links;
use crate::model::MAIN;
use crate::ops::{Ctx, Log};

/// The ports a repo of a worktree gets, one after the other.
pub const PORTS_PER_REPO: u16 = 10;
/// Above what servers use by default, below what systems hand out themselves (Linux from 32768).
const FIRST_PORT: u16 = 20_000;
const BLOCKS: u16 = 1_000;

/// Whether `port` is one that worktrees get.
pub fn is_worktree_port(port: u16) -> bool {
    (FIRST_PORT..FIRST_PORT + BLOCKS * PORTS_PER_REPO).contains(&port)
}

/// Longer worktree names are cut, so the name of a database stays within what servers take.
const NAME_MAX: usize = 32;
/// Read by most tools in this order: the last one wins.
const ENV_FILES: [&str; 2] = [".env", ".env.local"];
/// Also set in the terminals of a worktree: most servers read a port only from there, and Docker
/// Compose then knows its project in every folder. No others: a variable that is set wins over the
/// one in a test suite's own settings, and tests would then empty the worktree's database.
pub(crate) const EXPORTED: [&str; 2] = ["PORT", "COMPOSE_PROJECT_NAME"];
const TEARDOWN_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// `LOGIN-42` as `login_42`: what every server takes as a name.
pub fn safe_name(text: &str) -> String {
    let mut out = links::clean(text).replace('-', "_");
    if out.len() > NAME_MAX {
        // told apart by a number made of the whole name
        let tail = format!("_{:06x}", hash(text) & 0xff_ffff);
        out.truncate(NAME_MAX - tail.len());
        out = out.trim_end_matches('_').to_string() + &tail;
    }
    out
}

/// FNV-1a: the same in every version of the app, unlike the hashes of std.
fn hash(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193))
}

/// The variable of a repo's port: `TANDOM_PORT_WEB_APP` for `web-app`.
fn port_variable(repo: &str) -> String {
    format!("TANDOM_PORT_{}", links::clean(repo).replace('-', "_").to_uppercase())
}

// ---------------------------------------------------------------------------------------------
// Filling in
// ---------------------------------------------------------------------------------------------

/// What the places in a setting stand for, for one repo of a worktree.
struct Places<'a> {
    ctx: &'a Ctx,
    ticket: &'a str,
    repo: &'a str,
    dir: &'a Path,
    ports: &'a [(String, u16)],
    /// The repos with a checkout in this worktree.
    repos: &'a [String],
}

impl Places<'_> {
    /// `text` filled in; `None` when it needs a repo that this worktree does not have.
    fn fill(&self, text: &str) -> Option<String> {
        let mut out = String::new();
        let mut rest = text;
        while let Some(start) = rest.find('{') {
            out.push_str(&rest[..start]);
            rest = &rest[start..];
            let Some(end) = rest.find('}') else {
                break;
            };
            match place(&rest[1..end]) {
                Some(place) => {
                    out.push_str(&self.value(place)?);
                    rest = &rest[end + 1..];
                }
                // a brace of the setting itself
                None => {
                    out.push('{');
                    rest = &rest[1..];
                }
            }
        }
        out.push_str(rest);
        Some(out)
    }

    fn value(&self, place: Place) -> Option<String> {
        let own = |repo: Option<&str>| {
            let repo = repo.unwrap_or(self.repo);
            self.repos.iter().any(|name| name == repo).then(|| repo.to_string())
        };
        Some(match place {
            Place::Ticket => self.ticket.to_string(),
            Place::Name => safe_name(self.ticket),
            Place::Workspace => safe_name(&self.ctx.cfg.name),
            Place::Dir => self.dir.to_string_lossy().into_owned(),
            Place::Port(repo, plus) => {
                let repo = own(repo)?;
                (self.ports.iter().find(|(name, _)| *name == repo)?.1 + plus).to_string()
            }
            Place::Host(repo) => {
                let repo = own(repo)?;
                if !links::enabled() || self.ctx.for_folder() {
                    return None;
                }
                links::link_name(&self.ctx.link_scope(), self.ticket, &repo)
            }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place<'a> {
    Ticket,
    Name,
    Workspace,
    Dir,
    Port(Option<&'a str>, u16),
    Host(Option<&'a str>),
}

/// What is between the braces, when it is one of ours.
fn place(text: &str) -> Option<Place<'_>> {
    match text {
        "ticket" => return Some(Place::Ticket),
        "name" => return Some(Place::Name),
        "workspace" => return Some(Place::Workspace),
        "dir" => return Some(Place::Dir),
        _ => {}
    }
    if let Some(rest) = text.strip_prefix("host") {
        return match rest.strip_prefix(':') {
            Some(repo) if !repo.is_empty() => Some(Place::Host(Some(repo))),
            _ => rest.is_empty().then_some(Place::Host(None)),
        };
    }
    let rest = text.strip_prefix("port")?;
    let (repo, plus) = match rest.rsplit_once('+') {
        Some((repo, plus)) => (repo, plus.parse::<u16>().ok().filter(|plus| *plus < PORTS_PER_REPO)?),
        None => (rest, 0),
    };
    match repo.strip_prefix(':') {
        Some(repo) if !repo.is_empty() => Some(Place::Port(Some(repo), plus)),
        _ => repo.is_empty().then_some(Place::Port(None, plus)),
    }
}

/// The places in `text`.
fn places(text: &str) -> Vec<Place<'_>> {
    text.match_indices('{').filter_map(|(at, _)| place(text[at + 1..].split('}').next()?)).collect()
}

/// Why `value` can not be what setting `key` gets in a new worktree, `repos` being the repos of the
/// workspace; *instant*.
pub fn check_setting(key: &str, value: &str, repos: &[String]) -> Result<(), String> {
    if !dotenv::is_key(key) {
        return Err(format!("{key:?} can not be the name of a setting: use letters, digits and '_'."));
    }
    for place in places(value) {
        if let Place::Port(Some(repo), _) | Place::Host(Some(repo)) = place {
            if !repos.iter().any(|name| name == repo) {
                return Err(format!("{key}: there is no repo called {repo}."));
            }
        }
    }
    // `{prot}` would otherwise end up in the file as it is
    for (at, _) in value.match_indices('{') {
        let word = value[at + 1..].split('}').next().unwrap_or_default();
        let near = ["port", "host", "name", "ticket", "workspace", "dir"].iter().any(|known| word.starts_with(known));
        if near && value[at..].contains('}') && place(word).is_none() {
            return Err(format!("{key}: {{{word}}} is not known. Ports go from {{port}} to {{port+{}}}.", PORTS_PER_REPO - 1));
        }
    }
    Ok(())
}

/// Why `name` can not be what the databases of new worktrees are called; *instant*.
pub fn check_database_name(name: &str) -> Result<(), String> {
    if !places(name).iter().any(|place| matches!(place, Place::Name)) {
        return Err("The database name needs {name} in it, or every worktree would get the same one.".into());
    }
    if places(name).iter().any(|place| !matches!(place, Place::Name | Place::Workspace)) {
        return Err("The database name can only have {name} and {workspace} in it.".into());
    }
    let longest = "x".repeat(NAME_MAX);
    database::check_name(&name.replace("{name}", &longest).replace("{workspace}", "x"))
}

// ---------------------------------------------------------------------------------------------
// Ports
// ---------------------------------------------------------------------------------------------

/// Whether a setting of a repo of this workspace has a port to fill in.
fn needs_ports(cfg: &WorkspaceConfig) -> bool {
    cfg.repos.iter().flat_map(|(_, repo)| repo.env.iter()).any(|(_, value)| places(value).iter().any(|place| matches!(place, Place::Port(..))))
}

/// The ports written down for worktree `ticket`, as (repo, first port).
fn ports(cfg: &WorkspaceConfig, ticket: &str) -> Vec<(String, u16)> {
    let saved = cfg.tickets.get(ticket).and_then(|ticket| ticket.get("ports")).and_then(Value::as_object);
    saved.into_iter().flatten().filter_map(|(repo, port)| Some((repo.clone(), u16::try_from(port.as_u64()?).ok()?))).collect()
}

/// Writes down ports for the repos of new worktree `ticket`, that no other worktree of the
/// workspace has and nothing listens on now. Does nothing when no setting asks for one.
pub(crate) fn reserve_ports(cfg: &mut WorkspaceConfig, root: &Path, ticket: &str, repos: &[String]) {
    if !needs_ports(cfg) {
        return;
    }
    let mut taken: Vec<u16> = cfg.tickets.keys().flat_map(|ticket| ports(cfg, ticket)).map(|(_, port)| port).collect();
    // Each workspace starts somewhere else, as it does not know the ports of the others.
    let start = (hash(&root.to_string_lossy()) % u32::from(BLOCKS)) as u16;
    let mut given = Map::new();
    for repo in repos {
        let free = (0..BLOCKS).map(|ix| FIRST_PORT + (start + ix) % BLOCKS * PORTS_PER_REPO).find(|port| !taken.contains(port) && is_free(*port));
        if let Some(port) = free {
            taken.push(port);
            given.insert(repo.clone(), port.into());
        }
    }
    cfg.tickets.entry(ticket.to_string()).insert("ports".into(), Value::Object(given));
}

/// Nothing listens on the ports from `first` on.
fn is_free(first: u16) -> bool {
    use std::net::{Ipv4Addr, Ipv6Addr, TcpListener};
    (first..first + PORTS_PER_REPO).all(|port| {
        let v6 = TcpListener::bind((Ipv6Addr::LOCALHOST, port));
        // no IPv6 on this computer says nothing about the port
        TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok() && !v6.is_err_and(|e| e.kind() == std::io::ErrorKind::AddrInUse)
    })
}

// ---------------------------------------------------------------------------------------------
// A new worktree
// ---------------------------------------------------------------------------------------------

/// The settings of the checkout at `dir`, as most tools read them.
pub(crate) fn read_env(dir: &Path) -> Env {
    ENV_FILES.iter().filter_map(|file| fs::read_to_string(dir.join(file)).ok()).fold(Env::default(), |env, text| env.then(&text))
}

/// A database that was made for a worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MadeDatabase {
    pub repo: String,
    pub engine: String,
    pub host: String,
    pub port: u16,
    pub name: String,
}

/// The databases written down for worktree `ticket`.
pub(crate) fn made(cfg: &WorkspaceConfig, ticket: &str) -> Vec<MadeDatabase> {
    let saved = cfg.tickets.get(ticket).and_then(|ticket| ticket.get("databases")).and_then(Value::as_array);
    saved.into_iter().flatten().filter_map(|made| serde_json::from_value(made.clone()).ok()).collect()
}

fn write_down(ctx: &Ctx, ticket: &str, change: impl FnOnce(&mut Vec<MadeDatabase>)) -> Result<(), String> {
    config::update(&ctx.config_file(), |cfg| {
        let mut all = made(cfg, ticket);
        change(&mut all);
        let entry = cfg.tickets.entry(ticket.to_string());
        if all.is_empty() {
            entry.remove("databases");
        } else {
            entry.insert("databases".into(), serde_json::to_value(&all).unwrap_or_default());
        }
        true
    })
    .map(|_| ())
}

/// The database a worktree of a repo gets instead of the one of main.
enum Own {
    /// On the server of main's.
    Server { main: Connection, name: String },
    /// A file in the worktree.
    File { main: Connection, from: PathBuf, to: PathBuf },
}

/// What a worktree of `repo` gets as its database; `None` when it uses main's. The error says why
/// it can not have one, although it is asked for.
fn own_database(places: &Places, main_dir: &Path, want: &DatabaseConfig) -> Result<Own, String> {
    let main = Connection::from_env(&read_env(main_dir)).ok_or("no database was found in the .env of main")?;
    if main.engine == Engine::Sqlite {
        let from = database::sqlite_file(&main.database, main_dir);
        let real = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| links::normalize(path));
        let Ok(inside) = real(&from).strip_prefix(real(main_dir)).map(Path::to_path_buf) else {
            return Err(format!("{} is not in the repo", from.display()));
        };
        return Ok(Own::File { main, from, to: places.dir.join(inside) });
    }
    if !main.is_local() {
        return Err(format!("the server {} is not on this computer", main.host));
    }
    let name = match want.name.as_deref().map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => places.fill(name).unwrap_or_default(),
        None => format!("{}_{}", main.database, safe_name(places.ticket)),
    };
    database::check_name(&name)?;
    if name == main.database {
        return Err(format!("{name} is the database of main"));
    }
    Ok(Own::Server { main, name })
}

/// The `.env` files of a worktree as they should be, starting from `read` (a file's text, when it
/// is there and git does not track it). Only files that change. The strings are settings that had
/// no file to go in.
fn new_files(settings: &[(String, String)], own: Option<&Own>, read: &dyn Fn(&str) -> Option<String>, ignored: &dyn Fn(&str) -> bool) -> (Vec<(&'static str, String)>, Vec<String>) {
    let mut files: Vec<(&'static str, Option<String>, Option<String>)> = ENV_FILES
        .into_iter()
        .filter(|file| ignored(file))
        .map(|file| {
            let text = read(file);
            (file, text.clone(), text)
        })
        .collect();
    let mut homeless = Vec::new();
    match own {
        Some(Own::Server { main, name }) => {
            for text in files.iter_mut().filter_map(|(_, _, text)| text.as_mut()) {
                *text = database::rename_in(text, main, name);
            }
        }
        // a relative path leads into the worktree already
        Some(Own::File { main, to, .. }) if Path::new(&main.database).is_absolute() => {
            for text in files.iter_mut().filter_map(|(_, _, text)| text.as_mut()) {
                *text = database::rename_in(text, main, &to.to_string_lossy());
            }
        }
        _ => {}
    }
    for (key, value) in settings {
        let mut done = false;
        for text in files.iter_mut().filter_map(|(_, _, text)| text.as_mut()).filter(|text| dotenv::has(text, key)) {
            *text = dotenv::set(text, key, value);
            done = true;
        }
        if done {
            continue;
        }
        // to a file that is there, else to a new one; `.env.local` when git tracks `.env`
        let at = files.iter().position(|(_, _, text)| text.is_some()).unwrap_or(0);
        match files.get_mut(at) {
            Some((_, _, text)) => *text = Some(dotenv::set(text.as_deref().unwrap_or_default(), key, value)),
            None => homeless.push(key.clone()),
        }
    }
    let changed = files.into_iter().filter(|(_, was, now)| was != now).filter_map(|(file, _, now)| Some((file, now?))).collect();
    (changed, homeless)
}

fn is_ignored(dir: &Path, file: &str) -> bool {
    // a file that git tracks is not ignored, whatever .gitignore says
    crate::git::run(dir, &["check-ignore", "-q", "--", file]).ok()
}

/// Writes next to the file and moves it over: when it is a link (to main's, say), the link is
/// replaced and what it leads to stays as it is. Keeps the permissions, as there are secrets in it.
fn write_env(path: &Path, text: &str) -> Result<(), String> {
    let write = || -> std::io::Result<()> {
        use std::io::Write as _;
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
        let mode = fs::metadata(path).map_or(0o600, |meta| meta.permissions().mode() & 0o777);
        let new = path.with_file_name(".env.tandom-new");
        let _ = fs::remove_file(&new);
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
        file.write_all(text.as_bytes())?;
        fs::set_permissions(&new, fs::Permissions::from_mode(mode))?;
        fs::rename(&new, path).inspect_err(|_| {
            let _ = fs::remove_file(&new);
        })
    };
    write().map_err(|e| format!("could not write {}: {e}", path.display()))
}

/// The settings of a worktree of `places.repo`, filled in.
fn filled(places: &Places) -> Vec<(String, String)> {
    let Some(repo) = places.ctx.repo_config(places.repo) else {
        return Vec::new();
    };
    repo.env.iter().filter(|(key, _)| dotenv::is_key(key)).filter_map(|(key, value)| Some((key.clone(), places.fill(value)?))).collect()
}

/// *blocking*. Gives new worktree `ticket` (its files are copied, its ports written down) its own
/// settings and databases. `repos` are the ones with a checkout in it. What goes wrong is a warning.
/// The settings are written before the database is made: when that fails they lead to one that is
/// not there, and nothing that runs in the worktree can touch the one of main.
pub(crate) fn prepare(ctx: &Ctx, ticket: &str, repos: &[String], log: &mut dyn Log) {
    let ports = ports(&ctx.cfg, ticket);
    for repo in repos {
        let (dir, main_dir) = (ctx.repo_dir(ticket, repo), ctx.main_repo_dir(repo));
        let places = Places { ctx, ticket, repo, dir: &dir, ports: &ports, repos };
        let want = ctx.repo_config(repo).and_then(|config| config.database.clone());
        let own = match want.as_ref().map(|want| own_database(&places, &main_dir, want)) {
            Some(Ok(own)) => Some(own),
            Some(Err(e)) => {
                let setup = if ctx.repo_config(repo).is_some_and(|config| config.setup.is_some()) { ", so its setup command does not run" } else { "" };
                log.warn(&format!("{repo}: no database of its own, it uses the one of main{setup} ({e})"));
                None
            }
            None => None,
        };
        let settings = filled(&places);
        if settings.is_empty() && own.is_none() {
            continue;
        }
        log.step(&format!("{repo}: writing its own settings"));
        let read = |file: &str| fs::read_to_string(dir.join(file)).ok();
        let (files, homeless) = new_files(&settings, own.as_ref(), &read, &|file| is_ignored(&dir, file));
        let mut written = true;
        for (file, text) in &files {
            if let Err(e) = write_env(&dir.join(file), text) {
                log.warn(&format!("{repo}: {e}"));
                written = false;
            }
        }
        if !homeless.is_empty() {
            log.warn(&format!("{repo}: {} not set, because git does not ignore .env or .env.local", homeless.join(", ")));
        }
        let (Some(own), Some(want)) = (own, want) else {
            continue;
        };
        if !written {
            continue;
        }
        if let Err(e) = make_database(ctx, ticket, repo, &dir, &own, want.mode, log) {
            log.warn(&format!("{repo}: {e}"));
        }
    }
}

fn make_database(ctx: &Ctx, ticket: &str, repo: &str, dir: &Path, own: &Own, mode: DatabaseMode, log: &mut dyn Log) -> Result<(), String> {
    match own {
        Own::File { from, to, .. } => {
            if to.exists() {
                return Ok(()); // git has it, or it was in the copy list
            }
            log.step(&format!("{repo}: making its database"));
            if mode == DatabaseMode::Copy && from.is_file() { database::copy_sqlite(from, to) } else { database::new_sqlite(to) }
        }
        Own::Server { main, name } => {
            // what the worktree really reads, whoever wrote it
            let leads_to = Connection::from_env(&read_env(dir)).map(|now| now.database);
            if leads_to.as_deref() != Some(name) {
                return Err(format!("its settings do not lead to {name}, so that database was not made"));
            }
            let failed = |e: String| format!("the database {name} was not made: {e}");
            let client = Client::connect(main).map_err(failed)?;
            if client.exists(name) {
                log.warn(&format!("{repo}: there is a database {name} already. It is used as it is, and stays when the worktree is finished."));
                return Ok(());
            }
            if mode == DatabaseMode::Copy {
                client.can_copy().map_err(failed)?;
            }
            log.step(&format!("{repo}: making the database {name}"));
            client.create(name, &main.database).map_err(failed)?;
            let entry = MadeDatabase { repo: repo.into(), engine: main.engine.id().into(), host: main.host.clone(), port: main.port, name: name.clone() };
            if let Err(e) = write_down(ctx, ticket, |all| all.push(entry)) {
                log.warn(&format!("{repo}: {name} has to be dropped by hand later ({e})"));
            }
            if mode == DatabaseMode::Copy {
                log.step(&format!("{repo}: copying {} to {name}", main.database));
                match client.copy(&main.database, name) {
                    Ok(None) => {}
                    Ok(Some(note)) => log.warn(&format!("{repo}: {name}: {note}")),
                    Err(e) => return Err(format!("{} could not be copied to {name}, which may be empty: {e}", main.database)),
                }
            }
            Ok(())
        }
    }
}

/// `repo` was to get a database of its own in this worktree, but its settings lead to main's.
pub(crate) fn uses_mains_database_after_all(ctx: &Ctx, ticket: &str, repo: &str) -> bool {
    if ctx.repo_config(repo).is_none_or(|config| config.database.is_none()) {
        return false;
    }
    let (dir, main_dir) = (ctx.repo_dir(ticket, repo), ctx.main_repo_dir(repo));
    match (Connection::from_env(&read_env(&dir)), Connection::from_env(&read_env(&main_dir))) {
        (Some(own), Some(main)) if main.engine == Engine::Sqlite => {
            own.engine == main.engine && fs::canonicalize(database::sqlite_file(&own.database, &dir)).ok() == fs::canonicalize(database::sqlite_file(&main.database, &main_dir)).ok()
        }
        (Some(own), Some(main)) => own.database == main.database && own.same_server(main.engine.id(), &main.host, main.port),
        _ => false,
    }
}

/// Whether `file` of a worktree has only what [`prepare`] made of main's: nothing is lost with it.
pub(crate) fn is_unchanged(ctx: &Ctx, ticket: &str, repos: &[String], repo: &str, file: &str) -> bool {
    let Some(file) = ENV_FILES.into_iter().find(|known| *known == file) else {
        return false;
    };
    let (dir, main_dir, ports) = (ctx.repo_dir(ticket, repo), ctx.main_repo_dir(repo), ports(&ctx.cfg, ticket));
    let places = Places { ctx, ticket, repo, dir: &dir, ports: &ports, repos };
    let own = ctx.repo_config(repo).and_then(|config| config.database.as_ref()).and_then(|want| own_database(&places, &main_dir, want).ok());
    let read = |file: &str| fs::read_to_string(main_dir.join(file)).ok();
    let (files, _) = new_files(&filled(&places), own.as_ref(), &read, &|file| is_ignored(&dir, file));
    let made = files.into_iter().find(|(name, _)| *name == file).map(|(_, text)| text);
    made.is_some() && made == fs::read_to_string(dir.join(file)).ok()
}

/// *blocking* (a second or so). Whether worktrees of `repo` can get a database of their own on main's
/// server, with `copy` a copy of main's: how big main's is, in bytes, or why not.
pub fn try_database(ws: &crate::model::Workspace, repo: &str, copy: bool) -> Result<Option<u64>, String> {
    let ctx = crate::ops::load_ctx(&ws.tickets_root).map_err(|e| if ws.folder { String::new() } else { e });
    let main_dir = match &ctx {
        Ok(ctx) => ctx.main_repo_dir(repo),
        // a plain folder without worktrees so far
        Err(e) if e.is_empty() => ws.root.clone(),
        Err(e) => return Err(e.clone()),
    };
    let main = Connection::from_env(&read_env(&main_dir)).ok_or("no database was found in the .env of main")?;
    if main.engine == Engine::Sqlite {
        return Ok(fs::metadata(database::sqlite_file(&main.database, &main_dir)).ok().map(|file| file.len()));
    }
    let client = Client::connect(&main)?;
    if copy {
        client.can_copy()?;
    }
    if !client.exists(&main.database) {
        return Err(format!("there is no database {} on {}", main.database, main.server()));
    }
    Ok(client.size(&main.database))
}

/// What a new worktree called `key` gets for itself, a line per repo in `repos`, for the dialog that
/// makes it; *instant* (reads small files).
pub fn preview(ws: &crate::model::Workspace, key: &str, repos: &[String]) -> Vec<String> {
    let Ok(ctx) = crate::ops::load_ctx(&ws.tickets_root) else {
        return Vec::new();
    };
    let ticket = crate::model::ticket_folder_name(key);
    let mut lines = Vec::new();
    for repo in repos {
        let Some(config) = ctx.repo_config(repo) else {
            continue;
        };
        let mut parts = Vec::new();
        if config.env.iter().any(|(_, value)| places(value).iter().any(|place| matches!(place, Place::Port(..)))) {
            parts.push("its own ports".to_string());
        } else if config.env.iter().next().is_some() {
            parts.push("its own settings".to_string());
        }
        if let Some(want) = &config.database {
            let dir = ctx.repo_dir(&ticket, repo);
            let places = Places { ctx: &ctx, ticket: &ticket, repo, dir: &dir, ports: &[], repos };
            let what = if want.mode == DatabaseMode::Copy { "a copy of" } else { "an empty database next to" };
            match own_database(&places, &ctx.main_repo_dir(repo), want) {
                Ok(Own::Server { main, name }) => parts.push(format!("the database {name} ({what} {})", main.database)),
                Ok(Own::File { .. }) => parts.push(if want.mode == DatabaseMode::Copy { "a copy of the SQLite database" } else { "an empty SQLite database" }.into()),
                Err(e) => parts.push(format!("the database of main ({e})")),
            }
        }
        if !parts.is_empty() {
            lines.push(format!("{repo} gets {}", parts.join(" and ")));
        }
    }
    lines
}

// ---------------------------------------------------------------------------------------------
// While it is there
// ---------------------------------------------------------------------------------------------

/// The variables for a terminal, a test run or an agent that starts in `dir`: which worktree it is,
/// and its ports. Empty outside a worktree, and in `main`. Reads a small file.
pub fn variables(dir: &Path) -> Vec<(String, String)> {
    let Some((ctx, ticket, repo)) = locate(dir) else {
        return Vec::new();
    };
    let mut out = vec![
        ("TANDOM_WORKTREE".to_string(), ticket.clone()),
        ("TANDOM_NAME".to_string(), safe_name(&ticket)),
        ("TANDOM_WORKSPACE".to_string(), safe_name(&ctx.cfg.name)),
    ];
    let ports = ports(&ctx.cfg, &ticket);
    out.extend(ports.iter().map(|(repo, port)| (port_variable(repo), port.to_string())));
    let Some(repo) = repo else {
        return out;
    };
    out.extend(ports.iter().find(|(name, _)| *name == repo).map(|(_, port)| ("TANDOM_PORT".to_string(), port.to_string())));
    let own_dir = ctx.repo_dir(&ticket, &repo);
    let own = ctx.repo_config(&repo).map(|config| &config.env);
    if EXPORTED.iter().any(|key| own.is_some_and(|env| env.get(key).is_some())) {
        // from the file: the user may have changed it there since
        let env = read_env(&own_dir);
        out.extend(EXPORTED.iter().filter(|key| own.is_some_and(|env| env.get(key).is_some())).filter_map(|key| Some((key.to_string(), env.filled(key)?))));
    }
    out
}

/// The worktree `dir` is in, and its repo when it is in one.
fn locate(dir: &Path) -> Option<(Ctx, String, Option<String>)> {
    let dir = links::normalize(dir);
    let root = dir.ancestors().skip(1).find(|root| root.join(FILE_NAME).is_file())?;
    let mut inside = dir.strip_prefix(root).ok()?.components().map(|part| part.as_os_str().to_string_lossy().into_owned());
    let ticket = inside.next()?;
    let ctx = crate::ops::load_ctx(root).ok()?;
    if ticket.eq_ignore_ascii_case(MAIN) || ctx.cfg.tickets.get(&ticket).is_none() {
        return None;
    }
    let repo = if ctx.single_repo { Some(ctx.single_repo_name()) } else { inside.next() };
    Some((ctx, ticket, repo))
}

/// What an agent that works in worktree `dir` has to know about it; `None` when it has nothing of
/// its own.
pub fn for_agent(dir: &Path) -> Option<String> {
    let (ctx, ticket, _) = locate(dir)?;
    let ports = ports(&ctx.cfg, &ticket);
    let databases = made(&ctx.cfg, &ticket);
    if ports.is_empty() && databases.is_empty() {
        return None;
    }
    let mut lines = vec![format!("Worktree {ticket} runs next to others on this computer, so it has its own settings in the .env files of its repos. Keep to them:")];
    for (repo, port) in &ports {
        lines.push(format!(
            "- {repo}: its servers use the ports {port} to {}, {port} for the main one. In a terminal tab of the repo that is $TANDOM_PORT. A server that does not read its port from .env (Vite, for example) needs it as an argument: --port {port}.",
            port + PORTS_PER_REPO - 1
        ));
    }
    for made in &databases {
        lines.push(format!("- {}: its database is {}, a separate one for this worktree. Never change another database.", made.repo, made.name));
    }
    Some(lines.join("\n"))
}

// ---------------------------------------------------------------------------------------------
// Finishing
// ---------------------------------------------------------------------------------------------

/// Runs the `teardown` command of `repo` in its worktree. `None`: it has none. The error has the
/// end of what it said.
pub(crate) fn teardown(ctx: &Ctx, ticket: &str, repo: &str) -> Option<Result<(), String>> {
    let command = teardown_command(ctx, repo)?;
    let dir = ctx.repo_dir(ticket, repo);
    let mut shell = crate::env::command("/bin/sh");
    shell.current_dir(&dir).arg("-c").arg(format!("exec 2>&1\n{command}")).env("NO_COLOR", "1").envs(variables(&dir));
    let done = match crate::proc::run(shell, None, TEARDOWN_TIMEOUT) {
        Ok(done) => done,
        Err(e) => return Some(Err(e.to_string())),
    };
    if done.ok() {
        return Some(Ok(()));
    }
    let said = crate::dev_server::strip_ansi(&done.out());
    let last = said.lines().map(str::trim).rfind(|line| !line.is_empty()).unwrap_or("it gave no reason").to_string();
    Some(Err(if done.status.is_none() { format!("it was stopped after {} minutes", TEARDOWN_TIMEOUT.as_secs() / 60) } else { last }))
}

pub(crate) fn teardown_command(ctx: &Ctx, repo: &str) -> Option<String> {
    ctx.repo_config(repo)?.teardown.as_deref().map(str::trim).filter(|command| !command.is_empty()).map(str::to_string)
}

/// Drops the databases that were made for worktree `ticket`. Gives a line for each: `Err` for one
/// that is still there.
///
/// Only a database that was written down when Tandom made it, on the server main uses now, and
/// never the one main uses.
pub(crate) fn drop_databases(ctx: &Ctx, ticket: &str) -> Vec<Result<String, String>> {
    made(&ctx.cfg, ticket)
        .into_iter()
        .map(|made| {
            let kept = |why: String| format!("{}: the database {} was not removed: {why}", made.repo, made.name);
            let main = Connection::from_env(&read_env(&ctx.main_repo_dir(&made.repo))).ok_or_else(|| kept("the .env of main has no login for it".into()))?;
            if !main.same_server(&made.engine, &made.host, made.port) {
                return Err(kept(format!("it is on {}:{}, and main now uses another server", made.host, made.port)));
            }
            Client::connect(&main).and_then(|client| client.drop_database(&made.name)).map_err(kept)?;
            // the worktree may stay when something else is in its folder
            let _ = write_down(ctx, ticket, |all| all.retain(|other| *other != made));
            Ok(format!("{}: removed the database {}", made.repo, made.name))
        })
        .collect()
}

/// What finishing a worktree does besides removing it, for the dialog.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FinishPlan {
    pub databases: Vec<MadeDatabase>,
    /// As (repo, command).
    pub teardowns: Vec<(String, String)>,
}

/// *blocking* (reads a few files).
pub fn finish_plan(ticket: &crate::model::Ticket) -> FinishPlan {
    let Some(ctx) = links::normalize(&ticket.dir).parent().and_then(|root| crate::ops::load_ctx(root).ok()).filter(|_| !ticket.is_main) else {
        return FinishPlan::default();
    };
    let teardowns = ticket
        .repos
        .iter()
        .filter(|repo| repo.kind == crate::model::RepoKind::Worktree)
        .filter_map(|repo| Some((repo.name.clone(), teardown_command(&ctx, &repo.name)?)))
        .collect();
    FinishPlan { databases: made(&ctx.cfg, &ticket.name), teardowns }
}

#[cfg(test)]
#[path = "isolate_tests.rs"]
mod tests;
