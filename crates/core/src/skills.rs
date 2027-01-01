//! The user's own Claude Code skills: `~/.claude/skills/<name>/SKILL.md`, listed, created and
//! removed from the settings dialog. Project skills live in the repo itself, under
//! `.claude/skills`, and need no app support: they are just files.

use std::path::{Path, PathBuf};

use crate::frontmatter;

/// A skill found under `~/.claude/skills/*/SKILL.md` ([`list_skills`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillEntry {
    /// The folder name, e.g. `code-review`.
    pub name: String,
    pub dir: PathBuf,
    /// Its frontmatter `description:`, else the first non-empty, non-heading line of the body.
    pub description: String,
    /// Everything below the frontmatter.
    pub instructions: String,
    /// Claude does not use it by itself, only when the user types it.
    pub only_called: bool,
    /// How many other files and folders are in its folder.
    pub others: usize,
}

/// What the user fills in about a skill.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillDraft {
    /// When to use it, on one line.
    pub description: String,
    pub instructions: String,
    pub only_called: bool,
}

impl SkillEntry {
    fn read(name: String, dir: PathBuf) -> Option<SkillEntry> {
        let text = std::fs::read_to_string(dir.join("SKILL.md")).ok()?;
        let others = std::fs::read_dir(&dir).map_or(0, |files| files.flatten().filter(|f| f.file_name() != "SKILL.md" && f.file_name() != ".DS_Store").count());
        let (front, body) = frontmatter::split(&text).unwrap_or_else(|| (Default::default(), text.clone()));
        Some(SkillEntry {
            name,
            dir,
            description: skill_description(&text),
            instructions: body.trim().to_string(),
            only_called: front.get("disable-model-invocation").as_deref() == Some("true"),
            others,
        })
    }

    pub fn draft(&self) -> SkillDraft {
        SkillDraft { description: self.description.clone(), instructions: self.instructions.clone(), only_called: self.only_called }
    }
}

/// `~/.claude/skills`, where Claude Code looks for the user's own skills.
pub fn claude_skills_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_default().join(".claude").join("skills")
}

/// Every skill found directly under `dir` (normally [`claude_skills_dir`]), by name. Empty when
/// the folder does not exist or can not be read.
pub fn list_skills(dir: &Path) -> Vec<SkillEntry> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut skills: Vec<SkillEntry> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|entry| {
            let dir = entry.path();
            SkillEntry::read(entry.file_name().to_string_lossy().into_owned(), dir)
        })
        .collect();
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

/// A `SKILL.md`'s frontmatter `description:`, else its first non-empty, non-heading line.
pub fn skill_description(text: &str) -> String {
    let (front, body) = frontmatter::split(text).unwrap_or_else(|| (Default::default(), text.to_string()));
    front
        .get("description")
        .unwrap_or_else(|| body.lines().map(str::trim).find(|line| !line.is_empty() && !line.starts_with('#')).unwrap_or_default().to_string())
}

/// `name` as a folder-safe slug: lower case, runs of anything but letters and digits become one
/// `-`, no leading or trailing `-`.
pub fn slugify(name: &str) -> String {
    let mut slug = String::new();
    let mut at_dash = true;
    for ch in name.to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            at_dash = false;
        } else if !at_dash {
            slug.push('-');
            at_dash = true;
        }
    }
    slug.trim_end_matches('-').to_string()
}

fn check(draft: &SkillDraft) -> Result<(), String> {
    if draft.description.trim().is_empty() {
        return Err("Say when to use the skill: Claude reads that to choose it.".into());
    }
    if draft.instructions.trim().is_empty() {
        return Err("Give the skill instructions.".into());
    }
    Ok(())
}

/// `text` (a `SKILL.md`, or nothing for a new one) with what `draft` says; other fields stay.
fn written(text: &str, name: &str, draft: &SkillDraft) -> String {
    let (mut front, _) = frontmatter::split(text).unwrap_or_default();
    if text.is_empty() {
        front.set("name", Some(name.to_string()));
    }
    if text.is_empty() || skill_description(text) != frontmatter::one_line(&draft.description) {
        front.set_text("description", &draft.description);
    }
    if (front.get("disable-model-invocation").as_deref() == Some("true")) != draft.only_called {
        front.set("disable-model-invocation", draft.only_called.then(|| "true".to_string()));
    }
    front.with_body(&draft.instructions)
}

/// *blocking*. Makes `<dir>/<slugified name>/SKILL.md` (`dir` is normally [`claude_skills_dir`]); the name it got.
pub fn create_skill(dir: &Path, name: &str, draft: &SkillDraft) -> Result<String, String> {
    let slug = slugify(name);
    if slug.is_empty() {
        return Err("Give the skill a name.".to_string());
    }
    check(draft)?;
    let dir = dir.join(&slug);
    if dir.exists() {
        return Err(format!("A skill named \"{slug}\" already exists."));
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    std::fs::write(dir.join("SKILL.md"), written("", &slug, draft)).map_err(|e| format!("Could not write SKILL.md: {e}"))?;
    Ok(slug)
}

/// *blocking*. Changes a skill's `SKILL.md`; the other files in its folder stay.
pub fn save_skill(skill: &SkillEntry, draft: &SkillDraft) -> Result<(), String> {
    check(draft)?;
    let file = skill.dir.join("SKILL.md");
    let text = std::fs::read_to_string(&file).map_err(|e| format!("Could not read {}: {e}", file.display()))?;
    std::fs::write(&file, written(&text, &skill.name, draft)).map_err(|e| format!("Could not write {}: {e}", file.display()))
}

/// A skill to start from; nothing is made until the user adds it.
pub struct SkillExample {
    pub name: &'static str,
    /// For the user.
    pub about: &'static str,
    description: &'static str,
    instructions: &'static str,
}

impl SkillExample {
    pub fn draft(&self) -> SkillDraft {
        SkillDraft { description: self.description.into(), instructions: self.instructions.into(), only_called: false }
    }
}

pub const SKILL_EXAMPLES: [SkillExample; 3] = [
    SkillExample {
        name: "find-the-cause",
        about: "See a bug happen and find its cause before changing anything",
        description: "Use when the user reports a bug or something that fails: find the cause before changing code.",
        instructions: "1. See it happen first: with a test, a command or the page. If you can not, say what you tried and ask for what you miss.
2. Follow it back to the place where it first goes wrong, not where it shows. Say how you know that is the cause.
3. Look whether the same mistake is in other places, also in the other repositories.
4. Fix the cause, not the symptom, with the smallest change that does it.
5. Show that it works: do the same as in step 1 again, and add a test when the project has tests for that part.

Report the cause in one or two sentences before you say what you changed.",
    },
    SkillExample {
        name: "client-update",
        about: "Explain a change to a client, without technical words",
        description: "Use when the user wants a message for a client or a colleague who is no developer about what changed.",
        instructions: "Read what was asked and what changed in every repository (`git log` and `git diff` against the base branch).

Write a short message in the language the client uses:
- what they can do now, or what no longer goes wrong, from their point of view
- where to find it and how to try it, in a few steps
- what they still have to do or decide, if anything

No file names, no technical words, no promises about what is not done. At most ten lines. Show it in the conversation; do not send it.",
    },
    SkillExample {
        name: "release-notes",
        about: "Write what is new since the last release",
        description: "Use when the user asks for release notes or a changelog.",
        instructions: "1. Find the last release in each repository (`git describe --tags --abbrev=0`) and read the commits and merged pull requests since. Without a \
tag, ask from where.
2. Group what users notice under New, Better and Fixed. Put what belongs together over several repositories in one line. Leave out work they do \
not notice, except what they must do for the update.
3. One line each, in plain words, starting with what it does for the user.

Follow the style of earlier release notes or a `CHANGELOG.md` when there are. Show the text first; only change a file when asked.",
    },
];

const WRITER: &str = "You write skills for Claude Code: a fixed way of working that Claude follows when the task calls for it. You get a user's \
wish for one.

Answer with one JSON object and nothing else, no code fences:
{\"name\": \"one to three words, lower case, with dashes\", \"description\": \"one or two sentences that start with when to use it\", \
\"instructions\": \"the way of working, in Markdown: the steps, what to watch for, and what the result looks like\"}

Write in the language of the wish; the name in English. Keep the instructions short and concrete, under 250 words. Add no demands the wish does not ask for.";

/// *blocking*. Lets Claude write a skill from the user's own words; its name and the rest. Nothing is saved.
pub fn write_skill_from(wish: &str, claude: &crate::commit_message::Writer) -> Result<(String, SkillDraft), String> {
    let answer = claude.ask(WRITER, wish)?;
    read_written(&answer).ok_or_else(|| crate::helpers::UNREADABLE.into())
}

fn read_written(answer: &str) -> Option<(String, SkillDraft)> {
    let value = crate::helpers::json_in(answer)?;
    let text = |key: &str| value.get(key).and_then(|v| v.as_str()).map(|text| text.trim().to_string()).filter(|text| !text.is_empty());
    Some((slugify(&text("name")?), SkillDraft { description: frontmatter::one_line(&text("description")?), instructions: text("instructions")?, only_called: false }))
}

/// Deletes a skill's folder ([`SkillEntry::dir`]) with everything in it.
pub fn delete_skill(dir: &Path) -> Result<(), String> {
    std::fs::remove_dir_all(dir).map_err(|e| format!("Could not remove {}: {e}", dir.display()))
}

/// Something to type after a `/` in the Claude input: a skill or a custom command
/// ([`slash_commands`], or a name the CLI itself reported).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SlashCommand {
    /// Without the `/`: `code-review`.
    pub name: String,
    /// One line about it; empty when nothing says.
    pub description: String,
    /// What can be typed after it (`[low|high] [<pr#>]`); empty when nothing says.
    pub hint: String,
    /// Other names it goes by, without the `/`.
    pub aliases: Vec<String>,
}

/// A subagent a prompt can name with `@agent-<name>`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentEntry {
    pub name: String,
    pub description: String,
}

/// What the CLI itself says a prompt can use ([`crate::api::read_catalog`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Catalog {
    /// Skills, custom commands, those of plugins and the built-in ones, in the CLI's order.
    pub commands: Vec<SlashCommand>,
    pub agents: Vec<AgentEntry>,
}

/// How deep `.claude/commands` is searched: commands may sit in folders (`frontend/test.md`).
const COMMAND_DEPTH: usize = 3;

/// The skills and custom commands found on disk for a session: under `.claude/skills` and
/// `.claude/commands` of each of `projects` (the ticket folder and its repos) and then of `home`.
/// A project's come first, and a name found twice is listed once, as its first. This is what
/// can be known before the CLI has started; once it has, its own list says what else there is
/// (plugins, built-in commands).
pub fn slash_commands(home: &Path, projects: &[PathBuf]) -> Vec<SlashCommand> {
    let mut found: Vec<SlashCommand> = Vec::new();
    for base in projects.iter().map(PathBuf::as_path).chain([home]) {
        let claude = base.join(".claude");
        let mut here: Vec<SlashCommand> = list_skills(&claude.join("skills"))
            .into_iter()
            .map(|skill| SlashCommand { name: skill.name, description: skill.description, ..Default::default() })
            .collect();
        collect_commands(&claude.join("commands"), COMMAND_DEPTH, &mut here);
        here.sort_by(|a, b| a.name.cmp(&b.name));
        for command in here {
            if !found.iter().any(|known| known.name == command.name) {
                found.push(command);
            }
        }
    }
    found
}

/// The `*.md` files under `dir` as commands named after the file, `depth` folders deep.
fn collect_commands(dir: &Path, depth: usize, into: &mut Vec<SlashCommand>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if depth > 1 {
                collect_commands(&path, depth - 1, into);
            }
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|s| s.to_str()).filter(|name| is_command_name(name)) else {
            continue;
        };
        let description = std::fs::read_to_string(&path).map(|text| skill_description(&text)).unwrap_or_default();
        into.push(SlashCommand { name: name.to_string(), description, ..Default::default() });
    }
}

/// Whether `name` can be typed after a `/` as one word: no white space, no `/`, not empty.
pub fn is_command_name(name: &str) -> bool {
    !name.is_empty() && !name.chars().any(|c| c.is_whitespace() || c.is_control() || c == '/')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_new_skill(dir: &Path, name: &str) -> Result<String, String> {
        create_skill(dir, name, &SkillDraft { description: name.into(), instructions: "Do it.".into(), only_called: false })
    }

    #[test]
    fn a_changed_skill_keeps_its_other_fields_and_files() {
        let tmp = tempfile::tempdir().unwrap();
        for example in &SKILL_EXAMPLES {
            assert_eq!(create_skill(tmp.path(), example.name, &example.draft()).as_deref(), Ok(example.name));
        }
        let dir = tmp.path().join("deploy");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), "---\nname: deploy\nallowed-tools: Bash(ls *)\n---\n# Deploy\n\nShip it.\n").unwrap();
        std::fs::write(dir.join("steps.md"), "x").unwrap();
        let skill = list_skills(tmp.path()).into_iter().find(|skill| skill.name == "deploy").unwrap();
        assert_eq!((skill.description.as_str(), skill.only_called, skill.others), ("Ship it.", false, 1));
        save_skill(&skill, &SkillDraft { only_called: true, ..skill.draft() }).unwrap();
        let text = std::fs::read_to_string(dir.join("SKILL.md")).unwrap();
        assert_eq!(text, "---\nname: deploy\nallowed-tools: Bash(ls *)\ndisable-model-invocation: true\n---\n\n# Deploy\n\nShip it.\n");
        let skill = list_skills(tmp.path()).into_iter().find(|skill| skill.name == "deploy").unwrap();
        save_skill(&skill, &SkillDraft { description: "Ships: all".into(), only_called: false, ..skill.draft() }).unwrap();
        let text = std::fs::read_to_string(dir.join("SKILL.md")).unwrap();
        assert!(text.contains("description: \"Ships: all\"") && !text.contains("disable-model"), "{text}");
        assert!(save_skill(&skill, &SkillDraft::default()).is_err() && dir.join("steps.md").exists());
    }

    #[test]
    fn slugs_are_lower_case_with_single_dashes() {
        assert_eq!(slugify("Code Review!"), "code-review");
        assert_eq!(slugify("  --PHP  8.3 upgrade--  "), "php-8-3-upgrade");
        assert_eq!(slugify("!!!"), "");
    }

    #[test]
    fn description_comes_from_frontmatter_or_the_first_line() {
        assert_eq!(skill_description("---\nname: x\ndescription: \"Reviews code\"\n---\n\n# X\n"), "Reviews code");
        assert_eq!(skill_description("# Title\n\nFirst line.\nSecond."), "First line.");
        assert_eq!(skill_description("---\nname: x\n---\n# X\n\nBody"), "Body");
        assert_eq!(skill_description(""), "");
    }

    #[test]
    fn skills_are_written_listed_and_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("skills");
        assert!(list_skills(&root).is_empty());

        write_new_skill(&root, "Code Review").unwrap();
        write_new_skill(&root, "Add tests").unwrap();
        assert_eq!(write_new_skill(&root, "code review"), Err("A skill named \"code-review\" already exists.".to_string()));
        assert_eq!(write_new_skill(&root, "???"), Err("Give the skill a name.".to_string()));
        // a folder without SKILL.md is not a skill
        std::fs::create_dir_all(root.join("empty")).unwrap();

        let skills = list_skills(&root);
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["add-tests", "code-review"]);
        assert_eq!(skills[1].description, "Code Review");

        delete_skill(&skills[0].dir).unwrap();
        assert_eq!(list_skills(&root).len(), 1);
        assert!(delete_skill(&root.join("gone")).is_err());
    }

    #[test]
    fn slash_commands_are_the_skills_and_commands_of_the_projects_then_home() {
        let tmp = tempfile::tempdir().unwrap();
        let (home, repo) = (tmp.path().join("home"), tmp.path().join("ticket").join("backend"));
        assert!(slash_commands(&home, std::slice::from_ref(&repo)).is_empty());

        write_new_skill(&home.join(".claude").join("skills"), "Review").unwrap();
        write_new_skill(&repo.join(".claude").join("skills"), "Deploy").unwrap();
        write_new_skill(&repo.join(".claude").join("skills"), "Review").unwrap();
        let commands = repo.join(".claude").join("commands");
        std::fs::create_dir_all(commands.join("frontend")).unwrap();
        std::fs::write(commands.join("fix-issue.md"), "---\ndescription: Fix an issue\n---\nFix $ARGUMENTS").unwrap();
        std::fs::write(commands.join("frontend").join("test.md"), "Run the frontend tests.").unwrap();
        std::fs::write(commands.join("two words.md"), "Not one word.").unwrap();
        std::fs::write(commands.join("notes.txt"), "Not a command.").unwrap();
        std::fs::create_dir_all(home.join(".claude").join("commands")).unwrap();
        std::fs::write(home.join(".claude").join("commands").join("standup.md"), "# Standup\n\nWhat I did.").unwrap();

        let found = slash_commands(&home, &[tmp.path().join("ticket"), repo]);
        let list: Vec<(&str, &str)> = found.iter().map(|c| (c.name.as_str(), c.description.as_str())).collect();
        assert_eq!(
            list,
            [
                ("deploy", "Deploy"),
                ("fix-issue", "Fix an issue"),
                // the repo's own skill, not the one of the same name in the home folder
                ("review", "Review"),
                ("test", "Run the frontend tests."),
                ("standup", "What I did."),
            ]
        );
    }
}
