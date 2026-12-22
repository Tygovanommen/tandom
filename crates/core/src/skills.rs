//! The user's own Claude Code skills: `~/.claude/skills/<name>/SKILL.md`, listed, created and
//! removed from the settings dialog. Project skills live in the repo itself, under
//! `.claude/skills`, and need no app support: they are just files.

use std::path::{Path, PathBuf};

/// A skill found under `~/.claude/skills/*/SKILL.md` ([`list_skills`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillEntry {
    /// The folder name, e.g. `code-review`.
    pub name: String,
    pub dir: PathBuf,
    /// Its frontmatter `description:`, else the first non-empty, non-heading line of the body.
    pub description: String,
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
            let text = std::fs::read_to_string(dir.join("SKILL.md")).ok()?;
            let name = entry.file_name().to_string_lossy().into_owned();
            Some(SkillEntry { name, dir, description: skill_description(&text) })
        })
        .collect();
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

/// A `SKILL.md`'s frontmatter `description:`, else its first non-empty, non-heading line.
pub fn skill_description(text: &str) -> String {
    let mut body = text;
    if let Some(rest) = text.strip_prefix("---\n") {
        if let Some((frontmatter, after)) = rest.split_once("\n---") {
            for line in frontmatter.lines() {
                if let Some(value) = line.strip_prefix("description:") {
                    return value.trim().trim_matches('"').to_string();
                }
            }
            body = after;
        }
    }
    body.lines().map(str::trim).find(|line| !line.is_empty() && !line.starts_with('#')).unwrap_or_default().to_string()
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

/// Writes `<dir>/<slugified name>/SKILL.md` from a minimal template (`dir` is normally
/// [`claude_skills_dir`]). Refuses a name that slugifies to nothing, or a skill that already
/// exists.
pub fn write_new_skill(dir: &Path, name: &str) -> Result<(), String> {
    let slug = slugify(name);
    if slug.is_empty() {
        return Err("Give the skill a name.".to_string());
    }
    let dir = dir.join(&slug);
    if dir.exists() {
        return Err(format!("A skill named \"{slug}\" already exists."));
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    let template = format!(
        "---\nname: {slug}\ndescription: {name}\n---\n\n# {name}\n\nDescribe when Claude should use this skill, and what it should do.\n"
    );
    std::fs::write(dir.join("SKILL.md"), template).map_err(|e| format!("Could not write SKILL.md: {e}"))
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
