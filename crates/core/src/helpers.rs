//! Helpers: the user's own Claude Code subagents, `~/.claude/agents/<name>.md`, listed, written
//! and removed from Settings → Helpers. They are ordinary Claude Code files, so they work outside
//! Tandom too: a frontmatter with `name` and `description` (and here `model` and
//! `disallowedTools`), then the instructions.
//!
//! When an agent asks a helper is not in the file but in Tandom's settings ([`HelperSettings`]):
//! [`instructions`] tells every session about it, and [`denied`] are the ones a workspace has
//! turned off. Checked with Claude Code 2.1.358 on 2027-01-01: `--disallowedTools
//! "Agent(<name>)"` refuses the helper, but the CLI still lists it, so the `@` list leaves it out
//! itself; and a helper with `disallowedTools: Edit, Write, NotebookEdit` has no such tools.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::commit_message::Writer;
use crate::frontmatter::{self, one_line};
use crate::skills::{is_command_name, slugify, AgentEntry};

/// The tools a helper that only looks does not get. It can still run commands, as far as the
/// session may.
const EDIT_TOOLS: [&str; 3] = ["Edit", "Write", "NotebookEdit"];

/// Claude Code's own; a file with such a name would take its place.
const BUILT_IN: [&str; 6] = ["claude", "explore", "general-purpose", "plan", "statusline-setup", "web-fetch"];

/// When a helper is asked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum When {
    /// Only when the user names it.
    Called,
    /// When the agent thinks it helps: what Claude Code does by itself.
    #[default]
    Useful,
    /// After every change to code.
    EveryChange,
}

impl When {
    pub const ALL: [When; 3] = [When::Called, When::Useful, When::EveryChange];

    pub fn label(self) -> &'static str {
        match self {
            When::Called => "Only when I call it",
            When::Useful => "When it helps",
            When::EveryChange => "After code changes",
        }
    }
}

/// Names that are turned off per workspace; the key is [`crate::state::AppState::key`] of its root.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Off(BTreeMap<String, BTreeSet<String>>);

impl Off {
    pub fn is_on(&self, name: &str, workspace: &str) -> bool {
        !self.0.get(workspace).is_some_and(|off| off.contains(name))
    }

    pub fn set_on(&mut self, name: &str, workspace: &str, on: bool) {
        if on {
            self.0.entry(workspace.to_string()).or_default().remove(name);
        } else {
            self.0.entry(workspace.to_string()).or_default().insert(name.to_string());
        }
        self.0.retain(|_, off| !off.is_empty());
    }

    /// It is gone: a later one with its name starts afresh.
    pub fn forget(&mut self, name: &str) {
        self.0.values_mut().for_each(|off| {
            off.remove(name);
        });
        self.0.retain(|_, off| !off.is_empty());
    }

    /// What is off in `workspace`.
    pub fn names(&self, workspace: &str) -> impl Iterator<Item = &str> {
        self.0.get(workspace).into_iter().flatten().map(String::as_str)
    }
}

/// What Tandom keeps about the helpers, by their name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HelperSettings {
    /// Missing: [`When::Useful`].
    pub when: BTreeMap<String, When>,
    pub off: Off,
}

impl HelperSettings {
    pub fn when(&self, name: &str) -> When {
        self.when.get(name).copied().unwrap_or_default()
    }

    pub fn forget(&mut self, name: &str) {
        self.when.remove(name);
        self.off.forget(name);
    }
}

/// What the user fills in about a helper.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Draft {
    /// What it is for, on one line: the agent reads this to choose a helper.
    pub description: String,
    pub instructions: String,
    /// `haiku`, `sonnet`, ...; `None`: the one of the conversation.
    pub model: Option<String>,
    /// It gets no tools to edit files.
    pub look_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Helper {
    pub name: String,
    pub file: PathBuf,
    pub draft: Draft,
    /// Its file has a `tools:` list of its own, which decides what it may do.
    pub own_tools: bool,
}

/// `~/.claude/agents`, where Claude Code looks for the user's own subagents.
pub fn dir() -> PathBuf {
    dirs::home_dir().unwrap_or_default().join(".claude").join("agents")
}

/// *blocking*. The helpers directly under `dir`, by name. Empty when it can not be read.
pub fn list(dir: &Path) -> Vec<Helper> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut helpers: Vec<Helper> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == "md"))
        .filter_map(|path| parse(&std::fs::read_to_string(&path).ok()?, path))
        .collect();
    helpers.sort_by(|a, b| a.name.cmp(&b.name));
    helpers.dedup_by(|a, b| a.name == b.name);
    helpers
}

/// The helpers as the `@` list shows them.
pub fn entries(helpers: &[Helper]) -> Vec<AgentEntry> {
    helpers.iter().map(|h| AgentEntry { name: h.name.clone(), description: h.draft.description.clone() }).collect()
}

fn tools(list: &str) -> Vec<String> {
    list.trim_matches(['[', ']']).split(',').map(|tool| tool.trim().trim_matches(['"', '\'']).to_string()).filter(|tool| !tool.is_empty()).collect()
}

fn parse(text: &str, file: PathBuf) -> Option<Helper> {
    let (front, body) = frontmatter::split(text)?;
    let name = front.get("name").filter(|name| is_command_name(name))?;
    let denied = tools(&front.get("disallowedTools").unwrap_or_default());
    Some(Helper {
        name,
        file,
        own_tools: front.get("tools").is_some_and(|tools| !tools.is_empty()),
        draft: Draft {
            description: front.get("description").unwrap_or_default(),
            instructions: body.trim().to_string(),
            model: front.get("model").filter(|model| !model.is_empty() && model != "inherit"),
            look_only: ["Edit", "Write"].iter().all(|tool| denied.iter().any(|denied| denied == tool)),
        },
    })
}

/// `text` (a helper's file, or nothing for a new one) with what `draft` says. Everything else in
/// it, such as a colour or a list of tools, stays as it is.
fn written(text: &str, name: &str, draft: &Draft) -> String {
    let (mut front, _) = frontmatter::split(text).unwrap_or_default();
    let old = parse(text, PathBuf::new()).map(|helper| helper.draft);
    if old.is_none() {
        front.set("name", Some(name.to_string()));
    }
    if old.as_ref().is_none_or(|old| old.description != one_line(&draft.description)) {
        front.set_text("description", &draft.description);
    }
    if old.as_ref().map(|old| &old.model) != Some(&draft.model) {
        front.set("model", draft.model.clone());
    }
    if old.as_ref().is_some_and(|old| old.look_only) != draft.look_only {
        let now = front.get("disallowedTools").unwrap_or_default();
        let mut denied: Vec<String> = tools(&now).into_iter().filter(|tool| !EDIT_TOOLS.contains(&tool.as_str())).collect();
        if draft.look_only {
            denied.extend(EDIT_TOOLS.map(String::from));
        }
        front.set("disallowedTools", (!denied.is_empty()).then(|| denied.join(", ")));
    }
    front.with_body(&draft.instructions)
}

fn check(draft: &Draft) -> Result<(), String> {
    if draft.description.trim().is_empty() {
        return Err("Say what the helper is for: the agent reads that to know when to ask it.".into());
    }
    if draft.instructions.trim().is_empty() {
        return Err("Give the helper instructions.".into());
    }
    Ok(())
}

/// *blocking*. Makes a helper in `dir`; the name it got.
pub fn create(dir: &Path, name: &str, draft: &Draft) -> Result<String, String> {
    let name = slugify(name);
    if name.is_empty() {
        return Err("Give the helper a name.".into());
    }
    if BUILT_IN.contains(&name.as_str()) {
        return Err(format!("Claude Code has a helper named \"{name}\" itself. Choose another name."));
    }
    check(draft)?;
    let file = dir.join(format!("{name}.md"));
    if file.exists() || list(dir).iter().any(|helper| helper.name == name) {
        return Err(format!("A helper named \"{name}\" already exists."));
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    std::fs::write(&file, written("", &name, draft)).map_err(|e| format!("Could not write {}: {e}", file.display()))?;
    Ok(name)
}

/// *blocking*. Changes a helper's file.
pub fn save(helper: &Helper, draft: &Draft) -> Result<(), String> {
    check(draft)?;
    let text = std::fs::read_to_string(&helper.file).map_err(|e| format!("Could not read {}: {e}", helper.file.display()))?;
    std::fs::write(&helper.file, written(&text, &helper.name, draft)).map_err(|e| format!("Could not write {}: {e}", helper.file.display()))
}

/// *blocking*. Removes a helper's file.
pub fn delete(file: &Path) -> Result<(), String> {
    std::fs::remove_file(file).map_err(|e| format!("Could not remove {}: {e}", file.display()))
}

/// The helpers turned off in `workspace`.
pub fn denied(helpers: &[Helper], settings: &HelperSettings, workspace: &str) -> Vec<String> {
    helpers.iter().map(|helper| &helper.name).filter(|name| !settings.off.is_on(name, workspace)).cloned().collect()
}

/// What a session of `workspace` is told about the helpers; empty when there is nothing to say.
pub fn instructions(helpers: &[Helper], settings: &HelperSettings, workspace: &str) -> String {
    let names = |when: When| {
        let names: Vec<String> = helpers
            .iter()
            .filter(|helper| settings.when(&helper.name) == when && settings.off.is_on(&helper.name, workspace))
            .map(|helper| format!("`{}`", helper.name))
            .collect();
        (!names.is_empty()).then(|| names.join(", "))
    };
    let mut parts = Vec::new();
    if let Some(names) = names(When::EveryChange) {
        parts.push(format!(
            "The user wants these subagents to look at every change to code: {names}. Each time you changed code and think the work is \
             done, start each of them with the Agent tool before you give your final answer; side by side when there are more. Do this \
             also for a small change, and when you are sure of it. Skip it only when no code changed (an answer, a plan, only text). Tell \
             them what the user asked for, which repositories and files changed, and how to see it work, not that you think it is right. \
             Fix the real problems they find, then ask those who found some once more; stop after two rounds and report what is left. End \
             with one line per subagent: what it checked and what it found."
        ));
    }
    if let Some(names) = names(When::Called) {
        parts.push(format!("Start these subagents only when the user names them, never on your own initiative: {names}."));
    }
    parts.join("\n\n")
}

/// A helper to start from; nothing is made until the user adds it.
pub struct Example {
    pub name: &'static str,
    /// For the user.
    pub about: &'static str,
    description: &'static str,
    instructions: &'static str,
    look_only: bool,
}

impl Example {
    pub fn draft(&self) -> Draft {
        Draft { description: self.description.into(), instructions: self.instructions.into(), model: None, look_only: self.look_only }
    }
}

pub const EXAMPLES: [Example; 3] = [
    Example {
        name: "tester",
        about: "Runs the tests and tries the change in the browser tab",
        description: "Tests a change that is finished: runs the tests of each repository and tries the change in the browser. Use it after code changed.",
        instructions: "You test a change that another agent made. You did not write it, so do not take its word that it works.

1. Find out what was asked and what changed: read the task you got, and `git status` and `git diff` in every repository.
2. Run the tests that go with it. A test suite can empty a database: first look at which database it uses. If that could be one with \
data the user needs, do not run it, and say so.
3. If the change can be seen in a page, try it in the browser the way a user would, when you have tools for that. Also try what can go \
wrong: an empty field, a wrong value, a narrow window. Look at the console for errors and failed requests.

Do not change any file. Report briefly: what you tried, what works, and for each problem how to see it happen, what you expected and \
what you got. Say plainly what you could not test. Do not report a problem you did not see.",
        look_only: true,
    },
    Example {
        name: "reviewer",
        about: "Looks for bugs, and for what was asked but not done",
        description: "Reviews a change that is finished for bugs and missing requirements, over all repositories. Use it after code changed.",
        instructions: "You review a change that another agent made, with a fresh look.

1. Read what was asked, and `git status` and `git diff` in every repository.
2. Read the code around each change, and the places that use what changed.
3. Look for: what was asked but is not done; mistakes that give a wrong result or a crash; a backend and a frontend that do not agree \
on a route, a field or a type; existing behaviour that breaks; code that does what the project already has something for.

Do not change any file. Check each finding in the code before you report it, and leave out matters of taste. Report the most serious \
first: the file and line, what goes wrong and when, and how to fix it. If you find nothing, say that in one line.",
        look_only: true,
    },
    Example {
        name: "security",
        about: "Checks logins, permissions and how data is handled",
        description: "Checks a change for security problems. Use it when a change touches logins, permissions, payments, uploads, personal data or input from users.",
        instructions: "You check a change for security problems.

1. Read `git status` and `git diff` in every repository, and the code around each change.
2. Look for: an action or a record someone can reach without the right permission, also by changing an id; input that ends up in a \
query, a command, a path or a page without being checked or escaped; secrets or personal data in code, logs or answers of the API; \
uploads that are not checked; a login, session or token that is handled less strictly than elsewhere in the project.

Do not change any file, and do not attack anything outside the user's own development site. Check each finding in the code before you \
report it. Report the most serious first: the file and line, what someone could do with it, and how to fix it. Say which parts a person \
should look at themselves.",
        look_only: true,
    },
];

const WRITER: &str = "You write subagents for Claude Code: a helper with one job, which another agent asks for help and which starts \
without knowing the conversation. You get a user's wish for one.

Answer with one JSON object and nothing else, no code fences:
{\"name\": \"one or two words, lower case, with dashes\", \"description\": \"one or two sentences for the agent that chooses: what it does \
and when to use it\", \"instructions\": \"the helper's own instructions, in Markdown: what its job is, the steps, what it must not do, and \
what to report\", \"lookOnly\": true when it only has to look and report, false when it has to edit files}

Write in the language of the wish; the name in English. Keep the instructions short and concrete, under 250 words. Add no demands the wish does \
not ask for.";

/// *blocking*. Lets Claude write a helper from the user's own words; its name and the rest.
/// Nothing is saved.
pub fn write_from(wish: &str, claude: &Writer) -> Result<(String, Draft), String> {
    let answer = claude.ask(WRITER, wish)?;
    read_written(&answer).ok_or_else(|| UNREADABLE.into())
}

pub(crate) const UNREADABLE: &str = "Claude gave an answer this app cannot read; try again.";

/// The JSON object in an answer, with or without words around it.
pub(crate) fn json_in(answer: &str) -> Option<serde_json::Value> {
    serde_json::from_str(answer.get(answer.find('{')?..=answer.rfind('}')?)?).ok()
}

fn read_written(answer: &str) -> Option<(String, Draft)> {
    let value = json_in(answer)?;
    let text = |key: &str| value.get(key).and_then(|v| v.as_str()).map(|text| text.trim().to_string()).filter(|text| !text.is_empty());
    let look_only = value.get("lookOnly").and_then(|v| v.as_bool()).unwrap_or(false);
    Some((slugify(&text("name")?), Draft { description: one_line(&text("description")?), instructions: text("instructions")?, model: None, look_only }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft() -> Draft {
        Draft { description: "Checks: \"all\" of it".into(), instructions: "Look.\n\n- well".into(), model: Some("haiku".into()), look_only: true }
    }

    #[test]
    fn a_helper_is_made_listed_changed_and_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("agents");
        assert!(list(&dir).is_empty());
        assert_eq!(create(&dir, "Code Checker", &draft()), Ok("code-checker".into()));
        assert!(create(&dir, "code checker", &draft()).unwrap_err().contains("already exists"));
        assert!(create(&dir, "Plan", &draft()).unwrap_err().contains("Claude Code"));
        assert!(create(&dir, "??", &draft()).is_err());
        assert!(create(&dir, "empty", &Draft::default()).is_err());

        let helpers = list(&dir);
        assert_eq!(helpers.len(), 1);
        assert_eq!((helpers[0].name.as_str(), &helpers[0].draft), ("code-checker", &draft()));
        let changed = Draft { model: None, look_only: false, ..draft() };
        save(&helpers[0], &changed).unwrap();
        assert_eq!(list(&dir)[0].draft, changed);
        assert!(!std::fs::read_to_string(&helpers[0].file).unwrap().contains("disallowedTools"));
        delete(&helpers[0].file).unwrap();
        assert!(list(&dir).is_empty());
    }

    #[test]
    fn a_change_keeps_what_else_is_in_a_file() {
        let text = "---\nname: php_expert\ndescription: >\n  Knows PHP:\n  all of it\ntools: Read, Grep\ncolor: blue\ndisallowedTools:\n  - WebFetch\n---\nOld.\n";
        let helper = parse(text, PathBuf::new()).unwrap();
        assert_eq!((helper.name.as_str(), helper.draft.description.as_str(), helper.own_tools), ("php_expert", "Knows PHP: all of it", true));
        let same = written(text, "php_expert", &helper.draft);
        assert!(same.contains("description: >\n  Knows PHP:\n  all of it\ntools: Read, Grep\ncolor: blue\ndisallowedTools:\n  - WebFetch\n---"), "{same}");
        let changed = written(text, "php_expert", &Draft { look_only: true, instructions: "New.".into(), ..helper.draft });
        assert!(changed.contains("color: blue\ndisallowedTools: WebFetch, Edit, Write, NotebookEdit\n---\n\nNew.\n"), "{changed}");
        // no frontmatter, or no name: not a subagent
        assert!(parse("Just text", PathBuf::new()).is_none() && parse("---\ndescription: x\n---\ny", PathBuf::new()).is_none());
    }

    #[test]
    fn sessions_hear_when_to_ask_which_helper() {
        let tmp = tempfile::tempdir().unwrap();
        for example in &EXAMPLES {
            create(tmp.path(), example.name, &example.draft()).unwrap();
        }
        let helpers = list(tmp.path());
        assert_eq!(helpers.len(), EXAMPLES.len());
        let mut settings = HelperSettings::default();
        assert_eq!(instructions(&helpers, &settings, "/shop"), "", "Claude Code chooses by itself");
        settings.when.insert("tester".into(), When::EveryChange);
        settings.when.insert("reviewer".into(), When::EveryChange);
        settings.when.insert("security".into(), When::Called);
        settings.when.insert("gone".into(), When::EveryChange);
        let told = instructions(&helpers, &settings, "/shop");
        assert!(told.contains("`reviewer`, `tester`") && told.contains("initiative: `security`") && !told.contains("gone"), "{told}");

        settings.off.set_on("tester", "/shop", false);
        assert!(!instructions(&helpers, &settings, "/shop").contains("tester") && instructions(&helpers, &settings, "/blog").contains("tester"));
        assert_eq!((denied(&helpers, &settings, "/shop"), denied(&helpers, &settings, "/blog")), (vec!["tester".to_string()], vec![]));
        settings.forget("tester");
        assert!(settings.off == Off::default() && settings.when("tester") == When::Useful);
    }

    #[test]
    fn what_claude_writes_is_read() {
        let answer = "Here it is:\n{\"name\": \"Copy Editor\", \"description\": \"Checks\\n texts\", \"instructions\": \"Read {all}.\", \"lookOnly\": true}";
        let (name, draft) = read_written(answer).unwrap();
        assert_eq!((name.as_str(), draft.description.as_str(), draft.instructions.as_str(), draft.look_only), ("copy-editor", "Checks texts", "Read {all}.", true));
        assert!(read_written("no").is_none() && read_written("{}").is_none() && read_written("} {").is_none());
    }
}
