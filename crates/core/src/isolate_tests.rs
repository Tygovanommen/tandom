use super::*;
use crate::model::{RepoKind, Workspace};
use crate::ops::{check_before_finish, create_ticket_logged, finish_ticket, load_ctx, setup_runs, CollectLog, RepoChoice};
use crate::test_support::{commit_all, git, init_repo, write};

struct Fx {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    ws: Workspace,
}

/// `acme` with main/backend and main/frontend, whose `.env` git ignores, and this in its config.
fn fixture(backend: &str, frontend: &str) -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap().join("p/acme");
    for repo in ["backend", "frontend"] {
        let dir = root.join(MAIN).join(repo);
        init_repo(&dir, "main");
        write(&dir.join(".gitignore"), ".env\n.env.local\n*.sqlite\n");
        write(&dir.join("README.md"), "x\n");
        commit_all(&dir, "init");
    }
    write(&root.join(FILE_NAME), &format!(r#"{{"name":"acme","repos":{{"backend":{backend},"frontend":{frontend}}}}}"#));
    let ws = crate::model::load_workspace(&root).unwrap();
    Fx { _tmp: tmp, root, ws }
}

impl Fx {
    fn main(&self, repo: &str, file: &str, text: &str) {
        write(&self.root.join(MAIN).join(repo).join(file), text);
    }
    fn create(&self, key: &str, repos: &[&str]) -> (crate::model::Ticket, Vec<String>) {
        let choices: Vec<RepoChoice> = repos.iter().map(|repo| RepoChoice { repo: repo.to_string(), worktree: true, base_branch: None }).collect();
        let mut log = CollectLog::default();
        let ticket = create_ticket_logged(&self.ws, key, &format!("feature/{key}"), &choices, &mut log).unwrap();
        (ticket, log.warnings)
    }
    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.root.join(path)).unwrap()
    }
    fn ports(&self, ticket: &str) -> Vec<(String, u16)> {
        ports(&load_ctx(&self.root).unwrap().cfg, ticket)
    }
}

const BACKEND: &str = r#"{"env":{"APP_URL":"http://localhost:{port}","FRONTEND_URL":"http://localhost:{port:frontend}","NAME":"{workspace}-{name}"}}"#;
const FRONTEND: &str = r#"{"env":{"PORT":"{port}","API":"http://localhost:{port:backend}/api"}}"#;

#[test]
fn worktrees_get_ports_and_settings_of_their_own() {
    let fx = fixture(BACKEND, FRONTEND);
    let main_env = "# mine\nAPP_URL=http://localhost:8000\nFRONTEND_URL=http://localhost:5173 # vite\nSECRET='a b'\n";
    fx.main("backend", ".env", main_env);
    fx.main("frontend", ".env", "API=http://localhost:8000/api\n");
    let (one, warnings) = fx.create("LOGIN-42", &["backend", "frontend"]);
    assert_eq!(warnings, Vec::<String>::new());
    let (_, _) = fx.create("CART-7", &["backend", "frontend"]);

    let ports = fx.ports("LOGIN-42");
    let (backend, frontend) = (ports[0].1, ports[1].1);
    assert_eq!((ports[0].0.as_str(), ports[1].0.as_str()), ("backend", "frontend"));
    let mut all: Vec<u16> = ports.iter().chain(&fx.ports("CART-7")).map(|(_, port)| *port).collect();
    all.sort();
    all.dedup();
    assert_eq!(all.len(), 4, "no two repos have the same");
    assert!(all.iter().all(|port| port % PORTS_PER_REPO == 0 && (20_000..30_000).contains(port)));

    assert_eq!(
        fx.read("LOGIN-42/backend/.env"),
        format!("# mine\nAPP_URL=http://localhost:{backend}\nFRONTEND_URL=http://localhost:{frontend} # vite\nSECRET='a b'\nNAME=acme-login_42\n")
    );
    assert_eq!(fx.read("LOGIN-42/frontend/.env"), format!("API=http://localhost:{backend}/api\nPORT={frontend}\n"));
    assert_eq!(fx.read("main/backend/.env"), main_env, "main is never changed");

    // only what Tandom wrote differs: nothing to warn about
    assert!(!check_before_finish(&one).iter().any(|p| p.message.contains(".env")), "{:?}", check_before_finish(&one));
    write(&one.dir.join("backend/.env"), "APP_URL=mine\n");
    assert!(check_before_finish(&one).iter().any(|p| p.repo == "backend" && p.message.contains(".env")));

    let done = finish_ticket(&one, false, true, true).unwrap();
    assert!(done.removed);
    assert!(fx.ports("LOGIN-42").is_empty());
}

#[test]
fn a_repo_that_is_not_in_the_worktree_is_used_from_main() {
    let fx = fixture(BACKEND, FRONTEND);
    fx.main("frontend", ".env", "API=http://localhost:8000/api\n");
    fx.create("F-1", &["frontend"]);
    let env = fx.read("F-1/frontend/.env");
    assert!(env.starts_with("API=http://localhost:8000/api\nPORT=2"), "{env}");
}

#[test]
fn nothing_changes_when_nothing_is_asked() {
    let fx = fixture("{}", "{}");
    fx.main("backend", ".env", "A=1\n");
    let (ticket, warnings) = fx.create("N-1", &["backend", "frontend"]);
    assert!(warnings.is_empty());
    assert_eq!(fx.read("N-1/backend/.env"), "A=1\n");
    assert!(!fx.root.join("N-1/frontend/.env").exists());
    assert!(!fx.read(FILE_NAME).contains("ports"));
    assert_eq!(for_agent(&ticket.dir), None);
    let names: Vec<String> = variables(&ticket.dir.join("backend")).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, ["TANDOM_WORKTREE", "TANDOM_NAME", "TANDOM_WORKSPACE"]);
}

#[test]
fn a_file_that_git_tracks_is_left_alone() {
    let fx = fixture(r#"{"env":{"A":"{name}"}}"#, r#"{"env":{"A":"{name}"}}"#);
    // Symfony: .env is in git, .env.local is not
    for repo in ["backend", "frontend"] {
        fx.main(repo, ".env", "A=1\n");
        fx.main(repo, ".gitignore", if repo == "backend" { ".env.local\n" } else { "nothing\n" });
        commit_all(&fx.root.join(MAIN).join(repo), "env");
    }
    let (_, warnings) = fx.create("G-1", &["backend", "frontend"]);
    assert_eq!(fx.read("G-1/backend/.env"), "A=1\n");
    assert_eq!(fx.read("G-1/backend/.env.local"), "A=g_1\n");
    assert_eq!(fx.read("G-1/frontend/.env"), "A=1\n");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].starts_with("frontend: A not set"));
}

#[test]
fn a_linked_env_file_is_replaced_and_not_followed() {
    use std::os::unix::fs::PermissionsExt as _;
    let fx = fixture(r#"{"env":{"A":"{name}"}}"#, "{}");
    let shared = fx.root.join("shared.env");
    write(&shared, "A=1\nB=2\n");
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o640)).unwrap();
    std::os::unix::fs::symlink(&shared, fx.root.join("main/backend/.env")).unwrap();
    fx.create("L-1", &["backend"]);
    assert_eq!(fs::read_to_string(&shared).unwrap(), "A=1\nB=2\n");
    let made = fx.root.join("L-1/backend/.env");
    assert_eq!(fs::read_to_string(&made).unwrap(), "A=l_1\nB=2\n");
    let meta = fs::symlink_metadata(&made).unwrap();
    assert!(meta.is_file() && meta.permissions().mode() & 0o777 == 0o640);
}

#[test]
fn terminals_get_the_ports_but_not_the_database() {
    let fx = fixture(BACKEND, FRONTEND);
    fx.main("backend", ".env", "DB_DATABASE=x\n");
    let (ticket, _) = fx.create("LOGIN-42", &["backend", "frontend"]);
    let ports = fx.ports("LOGIN-42");
    let in_dir = |dir: &str| -> std::collections::HashMap<String, String> { variables(&ticket.dir.join(dir)).into_iter().collect() };
    let frontend = in_dir("frontend/src/deep");
    assert_eq!(frontend["TANDOM_PORT"], ports[1].1.to_string());
    assert_eq!(frontend["PORT"], ports[1].1.to_string());
    assert_eq!(frontend["TANDOM_PORT_BACKEND"], ports[0].1.to_string());
    assert_eq!((frontend["TANDOM_WORKTREE"].as_str(), frontend["TANDOM_NAME"].as_str()), ("LOGIN-42", "login_42"));
    let backend = in_dir("backend");
    assert!(!backend.contains_key("PORT") && !backend.contains_key("DB_DATABASE") && !backend.contains_key("APP_URL"));
    // changed in the file since: that counts
    write(&ticket.dir.join("frontend/.env"), "PORT=4000\n");
    assert_eq!(in_dir("frontend")["PORT"], "4000");
    assert!(!in_dir("").contains_key("TANDOM_PORT"));
    for elsewhere in [fx.root.join("main/backend"), fx.root.clone(), PathBuf::from("/")] {
        assert_eq!(variables(&elsewhere), [], "{elsewhere:?}");
    }
    let said = for_agent(&ticket.dir).unwrap();
    assert!(said.contains(&format!("--port {}", ports[1].1)), "{said}");

    // and they are there in what runs
    let run = crate::checks::run(&ticket.dir.join("backend"), "echo \"port $TANDOM_PORT\"", &Default::default());
    assert_eq!(run.output, format!("port {}", ports[0].1));
}

#[test]
fn ports_in_use_are_skipped() {
    let fx = fixture(BACKEND, FRONTEND);
    let mut cfg = load_ctx(&fx.root).unwrap().cfg;
    reserve_ports(&mut cfg, &fx.root, "A", &["backend".into()]);
    let first = ports(&cfg, "A")[0].1;
    // any of the block, on either address
    let _listens = std::net::TcpListener::bind(("127.0.0.1", first + 3)).unwrap();
    let mut cfg = load_ctx(&fx.root).unwrap().cfg;
    reserve_ports(&mut cfg, &fx.root, "B", &["backend".into()]);
    assert_ne!(ports(&cfg, "B")[0].1, first);
}

#[test]
fn a_sqlite_database_of_its_own() {
    for (setting, mode) in [("DB_CONNECTION=sqlite\n", "copy"), ("DB_CONNECTION=sqlite\nDB_DATABASE=ABS\n", "copy"), ("DB_CONNECTION=sqlite\n", "new")] {
        let fx = fixture(&format!(r#"{{"setup":"migrate","database":{{"mode":"{mode}"}}}}"#), "{}");
        let main_file = fx.root.join("main/backend/database/database.sqlite");
        write(&main_file, "");
        if crate::env::find("sqlite3").is_some() {
            let done = std::process::Command::new("sqlite3").arg(&main_file).arg("CREATE TABLE t(x)").status().unwrap();
            assert!(done.success());
        }
        fx.main("backend", ".env", &setting.replace("ABS", &main_file.to_string_lossy()));
        let (ticket, warnings) = fx.create("S-1", &["backend"]);
        assert_eq!(warnings, Vec::<String>::new());
        let own = ticket.dir.join("backend/database/database.sqlite");
        assert_eq!(fs::metadata(&own).unwrap().len() > 0, mode == "copy" && fs::metadata(&main_file).unwrap().len() > 0);
        let env = fx.read("S-1/backend/.env");
        assert!(!env.contains("/main/"), "an absolute path must not lead to main: {env}");
        assert_eq!(setup_runs(&fx.root, &ticket).len(), 1);
        assert!(finish_ticket(&ticket, false, true, true).unwrap().removed);
        assert!(main_file.is_file());
    }
}

/// `migrate --seed` on the database of main is what this is all there to prevent.
#[test]
fn setup_does_not_run_on_the_database_of_main() {
    let fx = fixture(r#"{"setup":"migrate --seed","database":{"mode":"new"}}"#, r#"{"setup":"npm ci"}"#);
    fx.main("backend", ".env", "DB_CONNECTION=mysql\nDB_HOST=db.example.com\nDB_DATABASE=acme\n");
    let (ticket, warnings) = fx.create("D-1", &["backend", "frontend"]);
    assert!(warnings[0].contains("uses the one of main, so its setup command does not run"), "{warnings:?}");
    assert_eq!(setup_runs(&fx.root, &ticket).iter().map(|run| run.repo.as_str()).collect::<Vec<_>>(), ["frontend"]);

    // no server there: the settings lead to one that does not exist, so nothing can go wrong
    fx.main("backend", ".env", "DB_CONNECTION=mysql\nDB_HOST=127.0.0.1\nDB_PORT=1\nDB_DATABASE=acme\n");
    let (ticket, warnings) = fx.create("D-2", &["backend"]);
    assert!(warnings[0].contains("acme_d_2 was not made: no MySQL server answers"), "{warnings:?}");
    assert!(fx.read("D-2/backend/.env").contains("DB_DATABASE=acme_d_2"));
    assert_eq!(setup_runs(&fx.root, &ticket).len(), 1);
    assert!(made(&load_ctx(&fx.root).unwrap().cfg, "D-2").is_empty(), "never made, so never dropped");
}

#[test]
fn databases_are_only_dropped_where_they_were_made() {
    let fx = fixture(r#"{"database":{"mode":"new"}}"#, "{}");
    fx.main("backend", ".env", "DB_CONNECTION=mysql\nDB_HOST=127.0.0.1\nDB_PORT=1\nDB_DATABASE=acme\n");
    fx.create("D-1", &["backend"]);
    let drop = |port: u16, name: &str| {
        let entry = MadeDatabase { repo: "backend".into(), engine: "mysql".into(), host: "localhost".into(), port, name: name.into() };
        write_down(&load_ctx(&fx.root).unwrap(), "D-1", |all| *all = vec![entry]).unwrap();
        drop_databases(&load_ctx(&fx.root).unwrap(), "D-1").remove(0).unwrap_err()
    };
    assert!(drop(3306, "acme_d_1").contains("main now uses another server"));
    assert!(drop(1, "acme_d_1").contains("no MySQL server answers"));
    fs::remove_file(fx.root.join("main/backend/.env")).unwrap();
    assert!(drop(1, "acme_d_1").contains("no login"));
}

#[test]
fn teardown_runs_before_the_worktree_goes() {
    let fx = fixture(r#"{"env":{"PORT":"{port}"},"teardown":"echo \"$PORT $TANDOM_NAME $(basename \"$PWD\")\" > \"$TANDOM_OUT\""}"#, r#"{"teardown":"echo no; echo broken >&2; exit 3"}"#);
    let out = fx.root.join("out.txt");
    let text = fx.read(FILE_NAME).replace("$TANDOM_OUT", &out.to_string_lossy());
    write(&fx.root.join(FILE_NAME), &text);
    let (ticket, _) = fx.create("T-1", &["backend", "frontend"]);
    let port = fx.ports("T-1")[0].1;
    assert_eq!(finish_plan(&ticket).teardowns.len(), 2);

    // refused: then nothing runs
    write(&ticket.dir.join("backend/new.txt"), "x");
    assert!(finish_ticket(&ticket, false, true, true).is_err());
    assert!(!out.exists());

    let done = finish_ticket(&ticket, true, true, true).unwrap();
    assert!(done.removed);
    assert_eq!(fs::read_to_string(&out).unwrap(), format!("{port} t_1 backend\n"));
    assert!(done.kept.iter().any(|line| line == "frontend: the teardown command failed (broken)"), "{:?}", done.kept);
}

#[test]
fn a_single_repo_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap().join("solo");
    init_repo(&root.join(MAIN), "main");
    write(&root.join("main/.gitignore"), ".env\n");
    commit_all(&root.join(MAIN), "init");
    write(&root.join("main/.env"), "PORT=3000\n");
    write(&root.join(FILE_NAME), r#"{"name":"solo","repos":{"solo":{"env":{"PORT":"{port}"}}}}"#);
    let ws = crate::model::load_workspace(&root).unwrap();
    let choice = RepoChoice { repo: "solo".into(), worktree: true, base_branch: None };
    let ticket = create_ticket_logged(&ws, "A-1", "feature/A-1", &[choice], &mut CollectLog::default()).unwrap();
    assert_eq!(ticket.repos[0].kind, RepoKind::Worktree);
    let port = ports(&load_ctx(&root).unwrap().cfg, "A-1")[0].1;
    assert_eq!(fs::read_to_string(ticket.dir.join(".env")).unwrap(), format!("PORT={port}\n"));
    assert!(variables(&ticket.dir).contains(&("PORT".into(), port.to_string())));
    assert!(finish_ticket(&ticket, false, true, true).unwrap().removed);
    assert_eq!(git(&root.join(MAIN), &["status", "--porcelain"]), "");
}

#[test]
fn names_and_places() {
    assert_eq!(safe_name("LOGIN-42-Form.v2"), "login_42_form_v2");
    let long = safe_name("LOGIN-42-a-very-long-name-that-goes-on-and-on");
    assert!(long.len() <= NAME_MAX && long != safe_name("LOGIN-42-a-very-long-name-that-goes-on-and-off"), "{long}");
    assert_eq!(place("port:web+3"), Some(Place::Port(Some("web"), 3)));
    for none in ["port+10", "port:", "ports", "host:", "", "x", "port+-1", "port+a"] {
        assert_eq!(place(none), None, "{none}");
    }
    let repos = ["web".to_string()];
    let check = |value: &str| check_setting("A", value, &repos);
    for ok in ["http://localhost:{port}", "{port:web+9}", "{\"json\": {\"a\": 1}}", "{host}.test", ""] {
        assert!(check(ok).is_ok(), "{ok}");
    }
    for bad in ["{port:api}", "{port+10}", "{host:api}", "{portt}"] {
        assert!(check(bad).is_err(), "{bad}");
    }
    assert!(check_setting("A B", "x", &repos).is_err());
    assert!(check_database_name("acme_{name}").is_ok());
    for bad in ["acme", "acme {name}", "{name}_{port}", &format!("{}_{{name}}", "x".repeat(40))] {
        assert!(check_database_name(bad).is_err(), "{bad}");
    }
}

/// With real servers of the test itself, as `live_databases_are_copied_and_dropped`; the databases in
/// the addresses have to be there, with a table `users`.
#[test]
#[ignore]
fn live_worktrees_with_databases() {
    let servers = std::env::var("TANDOM_LIVE_DATABASES").expect("addresses to test with");
    for url in servers.split_whitespace() {
        let fx = fixture(r#"{"setup":"migrate","database":{"mode":"copy"}}"#, r#"{"database":{"mode":"new","name":"{workspace}_x_{name}"}}"#);
        fx.main("backend", ".env", &format!("DATABASE_URL=\"{url}\"\n"));
        fx.main("frontend", ".env", &format!("DATABASE_URL=\"{url}\"\n"));
        let main = Connection::from_env(&read_env(&fx.root.join("main/backend"))).unwrap();
        let client = Client::connect(&main).unwrap();
        for name in [format!("{}_live_1", main.database), "acme_x_live_1".into()] {
            client.drop_database(&name).unwrap();
        }
        let (ticket, warnings) = fx.create("LIVE-1", &["backend", "frontend"]);
        assert_eq!(warnings, Vec::<String>::new());
        let copy = format!("{}_live_1", main.database);
        assert!(client.exists(&copy) && client.exists("acme_x_live_1"));
        assert!(fx.read("LIVE-1/backend/.env").contains(&format!("/{copy}")));
        assert!(client.size(&copy).unwrap() > 0);
        assert!(!fx.read(FILE_NAME).contains("://"), "no login in the config");
        assert!(for_agent(&ticket.dir).unwrap().contains(&copy));
        assert_eq!(finish_plan(&ticket).databases.len(), 2);
        assert_eq!(setup_runs(&fx.root, &ticket).len(), 1);

        // a second one while the first is there: made again, it finds the first and leaves it
        let kept = finish_ticket(&ticket, false, true, false).unwrap();
        assert!(kept.removed && kept.kept.iter().any(|line| line.contains("kept the database")));
        assert!(client.exists(&copy));
        let (again, warnings) = fx.create("LIVE-1", &["backend"]);
        assert!(warnings[0].contains("there is a database"), "{warnings:?}");
        assert!(finish_ticket(&again, false, true, true).unwrap().removed);
        assert!(client.exists(&copy), "not made by that worktree");
        for name in [copy.as_str(), "acme_x_live_1"] {
            client.drop_database(name).unwrap();
        }
        let (last, _) = fx.create("LIVE-1", &["backend"]);
        let done = finish_ticket(&last, false, true, true).unwrap();
        assert!(done.removed && done.messages.iter().any(|line| line.contains("removed the database")), "{done:?}");
        assert!(!client.exists(&copy) && client.exists(&main.database));
    }
}
