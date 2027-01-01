//! What an agent may do without asking, per workspace: Claude Code's own permission rules, such as
//! `Bash(php artisan test:*)` or `WebFetch(domain:example.com)`.
//!
//! With a question whether a tool may run, the CLI says which rules would allow the call
//! (`permission_suggestions`); the "Always allow" button keeps exactly those ([`offered`]), so Tandom
//! never thinks up a wider one itself. Checked with Claude Code 2.1.358 on 2027-01-01: answered back in
//! `updatedPermissions` with the destination `session` they count at once and no file of the project is
//! written, and given at the start in `--settings` ([`settings_json`]) they count in a new session, also
//! with quotes, commas and (escaped) brackets in the command.

use serde_json::{json, Value};

/// Permission rules of one session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rules {
    /// As they are kept in the settings, see [`Rule`].
    pub allow: Vec<String>,
    /// `Agent(tester)`, `Skill(deploy)`: the helpers and skills that are off.
    pub deny: Vec<String>,
}

/// A rule taken apart; [`Rule::parse`] reads what [`std::fmt::Display`] writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub tool: String,
    /// What is between the brackets; `None`: every call of the tool.
    pub content: Option<String>,
}

impl std::fmt::Display for Rule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.content {
            Some(content) => write!(f, "{}({})", self.tool, content.replace('\\', "\\\\").replace('(', "\\(").replace(')', "\\)")),
            None => f.write_str(&self.tool),
        }
    }
}

impl Rule {
    pub fn parse(text: &str) -> Option<Rule> {
        let text = text.trim();
        let (tool, content) = match text.split_once('(') {
            Some((tool, rest)) => (tool, Some(unescape(rest.strip_suffix(')')?))),
            None => (text, None),
        };
        let named = !tool.is_empty() && tool.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '*'));
        (named && content.as_deref() != Some("")).then(|| Rule { tool: tool.to_string(), content })
    }

    /// It would let an agent run any command: that is Full access, which the user picks elsewhere. Tandom's
    /// own tools count too, as they type into terminals and remove worktrees.
    fn too_wide(&self) -> bool {
        let shell = matches!(self.tool.as_str(), "Bash" | "PowerShell" | "Monitor");
        let any = self.content.as_deref().is_none_or(|content| content.trim_matches([' ', '*', ':']).is_empty());
        (shell && any) || self.tool.contains('*') || self.tool.starts_with("mcp__tandom")
    }
}

fn unescape(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match chars.peek() {
            Some(&next) if c == '\\' && matches!(next, '\\' | '(' | ')') => {
                out.push(next);
                chars.next();
            }
            _ => out.push(c),
        }
    }
    out
}

/// The rules that keep `names` from being used: `Agent(tester)`, `Skill(deploy)`.
pub fn deny<'a>(tool: &str, names: impl Iterator<Item = &'a str>) -> Vec<String> {
    names.map(|name| Rule { tool: tool.to_string(), content: Some(name.to_string()) }.to_string()).collect()
}

/// A rule the user typed; a plain command (`npm run lint`) is one for the shell.
pub fn typed(text: &str) -> Result<String, String> {
    let text = text.trim();
    let first = text.split_whitespace().next().unwrap_or_default();
    // Tools start with a capital, or are `mcp__server__tool`.
    let command = first.starts_with(|c: char| c.is_ascii_lowercase() || matches!(c, '.' | '/')) && !first.starts_with("mcp__") && !first.contains('(');
    let rule = if command { Some(Rule { tool: "Bash".into(), content: Some(text.to_string()) }) } else { Rule::parse(text) };
    let rule = rule.ok_or("Write it as Tool(what), for example Bash(php artisan test:*).")?;
    if rule.too_wide() {
        return Err("That would allow any command. Choose Full access for the session if you want that.".into());
    }
    Ok(rule.to_string())
}

/// The rules "Always allow" would keep for a question, from the CLI's `permission_suggestions`. Empty when
/// it does not suggest plain rules for all of it (another mode, another folder) or one is too wide.
pub fn offered(suggestions: &Value) -> Vec<String> {
    let mut rules = Vec::new();
    for suggestion in suggestions.as_array().map(Vec::as_slice).unwrap_or_default() {
        let text = |key: &str| suggestion.get(key).and_then(Value::as_str);
        let (Some("addRules"), Some("allow"), Some(list)) = (text("type"), text("behavior"), suggestion.get("rules").and_then(Value::as_array)) else {
            return Vec::new();
        };
        for rule in list {
            let Some(tool) = rule.get("toolName").and_then(Value::as_str) else {
                return Vec::new();
            };
            let rule = Rule { tool: tool.to_string(), content: rule.get("ruleContent").and_then(Value::as_str).map(String::from) };
            if rule.too_wide() {
                return Vec::new();
            }
            let rule = rule.to_string();
            if !rules.contains(&rule) {
                rules.push(rule);
            }
        }
    }
    rules
}

/// `updatedPermissions` of an answer: `rules` count for the rest of the session.
pub(crate) fn for_session(rules: &[String]) -> Value {
    let rules: Vec<Value> = rules
        .iter()
        .filter_map(|rule| Rule::parse(rule))
        .map(|rule| match rule.content {
            Some(content) => json!({ "toolName": rule.tool, "ruleContent": content }),
            None => json!({ "toolName": rule.tool }),
        })
        .collect();
    json!([{ "type": "addRules", "rules": rules, "behavior": "allow", "destination": "session" }])
}

/// The `--settings` value: allows `rules`, and leaves the lines that name Claude as an author out of
/// commits and pull requests (empty texts do that; checked with Claude Code 2.1.358 on 2027-01-01).
pub(crate) fn settings_json(rules: &[String]) -> String {
    let mut settings = json!({ "attribution": { "commit": "", "pr": "" } });
    if !rules.is_empty() {
        settings["permissions"] = json!({ "allow": rules });
    }
    settings.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rule_is_read_as_it_is_written() {
        for (tool, content) in [("Bash", Some(r#"php -r 'echo strlen("a,b (c)\n");'"#)), ("WebFetch", Some("domain:example.com")), ("WebSearch", None)] {
            let rule = Rule { tool: tool.into(), content: content.map(String::from) };
            assert_eq!(Rule::parse(&rule.to_string()), Some(rule));
        }
        assert_eq!(Rule { tool: "Bash".into(), content: Some("f(x)".into()) }.to_string(), r"Bash(f\(x\))");
        assert!(["", "Bash(", "Bash()", "two words", "(x)"].into_iter().all(|text| Rule::parse(text).is_none()));
    }

    #[test]
    fn what_allows_everything_is_refused() {
        assert_eq!(typed(" Bash(php artisan test:*) "), Ok("Bash(php artisan test:*)".into()));
        assert_eq!(typed("npm run lint:*"), Ok("Bash(npm run lint:*)".into()), "a plain command");
        assert_eq!(typed("./make (all)"), Ok("Bash(./make \\(all\\))".into()));
        assert!(typed("Bash(php artisan test").unwrap_err().contains("Tool(what)"));
        for wide in ["Bash", "Bash(*)", "Bash(:*)", "mcp__tandom__terminal_run", "mcp__*"] {
            assert!(typed(wide).unwrap_err().contains("any command"), "{wide}");
        }
        assert!(typed("mcp__docs__search").is_ok());
    }

    #[test]
    fn only_plain_rules_are_offered() {
        let suggestion = |rules: Value| json!({ "type": "addRules", "rules": rules, "behavior": "allow", "destination": "localSettings" });
        let two = json!([suggestion(json!([{ "toolName": "Bash", "ruleContent": "php -v" }, { "toolName": "Bash", "ruleContent": "php -m" }]))]);
        assert_eq!(offered(&two), ["Bash(php -v)", "Bash(php -m)"]);
        assert!(offered(&json!([suggestion(json!([{ "toolName": "Bash" }]))])).is_empty());
        assert!(offered(&json!([suggestion(json!([{ "toolName": "mcp__tandom__terminal_run" }]))])).is_empty());
        let mode = json!({ "type": "setMode", "mode": "acceptEdits", "destination": "session" });
        assert!(offered(&json!([suggestion(json!([{ "toolName": "Bash", "ruleContent": "ls" }])), mode])).is_empty());
        assert!(offered(&Value::Null).is_empty());
    }

    #[test]
    fn rules_go_to_the_cli_in_its_own_shape() {
        let rules = [r"Bash(f\(x\))".to_string(), "WebSearch".to_string()];
        assert_eq!(
            for_session(&rules),
            json!([{ "type": "addRules", "rules": [{ "toolName": "Bash", "ruleContent": "f(x)" }, { "toolName": "WebSearch" }], "behavior": "allow", "destination": "session" }])
        );
        let settings = |rules: &[String]| serde_json::from_str::<Value>(&settings_json(rules)).unwrap();
        assert_eq!(settings(&rules)["permissions"]["allow"], json!([r"Bash(f\(x\))", "WebSearch"]));
        assert_eq!(settings(&[]), json!({ "attribution": { "commit": "", "pr": "" } }));
    }
}
