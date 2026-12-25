//! A database per worktree: finding the one a repo uses in its `.env`, making an empty one or a copy
//! next to it on the same server, and dropping that again.
//!
//! No server is started and no driver is built in: the server's own command line programs do the work
//! ([`Client`]), from wherever they are installed, or inside the container the server runs in.
//!
//! What keeps the data of others safe:
//! - only a server on this computer is used ([`Connection::is_local`]);
//! - a database is made with a plain `CREATE DATABASE`, which fails when there is one: nothing is
//!   ever written into a database that was there;
//! - a copy is read from the source with the dump program, which only reads;
//! - what is dropped is up to `isolate.rs`: only what it made and wrote down.
//!
//! Passwords go to the programs in their environment, never in their arguments, which every user
//! of the computer can see.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::dotenv::{self, Env};

/// The longest name both servers take. Postgres cuts a longer one off without a word, which
/// could make it the name of another database.
const LONGEST_NAME: usize = 63;
const TIMEOUT: Duration = Duration::from_secs(60);
const COPY_TIMEOUT: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    MySql,
    Postgres,
    Sqlite,
}

impl Engine {
    pub fn label(self) -> &'static str {
        match self {
            Engine::MySql => "MySQL",
            Engine::Postgres => "Postgres",
            Engine::Sqlite => "SQLite",
        }
    }

    /// As it is written down in `.workspace.json`.
    pub fn id(self) -> &'static str {
        match self {
            Engine::MySql => "mysql",
            Engine::Postgres => "postgres",
            Engine::Sqlite => "sqlite",
        }
    }

    fn default_port(self) -> u16 {
        if self == Engine::Postgres { 5432 } else { 3306 }
    }

    /// `mysql`, `mariadb`, `pgsql`, `postgresql`, `postgresql+asyncpg`, `sqlite3`, …
    fn named(name: &str) -> Option<Engine> {
        let name = name.trim().to_ascii_lowercase();
        let name = name.rsplit('.').next().unwrap_or_default().split('+').next().unwrap_or_default();
        match name {
            "mysql" | "mysql2" | "mariadb" | "mysqli" => Some(Engine::MySql),
            "pgsql" | "postgres" | "postgresql" | "pg" => Some(Engine::Postgres),
            "sqlite" | "sqlite3" | "better-sqlite3" => Some(Engine::Sqlite),
            _ => None,
        }
    }
}

/// The database a repo uses, from its `.env`.
#[derive(Clone, PartialEq, Eq)]
pub struct Connection {
    pub engine: Engine,
    pub host: String,
    pub port: u16,
    user: String,
    password: String,
    /// Its name, or for SQLite the file as it is written in the setting.
    pub database: String,
}

// by hand: the password must not end up in a log
impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {} on {}:{}", self.engine.label(), self.database, self.host, self.port)
    }
}

/// Settings that hold a whole address. The first one that is a database counts.
const URL_KEYS: &[&str] = &["DATABASE_URL", "DB_URL", "POSTGRES_URL", "MYSQL_URL", "DATABASE_URI", "DB_URI", "DIRECT_URL"];
const NAME_KEYS: &[&str] = &["DB_DATABASE", "DB_NAME", "DATABASE_NAME", "MYSQL_DATABASE", "POSTGRES_DB", "PGDATABASE"];
const ENGINE_KEYS: &[&str] = &["DB_CONNECTION", "DB_ENGINE", "DB_DRIVER", "DB_CLIENT", "DB_TYPE", "DATABASE_DRIVER"];
const HOST_KEYS: &[&str] = &["DB_HOST", "DATABASE_HOST", "MYSQL_HOST", "POSTGRES_HOST", "PGHOST"];
const PORT_KEYS: &[&str] = &["DB_PORT", "DATABASE_PORT", "MYSQL_PORT", "POSTGRES_PORT", "PGPORT"];
const USER_KEYS: &[&str] = &["DB_USERNAME", "DB_USER", "DATABASE_USER", "MYSQL_USER", "POSTGRES_USER", "PGUSER"];
const PASSWORD_KEYS: &[&str] = &["DB_PASSWORD", "DB_PASS", "DATABASE_PASSWORD", "MYSQL_PASSWORD", "POSTGRES_PASSWORD", "PGPASSWORD"];

impl Connection {
    /// The database the settings in `env` lead to; `None` when there is none to be found.
    pub fn from_env(env: &Env) -> Option<Connection> {
        if let Some(found) = URL_KEYS.iter().find_map(|key| Connection::from_url(&env.filled(key)?)) {
            return Some(found);
        }
        let first = |keys: &[&str]| keys.iter().find_map(|key| env.filled(key));
        let has_any = |prefix: &str| env.keys().iter().any(|key| key.starts_with(prefix));
        let port = first(PORT_KEYS).and_then(|port| port.parse::<u16>().ok());
        let engine = match first(ENGINE_KEYS) {
            Some(name) => Engine::named(&name)?,
            None => match port {
                Some(5432) => Engine::Postgres,
                Some(3306) => Engine::MySql,
                _ if has_any("POSTGRES_") || has_any("PG") => Engine::Postgres,
                _ if has_any("MYSQL_") => Engine::MySql,
                _ => return None,
            },
        };
        let database = match first(NAME_KEYS) {
            Some(name) => name,
            // Laravel's own default
            None if engine == Engine::Sqlite => "database/database.sqlite".into(),
            None => return None,
        };
        Some(Connection {
            engine,
            host: first(HOST_KEYS).unwrap_or_else(|| "127.0.0.1".into()),
            port: port.unwrap_or(engine.default_port()),
            user: first(USER_KEYS).unwrap_or_else(|| if engine == Engine::Postgres { "postgres" } else { "root" }.into()),
            password: PASSWORD_KEYS.iter().find_map(|key| env.get(key)).unwrap_or_default(),
            database,
        })
    }

    /// `mysql://user:password@host:3306/name?x=y`, `sqlite:///abs/file.db`, `file:./dev.db`.
    fn from_url(url: &str) -> Option<Connection> {
        let (scheme, rest) = url.split_once(':')?;
        let at = name_in_url(url)?;
        let raw = &url[at];
        if scheme == "file" || Engine::named(scheme) == Some(Engine::Sqlite) {
            // in memory: nothing to copy
            let database = (!raw.is_empty() && raw != ":memory:").then(|| raw.to_string())?;
            return Some(Connection { engine: Engine::Sqlite, host: String::new(), port: 0, user: String::new(), password: String::new(), database });
        }
        let engine = Engine::named(scheme)?;
        let server = rest.strip_prefix("//")?.split(['/', '?', '#']).next()?;
        let (login, address) = server.rsplit_once('@').unwrap_or(("", server));
        let (user, password) = login.split_once(':').unwrap_or((login, ""));
        let (host, port) = match address.rsplit_once(':') {
            Some((host, port)) if !port.contains(']') => (host, port.parse().ok()?),
            _ => (address, engine.default_port()),
        };
        let user = decode(user);
        Some(Connection {
            engine,
            host: if host.is_empty() { "127.0.0.1".into() } else { host.trim_matches(['[', ']']).to_string() },
            port,
            user: if user.is_empty() { if engine == Engine::Postgres { "postgres".into() } else { "root".into() } } else { user },
            password: decode(password),
            database: (!raw.is_empty()).then(|| decode(raw))?,
        })
    }

    /// The server runs on this computer (or the database is a file on it).
    pub fn is_local(&self) -> bool {
        self.engine == Engine::Sqlite || is_local_host(&self.host) || self.host.starts_with('/')
    }

    /// The same server, whatever it is called.
    pub fn same_server(&self, engine: &str, host: &str, port: u16) -> bool {
        self.engine.id() == engine && self.port == port && (self.host == host || (self.is_local() && is_local_host(host)))
    }

    /// "MySQL on 127.0.0.1:3306".
    pub fn server(&self) -> String {
        format!("{} on {}:{}", self.engine.label(), self.host, self.port)
    }
}

pub fn is_local_host(host: &str) -> bool {
    let host = host.trim().trim_matches(['[', ']']).to_ascii_lowercase();
    host == "localhost" || host == "::1" || host.ends_with(".localhost") || host.parse::<std::net::Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
}

/// Where the name of the database stands in the address `url` (empty: it has none).
fn name_in_url(url: &str) -> Option<std::ops::Range<usize>> {
    let (scheme, rest) = url.split_once(':')?;
    let end = url.find(['?', '#']).unwrap_or(url.len());
    let start = scheme.len() + 1;
    if scheme == "file" || Engine::named(scheme) == Some(Engine::Sqlite) {
        // sqlite:///x is the file x or /x, depending on who reads it; see `sqlite_file`
        let slashes = if rest.starts_with("//") { 2 } else { 0 };
        return Some((start + slashes).min(end)..end);
    }
    Engine::named(scheme)?;
    let server = start + rest.strip_prefix("//").map(|_| 2)?;
    let from = url[server..end].find('/').map_or(end, |slash| server + slash + 1);
    Some(from..end)
}

/// `text` (a `.env`) with every setting that leads to database `from` leading to `to` instead.
/// The other databases in it stay as they are.
pub fn rename_in(text: &str, from: &Connection, to: &str) -> String {
    let env = Env::parse(text);
    let mut out = text.to_string();
    for key in env.keys() {
        let Some(value) = env.filled(key) else {
            continue;
        };
        if NAME_KEYS.contains(&key) && value == from.database {
            out = dotenv::set(&out, key, to);
        } else if let Some(found) = Connection::from_url(&value).filter(|found| {
            found.engine == from.engine && found.database == from.database && found.port == from.port && (found.host == from.host || (found.is_local() && from.is_local()))
        }) {
            let at = name_in_url(&value).unwrap_or_default();
            // a file's path is not encoded, a name we made has nothing to encode
            debug_assert!(found.engine == Engine::Sqlite || check_name(to).is_ok());
            out = dotenv::set(&out, key, &format!("{}{to}{}", &value[..at.start], &value[at.end..]));
        }
    }
    out
}

/// `%40` as `@`.
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut ix = 0;
    while ix < bytes.len() {
        let hex = (bytes[ix] == b'%').then(|| text.get(ix + 1..ix + 3)).flatten().and_then(|hex| u8::from_str_radix(hex, 16).ok());
        out.push(hex.unwrap_or(bytes[ix]));
        ix += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether a database can get this name. Strict, as it also goes into SQL and into `.env` files.
pub fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err(format!("{name:?} can not be the name of a database: use letters, digits, '_' and '-'."));
    }
    if name.len() > LONGEST_NAME {
        return Err(format!("{name} is too long for the name of a database (at most {LONGEST_NAME} characters)."));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// SQLite
// ---------------------------------------------------------------------------------------------

/// The file of SQLite database `setting` of the checkout at `dir`: as an absolute path, or from the
/// top of the repo or (Prisma) from its `prisma/` folder. The one that exists, else the first guess.
pub fn sqlite_file(setting: &str, dir: &Path) -> PathBuf {
    let path = Path::new(setting);
    let relative = setting.trim_start_matches('/');
    let mut guesses = vec![dir.join("prisma").join(relative), dir.join(relative)];
    if path.is_absolute() {
        guesses = vec![path.to_path_buf(), dir.join(relative)];
    }
    guesses.iter().find(|file| file.is_file()).unwrap_or(&guesses[if path.is_absolute() { 0 } else { 1 }]).clone()
}

/// Makes `to` a copy of the SQLite database `from`, also while a program has it open.
pub fn copy_sqlite(from: &Path, to: &Path) -> Result<(), String> {
    make_parent(to)?;
    if let Some(program) = crate::env::find("sqlite3") {
        let mut command = crate::env::command(program);
        command.arg(from).arg(format!("VACUUM INTO '{}'", to.to_string_lossy().replace('\'', "''")));
        if crate::proc::run(command, None, COPY_TIMEOUT).is_ok_and(|done| done.ok()) {
            return Ok(());
        }
        let _ = std::fs::remove_file(to);
    }
    std::fs::copy(from, to).map_err(|e| format!("could not copy {}: {e}", from.display()))?;
    // what is not in the main file yet
    for more in ["-wal", "-shm"] {
        if beside(from, more).is_file() {
            std::fs::copy(beside(from, more), beside(to, more)).map_err(|e| format!("could not copy {}: {e}", from.display()))?;
        }
    }
    Ok(())
}

/// An empty file is an empty SQLite database.
pub fn new_sqlite(to: &Path) -> Result<(), String> {
    make_parent(to)?;
    std::fs::OpenOptions::new().write(true).create_new(true).open(to).map(|_| ()).map_err(|e| format!("could not make {}: {e}", to.display()))
}

fn make_parent(file: &Path) -> Result<(), String> {
    let parent = file.parent().unwrap_or(Path::new("/"));
    std::fs::create_dir_all(parent).map_err(|e| format!("could not make {}: {e}", parent.display()))
}

/// The file next to `file` whose name has `more` behind it.
fn beside(file: &Path, more: &str) -> PathBuf {
    let mut name = file.as_os_str().to_os_string();
    name.push(more);
    name.into()
}

// ---------------------------------------------------------------------------------------------
// The programs of the servers
// ---------------------------------------------------------------------------------------------

/// Where the programs of a server are.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Place {
    Folder(PathBuf),
    /// In this Docker container, which has the server's port.
    Container { docker: PathBuf, id: String },
}

/// The programs that work with the server of a [`Connection`]: they could log in.
pub struct Client {
    to: Connection,
    place: Place,
    /// `mysql` and `mysqldump`, or what MariaDB calls them, or `psql` and `pg_dump`.
    query: &'static str,
    dump: &'static str,
    /// Why these programs can not copy a database of this server, although they can log in.
    too_old: Option<String>,
}

impl Client {
    /// *blocking*. Looks for programs that can log in to the server of `to`. The error says what
    /// is missing, or what the server answered.
    pub fn connect(to: &Connection) -> Result<Client, String> {
        if to.engine == Engine::Sqlite {
            return Err("SQLite has no server".into());
        }
        if !to.is_local() {
            return Err(format!("{} is not on this computer", to.host));
        }
        // before anything else: with no server, every program would only say so in its own words
        if !to.host.starts_with('/') && !reachable(&to.host, to.port) {
            return Err(format!("no {} server answers on {}:{}", to.engine.label(), to.host, to.port));
        }
        let mut refused: Option<String> = None;
        let mut working: Vec<(Client, String)> = Vec::new();
        for (place, query, dump) in places(to.engine).into_iter().chain(containers(to)) {
            let client = Client { to: to.clone(), place, query, dump, too_old: None };
            let version = if to.engine == Engine::Postgres { "SHOW server_version" } else { "SELECT VERSION()" };
            match client.ask(version) {
                Ok(version) if to.engine == Engine::Postgres => working.push((client, version)),
                Ok(_) => return Ok(client),
                Err(e) => refused = refused.or(Some(e)),
            }
        }
        // pg_dump refuses a server that is newer, and an older one writes what the server knows
        let best = working.into_iter().min_by_key(|(client, server)| {
            let (server, own) = (major(server), client.dump_version());
            (own < server, own.abs_diff(server))
        });
        if let Some((mut client, server)) = best {
            let own = client.dump_version();
            if own < major(&server) {
                client.too_old = Some(format!("the server is Postgres {}, and the newest pg_dump on this computer is version {own}, which can not read it", major(&server)));
            }
            return Ok(client);
        }
        Err(refused.unwrap_or_else(|| {
            let (engine, programs) = match to.engine {
                Engine::Postgres => ("Postgres", "psql and pg_dump"),
                _ => ("MySQL", "mysql and mysqldump"),
            };
            format!("the {engine} programs {programs} were not found on this computer")
        }))
    }

    fn dump_version(&self) -> u32 {
        let mut command = self.command(self.dump);
        command.arg("--version");
        // "pg_dump (PostgreSQL) 18.6"
        let said = crate::proc::run(command, None, TIMEOUT).map(|done| done.out()).unwrap_or_default();
        said.split(") ").nth(1).map_or(0, major)
    }

    /// Makes the empty database `name`, with the character set of `like`. Fails when there is one.
    pub fn create(&self, name: &str, like: &str) -> Result<(), String> {
        check_name(name)?;
        let id = self.quoted(name);
        if self.to.engine == Engine::Postgres {
            let kind = self.ask(&format!(
                "SELECT pg_encoding_to_char(encoding) || '|' || datcollate || '|' || datctype FROM pg_database WHERE datname = {}",
                self.literal(like)
            ));
            if let Some([encoding, collate, ctype]) = kind.ok().and_then(|kind| <[String; 3]>::try_from(kind.split('|').map(|part| self.literal(part)).collect::<Vec<_>>()).ok()) {
                let done = self.ask(&format!("CREATE DATABASE {id} TEMPLATE template0 ENCODING {encoding} LC_COLLATE {collate} LC_CTYPE {ctype}"));
                match done {
                    Ok(_) => return Ok(()),
                    Err(e) if self.exists(name) => return Err(e),
                    // these can not be set on every server; its own defaults then
                    Err(_) => {}
                }
            }
            return self.ask(&format!("CREATE DATABASE {id}")).map(|_| ());
        }
        let kind = self.ask(&format!(
            "SELECT CONCAT(DEFAULT_CHARACTER_SET_NAME, ' ', DEFAULT_COLLATION_NAME) FROM information_schema.SCHEMATA WHERE SCHEMA_NAME = {}",
            self.literal(like)
        ));
        let word = |text: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        let set = kind.ok().and_then(|kind| {
            let (charset, collation) = kind.split_once(' ')?;
            (word(charset) && word(collation)).then(|| format!(" CHARACTER SET {charset} COLLATE {collation}"))
        });
        self.ask(&format!("CREATE DATABASE {id}{}", set.unwrap_or_default())).map(|_| ())
    }

    pub fn exists(&self, name: &str) -> bool {
        let sql = match self.to.engine {
            Engine::Postgres => format!("SELECT 1 FROM pg_database WHERE datname = {}", self.literal(name)),
            _ => format!("SELECT 1 FROM information_schema.SCHEMATA WHERE SCHEMA_NAME = {}", self.literal(name)),
        };
        self.ask(&sql).is_ok_and(|answer| answer.trim() == "1")
    }

    /// How much is in database `name`, in bytes.
    pub fn size(&self, name: &str) -> Option<u64> {
        let name = self.literal(name);
        let sql = match self.to.engine {
            Engine::Postgres => format!("SELECT pg_database_size({name})"),
            _ => format!("SELECT COALESCE(ROUND(SUM(data_length + index_length)), 0) FROM information_schema.TABLES WHERE table_schema = {name}"),
        };
        self.ask(&sql).ok()?.parse().ok()
    }

    /// Whether [`Self::copy`] can work; to ask before making a database for it.
    pub fn can_copy(&self) -> Result<(), String> {
        self.too_old.clone().map_or(Ok(()), Err)
    }

    /// Fills the empty database `into` with everything in `from`. The text is about parts that could
    /// not be copied; an error: it is not a copy.
    pub fn copy(&self, from: &str, into: &str) -> Result<Option<String>, String> {
        self.can_copy()?;
        if from.starts_with('-') {
            return Err(format!("{from} is not the name of a database"));
        }
        let mut dump = self.command(self.dump);
        let mut load = self.command(self.query);
        if self.to.engine == Engine::Postgres {
            self.login(&mut dump);
            dump.args(["--no-owner", "--no-privileges", "--dbname"]).arg(from);
            self.login(&mut load);
            load.args(["-X", "-q", "--dbname"]).arg(into);
        } else {
            self.login(&mut dump);
            // a consistent copy without locking anyone out; without `--databases` there is no `USE`
            // in it, so it can only go where it is loaded
            dump.args(["--single-transaction", "--quick", "--routines", "--no-tablespaces"]);
            if !self.is_mariadb() {
                // the statistics can not be read from an older server
                dump.args(["--set-gtid-purged=OFF", "--column-statistics=0"]);
            }
            dump.arg(from);
            self.login(&mut load);
            load.arg(into);
        }
        let (dumped, loaded) = pipe(dump, load)?;
        if !dumped.0 {
            return Err(first_error(&dumped.1));
        }
        if !loaded.0 {
            return Err(first_error(&loaded.1));
        }
        // psql goes on after an error. A setting that this server does not know is no loss.
        let errors: Vec<&str> = loaded.1.lines().filter(|line| line.contains("ERROR:") && !line.contains("unrecognized configuration parameter")).collect();
        Ok((!errors.is_empty()).then(|| format!("{} of its parts could not be copied, first: {}", errors.len(), first_error(errors[0]))))
    }

    /// Drops the database `name`, also while a program is connected to it.
    pub fn drop_database(&self, name: &str) -> Result<(), String> {
        check_name(name)?;
        if name == self.to.database {
            return Err("that is the database of main".into());
        }
        let id = self.quoted(name);
        if self.to.engine == Engine::Postgres {
            // the forced one is there since Postgres 13
            if self.ask(&format!("DROP DATABASE IF EXISTS {id} WITH (FORCE)")).is_ok() {
                return Ok(());
            }
        }
        self.ask(&format!("DROP DATABASE IF EXISTS {id}")).map(|_| ())
    }

    fn is_mariadb(&self) -> bool {
        let mut command = self.command(self.dump);
        command.arg("--version");
        crate::proc::run(command, None, TIMEOUT).is_ok_and(|done| done.out().contains("MariaDB"))
    }

    /// `text` as an SQL string. Only MySQL reads a backslash in one as something else.
    fn literal(&self, text: &str) -> String {
        let text = if self.to.engine == Engine::Postgres { text.to_string() } else { text.replace('\\', "\\\\") };
        format!("'{}'", text.replace('\'', "''"))
    }

    /// `name` (checked by [`check_name`]) as SQL.
    fn quoted(&self, name: &str) -> String {
        if self.to.engine == Engine::Postgres { format!("\"{name}\"") } else { format!("`{name}`") }
    }

    /// Runs one statement and gives what it answers.
    fn ask(&self, sql: &str) -> Result<String, String> {
        let run = |database: Option<&str>| {
            let mut command = self.command(self.query);
            self.login(&mut command);
            if self.to.engine == Engine::Postgres {
                command.args(["-X", "-tA", "-v", "ON_ERROR_STOP=1"]).arg("--dbname").arg(database.unwrap_or("postgres")).arg("-c").arg(sql);
            } else {
                command.args(["-N", "-B", "-e"]).arg(sql);
            }
            let done = crate::proc::run(command, None, TIMEOUT).map_err(|e| format!("{} could not be started: {e}", self.query))?;
            if done.ok() { Ok(done.out().trim().to_string()) } else { Err(first_error(&done.err())) }
        };
        match run(None) {
            // a server without the usual `postgres` database
            Err(e) if self.to.engine == Engine::Postgres && e.contains("\"postgres\" does not exist") => run(Some(&self.to.database)),
            answer => answer,
        }
    }

    fn command(&self, program: &str) -> Command {
        let mut command = match &self.place {
            Place::Folder(dir) => crate::env::command(dir.join(program)),
            Place::Container { docker, id } => {
                let mut command = crate::env::command(docker);
                // only the names: the values come from the environment
                command.args(["exec", "-i", "-e", "MYSQL_PWD", "-e", "PGPASSWORD", id, program]);
                command
            }
        };
        for name in ["PGDATABASE", "PGHOST", "PGPORT", "PGUSER", "PGSERVICE", "PGOPTIONS", "PGHOSTADDR", "PGPASSFILE", "MYSQL_HOST", "MYSQL_TCP_PORT", "MYSQL_UNIX_PORT"] {
            command.env_remove(name);
        }
        let password = &self.to.password;
        command.env(if self.to.engine == Engine::Postgres { "PGPASSWORD" } else { "MYSQL_PWD" }, password);
        command.env("LC_ALL", "C").env("PGCONNECT_TIMEOUT", "10");
        // the login the user saved for another server
        command.env("MYSQL_TEST_LOGIN_FILE", "/dev/null");
        command
    }

    /// The arguments every program needs first.
    fn login(&self, command: &mut Command) {
        let (host, port) = match &self.place {
            // inside, the server has its usual port
            Place::Container { .. } => ("127.0.0.1", self.to.engine.default_port()),
            Place::Folder(_) => (self.to.host.as_str(), self.to.port),
        };
        if self.to.engine == Engine::Postgres {
            command.args(["--no-password", "--host", host, "--port", &port.to_string(), "--username", &self.to.user]);
        } else {
            // `--no-defaults` has to be the first. TCP: a socket has another place for each way
            // to install the server
            command.args(["--no-defaults", "--protocol=TCP", "--host", if host == "localhost" { "127.0.0.1" } else { host }]);
            command.args(["--port", &port.to_string(), "--user", &self.to.user]);
        }
    }
}

/// "19" of "19.0 (Homebrew)".
fn major(version: &str) -> u32 {
    version.trim().split(|c: char| !c.is_ascii_digit()).next().and_then(|n| n.parse().ok()).unwrap_or(0)
}

/// The line of what a program said that tells what is wrong, without the program's name.
fn first_error(said: &str) -> String {
    let lines = || said.lines().map(str::trim).filter(|line| !line.is_empty() && !line.contains("[Warning]"));
    // tried on more than one address: the one that was let in as far as the login knows the reason
    if let Some((_, why)) = lines().find_map(|line| line.split_once("FATAL:")) {
        return why.trim().chars().take(300).collect();
    }
    let line = lines().find(|line| line.to_ascii_lowercase().contains("error")).or_else(|| lines().next()).unwrap_or("it gave no reason");
    line.trim_start_matches("psql: ").trim_start_matches("error: ").chars().take(300).collect()
}

fn reachable(host: &str, port: u16) -> bool {
    use std::net::{TcpStream, ToSocketAddrs as _};
    (host.trim_matches(['[', ']']), port).to_socket_addrs().is_ok_and(|mut all| all.any(|at| TcpStream::connect_timeout(&at, Duration::from_secs(3)).is_ok()))
}

/// The folders on this computer with the programs for `engine`: the PATH, then where installers
/// put them without adding them to it.
fn places(engine: Engine) -> Vec<(Place, &'static str, &'static str)> {
    let home = dirs::home_dir().unwrap_or_default();
    let mut folders: Vec<PathBuf> = std::env::split_paths(&crate::env::path()).collect();
    let mut inside = |parent: &str, starts: &[&str], then: &str| {
        let parent = parent.strip_prefix("~/").map_or_else(|| PathBuf::from(parent), |rest| home.join(rest));
        let mut found: Vec<PathBuf> = std::fs::read_dir(parent)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| starts.is_empty() || starts.iter().any(|start| entry.file_name().to_string_lossy().starts_with(start)))
            .map(|entry| entry.path().join(then))
            .collect();
        found.sort();
        // the newest first, more or less
        folders.extend(found.into_iter().rev());
    };
    match engine {
        Engine::Postgres => {
            for brew in ["/opt/homebrew/opt", "/usr/local/opt", "/home/linuxbrew/.linuxbrew/opt"] {
                inside(brew, &["postgresql", "libpq"], "bin");
            }
            inside("/Applications/Postgres.app/Contents/Versions", &[], "bin");
            inside("/Users/Shared/DBngin/postgresql", &[], "bin");
            inside("~/Library/Application Support/Herd/services/postgresql", &[], "bin");
            inside("/Library/PostgreSQL", &[], "bin");
            inside("/usr/lib/postgresql", &[], "bin");
        }
        _ => {
            for brew in ["/opt/homebrew/opt", "/usr/local/opt", "/home/linuxbrew/.linuxbrew/opt"] {
                inside(brew, &["mysql", "mariadb"], "bin");
            }
            inside("/Users/Shared/DBngin/mysql", &[], "bin");
            inside("/Users/Shared/DBngin/mariadb", &[], "bin");
            inside("~/Library/Application Support/Herd/services/mysql", &[], "bin");
            inside("~/Library/Application Support/Herd/services/mariadb", &[], "bin");
            inside("/usr/local", &["mysql"], "bin");
            inside("/Applications/MAMP/Library", &["bin"], "");
            inside("/Applications/XAMPP", &["xamppfiles"], "bin");
        }
    }
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut out = Vec::new();
    for dir in folders {
        for (query, dump) in programs(engine) {
            if dir.join(query).is_file() && dir.join(dump).is_file() {
                // the same one through a link counts once
                let real = std::fs::canonicalize(dir.join(query)).unwrap_or_default();
                if !seen.contains(&real) {
                    seen.push(real);
                    out.push((Place::Folder(dir.clone()), *query, *dump));
                }
            }
        }
    }
    out
}

fn programs(engine: Engine) -> &'static [(&'static str, &'static str)] {
    match engine {
        Engine::Postgres => &[("psql", "pg_dump")],
        _ => &[("mysql", "mysqldump"), ("mariadb", "mariadb-dump")],
    }
}

/// The running container that has the port of `to`, for a computer with only Docker.
fn containers(to: &Connection) -> Vec<(Place, &'static str, &'static str)> {
    let Some(docker) = crate::env::find("docker") else {
        return Vec::new();
    };
    let mut command = crate::env::command(&docker);
    command.args(["ps", "--no-trunc", "--format", "{{.ID}}", "--filter", &format!("publish={}", to.port)]);
    let ids = crate::proc::run(command, None, Duration::from_secs(10)).ok().filter(|done| done.ok()).map(|done| done.out()).unwrap_or_default();
    ids.lines()
        .map(str::trim)
        .filter(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_hexdigit()))
        .flat_map(|id| programs(to.engine).iter().map(|(query, dump)| (Place::Container { docker: docker.clone(), id: id.to_string() }, *query, *dump)))
        .collect()
}

/// Runs `from | into`. For each: whether it went well, and what it said on stderr.
#[allow(clippy::type_complexity)]
fn pipe(mut from: Command, mut into: Command) -> Result<((bool, String), (bool, String)), String> {
    use wait_timeout::ChildExt as _;
    let start = |command: &mut Command| command.spawn().map_err(|e| format!("could not be started: {e}"));
    let mut dump = start(from.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()))?;
    let Some(stream) = dump.stdout.take() else {
        return Err("the dump can not be read".into());
    };
    let mut load = match start(into.stdin(Stdio::from(stream)).stdout(Stdio::null()).stderr(Stdio::piped())) {
        Ok(load) => load,
        Err(e) => {
            let _ = (dump.kill(), dump.wait());
            return Err(e);
        }
    };
    // these commands hold a copy of the pipe between the two, which would keep it open
    drop((from, into));
    let said = |stderr: Option<std::process::ChildStderr>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut stderr) = stderr {
                // read to its end, or the program would wait; the start tells what is wrong
                let _ = stderr.by_ref().take(256 * 1024).read_to_end(&mut bytes);
                let _ = std::io::copy(&mut stderr, &mut std::io::sink());
            }
            String::from_utf8_lossy(&bytes).into_owned()
        })
    };
    let (dump_said, load_said) = (said(dump.stderr.take()), said(load.stderr.take()));
    let ends = Instant::now() + COPY_TIMEOUT;
    let wait = |child: &mut std::process::Child| match child.wait_timeout(ends.saturating_duration_since(Instant::now())) {
        Ok(Some(status)) => Some(status.success()),
        _ => {
            let _ = (child.kill(), child.wait());
            None
        }
    };
    // the loading one first: when it stops early, the other gets a closed pipe and stops too
    let loaded = wait(&mut load);
    let dumped = wait(&mut dump);
    let (dump_said, load_said) = (dump_said.join().unwrap_or_default(), load_said.join().unwrap_or_default());
    let (Some(loaded), Some(dumped)) = (loaded, dumped) else {
        return Err(format!("it took longer than {} minutes", COPY_TIMEOUT.as_secs() / 60));
    };
    // a dump that broke off because of the loading: that one knows why
    let dumped = dumped || (!loaded && !dump_said.to_ascii_lowercase().contains("error"));
    Ok(((dumped, dump_said), (loaded, load_said)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Option<Connection> {
        Connection::from_env(&Env::parse(text))
    }

    #[test]
    fn the_database_is_found_in_the_usual_settings() {
        let laravel = found("DB_CONNECTION=mysql\nDB_HOST=127.0.0.1\nDB_PORT=3306\nDB_DATABASE=acme\nDB_USERNAME=root\nDB_PASSWORD=\"s3cret#\"\nDB_URL=\n").unwrap();
        assert_eq!((laravel.engine, laravel.port, laravel.database.as_str(), laravel.password.as_str()), (Engine::MySql, 3306, "acme", "s3cret#"));
        assert!(laravel.is_local());
        assert!(!format!("{laravel:?}").contains("s3cret"));

        let url = found("DATABASE_URL=\"postgresql://jan:p%40ss@localhost:5433/shop?schema=public\"").unwrap();
        assert_eq!((url.engine, url.port, url.database.as_str()), (Engine::Postgres, 5433, "shop"));
        assert_eq!((url.user.as_str(), url.password.as_str()), ("jan", "p@ss"));
        assert_eq!(found("DATABASE_URL=postgres://db.example.com/shop").map(|c| c.is_local()), Some(false));
        assert_eq!(found("DB_HOST=mysql\nDB_PORT=3306\nDB_DATABASE=a").map(|c| c.is_local()), Some(false), "a service of Docker Compose");
        assert_eq!(found("DB_USER=${WHO}\nWHO=jan\nDB_PORT=5432\nDB_NAME=a").unwrap().user, "jan");
        assert_eq!(found("POSTGRES_DB=a\nPOSTGRES_USER=b").unwrap().engine, Engine::Postgres);
        assert_eq!(found("DB_ENGINE=django.db.backends.postgresql\nDB_NAME=a").unwrap().engine, Engine::Postgres);

        assert_eq!(found("DB_CONNECTION=sqlite").unwrap().database, "database/database.sqlite");
        assert_eq!(found("DATABASE_URL=file:./dev.db").unwrap().database, "./dev.db");
        assert_eq!(found("DATABASE_URL=\"sqlite:///data/app.db\"").unwrap().database, "/data/app.db");
        for none in ["", "DB_DATABASE=a", "DB_CONNECTION=mongodb\nDB_DATABASE=a", "DATABASE_URL=sqlite::memory:", "DATABASE_URL=mysql://root@localhost", "DB_CONNECTION=mysql"] {
            assert_eq!(found(none), None, "{none}");
        }
    }

    #[test]
    fn hosts_on_this_computer() {
        for local in ["localhost", "127.0.0.1", "127.0.1.1", "::1", "[::1]", "db.localhost"] {
            assert!(is_local_host(local), "{local}");
        }
        for other in ["mysql", "10.0.0.2", "localhost.example.com", "host.docker.internal", "", "0.0.0.0"] {
            assert!(!is_local_host(other), "{other}");
        }
    }

    #[test]
    fn a_new_name_is_written_wherever_the_old_one_was() {
        let text = "# db\nDB_CONNECTION=pgsql\nDB_DATABASE=acme\nDB_PORT=5432\nDATABASE_URL=\"postgres://u:acme@localhost:5432/acme?x=acme\"\nDIRECT_URL=postgres://u:acme@127.0.0.1/acme\nREPORTS_URL=postgres://u@localhost/reports\nPROD_URL=postgres://u@db.acme.nl/acme\nAPP_NAME=acme\n";
        let from = found(text).unwrap();
        let out = rename_in(text, &from, "acme_login_42");
        let expected = text
            .replace("DB_DATABASE=acme", "DB_DATABASE=acme_login_42")
            .replace("5432/acme?x=acme\"", "5432/acme_login_42?x=acme\"")
            .replace("127.0.0.1/acme", "127.0.0.1/acme_login_42");
        // a value with a `?` is written between quotes, as it was
        assert_eq!(out, expected);

        let file = found("DATABASE_URL=\"file:./dev.db?mode=rw\"").unwrap();
        assert_eq!(rename_in("DATABASE_URL=\"file:./dev.db?mode=rw\"\n", &file, "/w/dev.db"), "DATABASE_URL=\"file:/w/dev.db?mode=rw\"\n");
    }

    #[test]
    fn what_went_wrong_is_told() {
        let psql = "psql: error: connection to server at \"localhost\" (::1), port 5432 failed: Connection refused\n\tIs the server running on that host?\nconnection to server at \"localhost\" (127.0.0.1), port 5432 failed: FATAL:  password authentication failed for user \"jan\"\n";
        assert_eq!(first_error(psql), "password authentication failed for user \"jan\"");
        assert_eq!(first_error("mysql: [Warning] Using a password\nERROR 1045 (28000): Access denied\n"), "ERROR 1045 (28000): Access denied");
        assert_eq!(first_error(""), "it gave no reason");
    }

    #[test]
    fn names_that_are_no_names() {
        assert!(check_name("acme_login-42").is_ok());
        for bad in ["", "a b", "a`; DROP DATABASE x", "a\"b", "a/b", &"x".repeat(64)] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_sqlite_database_is_copied_while_it_is_open() {
        let tmp = tempfile::tempdir().unwrap();
        let (from, to) = (tmp.path().join("it's.db"), tmp.path().join("wt/data/it's.db"));
        let sql = |file: &Path, sql: &str| {
            let out = Command::new("sqlite3").arg(file).arg(sql).output().unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        if crate::env::find("sqlite3").is_none() {
            return;
        }
        sql(&from, "PRAGMA journal_mode=WAL; CREATE TABLE t(x); INSERT INTO t VALUES (7);");
        copy_sqlite(&from, &to).unwrap();
        assert_eq!(sql(&to, "SELECT x FROM t"), "7");
        sql(&to, "DELETE FROM t");
        assert_eq!(sql(&from, "SELECT x FROM t"), "7");
        assert!(new_sqlite(&to).is_err(), "never over one that is there");
    }

    /// Against real servers, given as addresses with spaces between:
    /// `TANDOM_LIVE_DATABASES="mysql://root:x@127.0.0.1:3399/acme postgres://…" cargo test live_ -- --ignored`.
    /// The database in the address is made, filled and dropped: only for servers of the test itself.
    #[test]
    #[ignore]
    fn live_databases_are_copied_and_dropped() {
        let servers = std::env::var("TANDOM_LIVE_DATABASES").expect("addresses to test with");
        for url in servers.split_whitespace() {
            let to = Connection::from_url(url).unwrap();
            let client = Client::connect(&to).unwrap_or_else(|e| panic!("{to:?}: {e}"));
            eprintln!("{to:?} through {:?}", client.place);
            let (main, copy, empty) = (to.database.as_str(), "tandom_live_copy", "tandom_live-empty");
            for name in [copy, empty] {
                client.drop_database(name).unwrap();
            }
            assert!(!client.exists(main), "{main} is there already: not a server of the test");
            client.create(main, "nothing").unwrap();
            let fill = |database: &str, sql: &str| {
                let mut command = client.command(client.query);
                client.login(&mut command);
                if to.engine == Engine::Postgres {
                    command.args(["-X", "-q", "-tA", "-v", "ON_ERROR_STOP=1", "--dbname", database, "-c", sql]);
                } else {
                    command.args(["-N", "-B", database, "-e", sql]);
                }
                let done = crate::proc::run(command, None, TIMEOUT).unwrap();
                assert!(done.ok(), "{sql}: {}", done.err());
                done.out().trim().to_string()
            };
            fill(main, "CREATE TABLE users (id INT PRIMARY KEY, name VARCHAR(50))");
            fill(main, "INSERT INTO users VALUES (1, 'Zoë ''x'' €'), (2, 'b')");
            fill(main, "CREATE VIEW names AS SELECT name FROM users");

            if let Err(e) = client.can_copy() {
                eprintln!("  only an old pg_dump: {e}");
                client.create(copy, main).unwrap();
                assert!(client.copy(main, copy).is_err());
                let other = Connection { database: "x".into(), ..to.clone() };
                Client::connect(&other).unwrap().drop_database(main).unwrap();
                continue;
            }
            client.create(copy, main).unwrap();
            assert!(client.exists(copy));
            assert!(client.create(copy, main).is_err(), "there is one");
            assert_eq!(client.copy(main, copy).unwrap(), None);
            assert_eq!(fill(copy, "SELECT name FROM names ORDER BY name"), fill(main, "SELECT name FROM names ORDER BY name"));
            fill(copy, "DELETE FROM users");
            assert_eq!(fill(main, "SELECT COUNT(*) FROM users"), "2", "main is another one");

            client.create(empty, main).unwrap();
            assert!(client.copy("no_such_database", empty).is_err());

            assert!(client.drop_database(main).is_err(), "never the one of main");
            for name in [copy, empty] {
                client.drop_database(name).unwrap();
                assert!(!client.exists(name));
            }
            let other = Connection { database: "x".into(), ..to.clone() };
            Client::connect(&other).unwrap().drop_database(main).unwrap();

            let wrong = Connection { password: "not it".into(), user: "nobody".into(), ..to.clone() };
            eprintln!("  a wrong login says: {:?}", Client::connect(&wrong).err());
            let closed = Connection { port: 1, ..to.clone() };
            assert!(Client::connect(&closed).err().unwrap().contains("no "));
        }
    }
}
