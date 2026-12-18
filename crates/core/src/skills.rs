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
}
