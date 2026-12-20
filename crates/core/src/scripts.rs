//! The scripts of a `package.json` or `composer.json`, for the Run buttons above such a file:
//! which scripts there are, and what to type into a terminal to run one.
//!
//! A script is run by its name through the package manager (`npm run dev`), never by typing its
//! command, so what runs is what the file on disk says. The name still comes from a file anyone
//! can write: names the shell would read as something else are quoted, and names with characters
//! that do not show are left out.

use std::path::Path;

use serde_json::Value;

use crate::markdown::has_hidden_characters;

/// A file that holds scripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Manifest {
    /// `package.json`
    Package,
    /// `composer.json`
    Composer,
}

impl Manifest {
    /// The kind of manifest `path` is, by its file name.
    pub fn of(path: &Path) -> Option<Manifest> {
        match path.file_name()?.to_str()? {
            "package.json" => Some(Manifest::Package),
            "composer.json" => Some(Manifest::Composer),
            _ => None,
        }
    }
}

/// One script of a manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Script {
    pub name: String,
    /// What the script does: its command (a line per command when it has several), or for
    /// Composer its description when the file gives one.
    pub about: String,
}

/// The program that runs a manifest's scripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Runner {
    Npm,
    Pnpm,
    Yarn,
    Bun,
    Composer,
}

impl Runner {
    /// The program's name, as typed.
    pub fn program(self) -> &'static str {
        match self {
            Runner::Npm => "npm",
            Runner::Pnpm => "pnpm",
            Runner::Yarn => "yarn",
            Runner::Bun => "bun",
            Runner::Composer => "composer",
        }
    }

    /// What to type into a terminal to run the script `name`.
    pub fn command(self, name: &str) -> String {
        let verb = if self == Runner::Composer { "run-script" } else { "run" };
        format!("{} {verb} {}", self.program(), shell_word(name))
    }
}

/// Composer's own events. A script under one of these names runs by itself during an install or
/// update; it is not something to start by hand, so it gets no Run button.
const COMPOSER_EVENTS: &[&str] = &[
    "pre-install-cmd",
    "post-install-cmd",
    "pre-update-cmd",
    "post-update-cmd",
    "pre-status-cmd",
    "post-status-cmd",
    "pre-archive-cmd",
    "post-archive-cmd",
    "pre-autoload-dump",
    "post-autoload-dump",
    "post-root-package-install",
    "post-create-project-cmd",
    "pre-operations-exec",
    "pre-package-install",
    "post-package-install",
    "pre-package-update",
    "post-package-update",
    "pre-package-uninstall",
    "post-package-uninstall",
    "init",
    "command",
    "pre-file-download",
    "post-file-download",
    "pre-command-run",
    "pre-pool-create",
];

/// The scripts of a manifest, in the order of the file. `None` when `text` is not a JSON object
/// (half-typed, say): the caller keeps the scripts it had.
pub fn scripts(manifest: Manifest, text: &str) -> Option<Vec<Script>> {
    let root: Value = serde_json::from_str(text).ok()?;
    let root = root.as_object()?;
    let Some(entries) = root.get("scripts").and_then(Value::as_object) else {
        return Some(Vec::new());
    };
    let descriptions = root.get("scripts-descriptions").and_then(Value::as_object).filter(|_| manifest == Manifest::Composer);
    let list = entries
        .iter()
        .filter(|(name, _)| runnable_name(name))
        .filter(|(name, _)| manifest != Manifest::Composer || !COMPOSER_EVENTS.contains(&name.as_str()))
        .filter_map(|(name, value)| {
            let command = match value {
                Value::String(command) => command.clone(),
                // Composer: several commands, run one after the other.
                Value::Array(commands) if manifest == Manifest::Composer => commands.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n"),
                _ => return None,
            };
            let described = descriptions.and_then(|d| d.get(name)).and_then(Value::as_str).map(str::trim).filter(|d| !d.is_empty());
            Some(Script { name: name.clone(), about: described.map(str::to_string).unwrap_or(command) })
        })
        .collect();
    Some(list)
}

/// A name that can be run: something to see, nothing hidden, and not an option to the runner.
fn runnable_name(name: &str) -> bool {
    !name.trim().is_empty() && name == name.trim() && !name.starts_with('-') && !name.contains(['\n', '\r', '\t']) && !has_hidden_characters(name)
}

/// The runner of a manifest in `dir` with the text `text`. For a `package.json`: its
/// `packageManager` field (`"pnpm@9.1.0"`), else the lock file next to it or in a folder above,
/// up to the root of the repo (a workspace keeps one lock file at its root), else npm.
pub fn runner(manifest: Manifest, text: &str, dir: &Path) -> Runner {
    match manifest {
        Manifest::Composer => Runner::Composer,
        Manifest::Package => declared_runner(text).or_else(|| lock_file_runner(dir)).unwrap_or(Runner::Npm),
    }
}

/// The package manager a `package.json` names in `packageManager`.
pub fn declared_runner(text: &str) -> Option<Runner> {
    let root: Value = serde_json::from_str(text).ok()?;
    let declared = root.get("packageManager")?.as_str()?;
    match declared.split('@').next()?.trim() {
        "npm" => Some(Runner::Npm),
        "pnpm" => Some(Runner::Pnpm),
        "yarn" => Some(Runner::Yarn),
        "bun" => Some(Runner::Bun),
        _ => None,
    }
}

/// How many folders above the manifest are looked at for a lock file.
const LOCK_FILE_DEPTH: usize = 6;

/// The package manager whose lock file is in `dir` or the nearest folder above that has one; the
/// search ends at the root of the repo (the folder with `.git`).
pub fn lock_file_runner(dir: &Path) -> Option<Runner> {
    const LOCK_FILES: &[(&str, Runner)] = &[
        ("pnpm-lock.yaml", Runner::Pnpm),
        ("yarn.lock", Runner::Yarn),
        ("bun.lock", Runner::Bun),
        ("bun.lockb", Runner::Bun),
        ("package-lock.json", Runner::Npm),
        ("npm-shrinkwrap.json", Runner::Npm),
    ];
    for folder in dir.ancestors().take(LOCK_FILE_DEPTH) {
        if let Some((_, runner)) = LOCK_FILES.iter().find(|(file, _)| folder.join(file).is_file()) {
            return Some(*runner);
        }
        if folder.join(".git").exists() {
            break;
        }
    }
    None
}

/// `name` as one word for a POSIX shell: as it is when it holds only characters the shell reads
/// as themselves, else in single quotes.
fn shell_word(name: &str) -> String {
    let plain = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '/' | '@' | '+' | ','));
    if plain { name.to_string() } else { format!("'{}'", name.replace('\'', r"'\''")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[Script]) -> Vec<&str> {
        list.iter().map(|s| s.name.as_str()).collect()
    }

    #[test]
    fn manifests_are_known_by_file_name() {
        assert_eq!(Manifest::of(Path::new("/repo/package.json")), Some(Manifest::Package));
        assert_eq!(Manifest::of(Path::new("/repo/api/composer.json")), Some(Manifest::Composer));
        for other in ["/repo/package-lock.json", "/repo/composer.lock", "/repo/tsconfig.json", "/repo/Package.json"] {
            assert_eq!(Manifest::of(Path::new(other)), None, "{other}");
        }
    }

    #[test]
    fn package_scripts_come_in_file_order() {
        let text = r#"{"name": "web", "scripts": {"dev": "vite", "build": "vue-tsc && vite build", "test:unit": "vitest"}}"#;
        let list = scripts(Manifest::Package, text).unwrap();
        assert_eq!(names(&list), ["dev", "build", "test:unit"]);
        assert_eq!(list[1].about, "vue-tsc && vite build");
    }

    #[test]
    fn a_file_without_scripts_has_none_and_a_broken_one_is_not_read() {
        assert_eq!(scripts(Manifest::Package, r#"{"name": "web"}"#), Some(Vec::new()));
        assert_eq!(scripts(Manifest::Package, r#"{"scripts": []}"#), Some(Vec::new()));
        assert_eq!(scripts(Manifest::Package, r#"{"scripts": {"dev": "vite","#), None);
        assert_eq!(scripts(Manifest::Package, "[]"), None);
        assert_eq!(scripts(Manifest::Composer, ""), None);
    }

    #[test]
    fn composer_scripts_leave_out_events_and_show_descriptions() {
        let text = r#"{
            "scripts": {
                "post-autoload-dump": ["@php artisan package:discover"],
                "post-update-cmd": "@php artisan vendor:publish",
                "dev": ["Composer\\Config::disableProcessTimeout", "npx concurrently \"php artisan serve\""],
                "test": "@php artisan test",
                "lint": "pint"
            },
            "scripts-descriptions": {"test": "Run the test suite", "lint": " "}
        }"#;
        let list = scripts(Manifest::Composer, text).unwrap();
        assert_eq!(names(&list), ["dev", "test", "lint"]);
        assert_eq!(list[0].about, "Composer\\Config::disableProcessTimeout\nnpx concurrently \"php artisan serve\"");
        assert_eq!(list[1].about, "Run the test suite");
        assert_eq!(list[2].about, "pint");
    }

    #[test]
    fn a_package_script_may_be_named_like_a_composer_event() {
        let list = scripts(Manifest::Package, r#"{"scripts": {"init": "node setup.js", "command": "x"}}"#).unwrap();
        assert_eq!(names(&list), ["init", "command"]);
    }

    #[test]
    fn names_that_are_not_safe_to_type_get_no_button() {
        let text = "{\"scripts\": {\"ok\": \"a\", \"\": \"b\", \" pad\": \"c\", \"--help\": \"d\", \"two\\nlines\": \"e\", \"hid\u{202E}den\": \"f\", \"esc\\u001b[2K\": \"g\", \"obj\": {\"x\": 1}}}";
        assert_eq!(names(&scripts(Manifest::Package, text).unwrap()), ["ok"]);
    }

    #[test]
    fn commands_run_the_script_by_name() {
        assert_eq!(Runner::Npm.command("dev"), "npm run dev");
        assert_eq!(Runner::Pnpm.command("test:unit"), "pnpm run test:unit");
        assert_eq!(Runner::Yarn.command("build"), "yarn run build");
        assert_eq!(Runner::Bun.command("lint.fix"), "bun run lint.fix");
        assert_eq!(Runner::Composer.command("test"), "composer run-script test");
    }

    #[test]
    fn names_the_shell_would_read_are_quoted() {
        assert_eq!(Runner::Npm.command("build prod"), "npm run 'build prod'");
        assert_eq!(Runner::Npm.command("x; rm -rf ~"), "npm run 'x; rm -rf ~'");
        assert_eq!(Runner::Npm.command("$(whoami)"), "npm run '$(whoami)'");
        assert_eq!(Runner::Npm.command("it's"), r"npm run 'it'\''s'");
        assert_eq!(Runner::Npm.command("watch:*"), "npm run 'watch:*'");
        assert_eq!(Runner::Npm.command("déjà"), "npm run 'déjà'");
    }

    #[test]
    fn the_runner_is_the_declared_one_then_the_lock_file_then_npm() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let app = repo.join("apps/web");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir(repo.join(".git")).unwrap();
        assert_eq!(runner(Manifest::Package, "{}", &app), Runner::Npm);
        assert_eq!(runner(Manifest::Composer, "{}", &app), Runner::Composer);

        // a lock file above the repo is not this repo's
        std::fs::write(tmp.path().join("yarn.lock"), "").unwrap();
        assert_eq!(runner(Manifest::Package, "{}", &app), Runner::Npm);

        // the workspace's lock file at the repo root
        std::fs::write(repo.join("pnpm-lock.yaml"), "").unwrap();
        assert_eq!(runner(Manifest::Package, "{}", &app), Runner::Pnpm);

        // the nearest one wins
        std::fs::write(app.join("bun.lock"), "").unwrap();
        assert_eq!(runner(Manifest::Package, "{}", &app), Runner::Bun);

        // and the file's own word goes before any lock file
        assert_eq!(runner(Manifest::Package, r#"{"packageManager": "yarn@4.3.1+sha512.abc"}"#, &app), Runner::Yarn);
        assert_eq!(runner(Manifest::Package, r#"{"packageManager": "deno@2"}"#, &app), Runner::Bun);
    }
}
