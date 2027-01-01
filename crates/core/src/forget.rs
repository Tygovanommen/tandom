//! Takes past conversations out of the history of the agent that stored them, so that neither
//! Tandom nor the agent's own resume list shows them.
//!
//! Claude Code, DeepSeek and Codex store a conversation as files, which go to the Trash. The
//! agents of [`crate::acp`] are asked to delete it themselves, which can not be undone.
//! A conversation that runs somewhere else, in a terminal or another app, is left alone:
//!
//! - Claude Code (2.1) keeps `sessions/<pid>.json` with a `sessionId` while it runs.
//! - Codex keeps the file it writes to open (checked 2027-01-01 with `lsof`).
//! - The others do not say, so for them this is not known.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde_json::Value;

use crate::agent::{PastSession, Provider};

/// How [`forget_sessions`] went.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Forgotten {
    /// How many were left alone because they run somewhere else.
    pub in_use: usize,
    /// What went wrong, each text once.
    pub errors: Vec<String>,
}

/// Whether a conversation of `provider` is stored as files, which can go to the Trash.
pub fn stored_as_files(provider: Provider) -> bool {
    crate::acp::agent(provider).is_none()
}

/// *blocking*. Takes `sessions` of the folder `cwd` out of the history; `trash` puts a file or
/// folder in the Trash.
pub fn forget_sessions(cwd: &Path, sessions: &[PastSession], trash: impl Fn(&Path) -> Result<(), String>) -> Forgotten {
    let of = |provider: Provider| sessions.iter().filter(|past| past.provider == provider).map(|past| past.id.clone()).collect::<HashSet<String>>();
    let mut done = Forgotten::default();
    for (provider, projects_dir) in [(Provider::Claude, crate::history::projects_dir()), (Provider::DeepSeek, crate::deepseek::projects_dir())] {
        let ids = of(provider);
        if !ids.is_empty() {
            forget_claude(&projects_dir, cwd, &ids, &trash, &mut done);
        }
    }
    let ids = of(Provider::Codex);
    if !ids.is_empty() {
        forget_codex(&crate::codex::codex_home().join("sessions"), &ids, &trash, &mut done);
    }
    for agent in &crate::acp::AGENTS {
        let ids = of(agent.provider);
        if !ids.is_empty() {
            crate::acp::delete_sessions(agent, None, cwd, &ids).into_iter().for_each(|error| done.failed(error));
        }
    }
    done
}

impl Forgotten {
    fn failed(&mut self, error: String) {
        if !self.errors.contains(&error) {
            self.errors.push(error);
        }
    }

    fn trash(&mut self, paths: &[PathBuf], trash: &impl Fn(&Path) -> Result<(), String>) {
        for path in paths {
            if let Err(error) = trash(path) {
                self.failed(error);
            }
        }
    }
}

fn forget_claude(projects_dir: &Path, cwd: &Path, ids: &HashSet<String>, trash: &impl Fn(&Path) -> Result<(), String>, done: &mut Forgotten) {
    let running = projects_dir.parent().map(|config| running_claude(&config.join("sessions"))).unwrap_or_default();
    for id in ids {
        if running.contains(id) {
            done.in_use += 1;
        } else {
            done.trash(&crate::history::session_files(projects_dir, cwd, id), trash);
        }
    }
}

fn forget_codex(sessions_dir: &Path, ids: &HashSet<String>, trash: &impl Fn(&Path) -> Result<(), String>, done: &mut Forgotten) {
    for files in crate::codex::session_files(sessions_dir, ids) {
        if is_open(&files) {
            done.in_use += 1;
        } else {
            done.trash(&files, trash);
        }
    }
}

/// The conversations that a Claude Code process has going.
fn running_claude(sessions_dir: &Path) -> HashSet<String> {
    let Ok(entries) = std::fs::read_dir(sessions_dir) else {
        return HashSet::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
        .filter_map(|path| {
            let value: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
            let pid = u32::try_from(value.get("pid")?.as_u64()?).ok()?;
            let id = value.get("sessionId")?.as_str()?.to_string();
            crate::proc::alive(pid).then_some(id)
        })
        .collect()
}

/// Whether a process has one of `files` open. False when `lsof` is not there to tell.
fn is_open(files: &[PathBuf]) -> bool {
    let found = crate::env::command("lsof").arg("-t").arg("--").args(files).stdin(Stdio::null()).stderr(Stdio::null()).output();
    // (it exits with 1 when one of several files is not open)
    found.is_ok_and(|output| !output.stdout.trim_ascii().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::fs;

    fn ids(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    /// Runs `forget` with a Trash that only notes what it was given, as sorted file names.
    fn trashed(forget: impl FnOnce(&dyn Fn(&Path) -> Result<(), String>, &mut Forgotten)) -> (Vec<String>, Forgotten) {
        let seen = RefCell::new(Vec::new());
        let mut done = Forgotten::default();
        forget(
            &|path| {
                seen.borrow_mut().push(path.file_name().unwrap().to_string_lossy().into_owned());
                Ok(())
            },
            &mut done,
        );
        let mut seen = seen.into_inner();
        seen.sort();
        (seen, done)
    }

    #[test]
    fn claude_files_go_unless_the_session_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("T-1");
        fs::create_dir_all(&cwd).unwrap();
        let projects = tmp.path().join("claude/projects");
        let dir = projects.join(crate::history::folder_name(&fs::canonicalize(&cwd).unwrap()));
        fs::create_dir_all(dir.join("aaa")).unwrap();
        for id in ["aaa", "bbb", "ccc", "kept"] {
            fs::write(dir.join(format!("{id}.jsonl")), "{}").unwrap();
        }
        let running = tmp.path().join("claude/sessions");
        fs::create_dir_all(&running).unwrap();
        fs::write(running.join("1.json"), format!(r#"{{"pid":{},"sessionId":"bbb"}}"#, std::process::id())).unwrap();
        // a file that was left behind by a process that is gone
        fs::write(running.join("2.json"), r#"{"pid":99999999,"sessionId":"ccc"}"#).unwrap();

        let (seen, done) = trashed(|trash, done| forget_claude(&projects, &cwd, &ids(&["aaa", "bbb", "ccc", "gone", "../x", ""]), &|path: &Path| trash(path), done));
        assert_eq!(seen, ["aaa", "aaa.jsonl", "ccc.jsonl"]);
        assert_eq!(done, Forgotten { in_use: 1, errors: Vec::new() });
    }

    #[test]
    fn codex_files_go_unless_they_are_open() {
        let tmp = tempfile::tempdir().unwrap();
        let day = tmp.path().join("2026/12/17");
        fs::create_dir_all(&day).unwrap();
        for (name, id) in [("rollout-1-aaa", "aaa"), ("rollout-2-aaa_x", "aaa"), ("rollout-3-bbb", "bbb"), ("rollout-4-ccc", "ccc")] {
            fs::write(day.join(format!("{name}.jsonl")), format!(r#"{{"type":"session_meta","payload":{{"id":"{id}","cwd":"/p"}}}}"#)).unwrap();
        }
        let has_lsof = crate::env::command("lsof").arg("-v").output().is_ok();
        let _open = fs::File::options().append(true).open(day.join("rollout-3-bbb.jsonl")).unwrap();
        let wanted = if has_lsof { ids(&["aaa", "bbb"]) } else { ids(&["aaa"]) };

        let (seen, done) = trashed(|trash, done| forget_codex(tmp.path(), &wanted, &|path: &Path| trash(path), done));
        assert_eq!(seen, ["rollout-1-aaa.jsonl", "rollout-2-aaa_x.jsonl"]);
        assert_eq!(done, Forgotten { in_use: has_lsof as usize, errors: Vec::new() });
    }
}
