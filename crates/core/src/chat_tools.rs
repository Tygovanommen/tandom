//! Tandom's tools ([`crate::app_tools`]) as a conversation in Chats has them. It is in no worktree, so
//! each tool that works in one must be told which (`worktree`): a project is then only touched when the
//! agent names it, which it is told to do only when the user did. There is no default, not even the
//! worktree on screen.

use std::path::Path;

use serde_json::{json, Value};

use crate::app_tools::Access;

/// Whether the agent in `dir` is a conversation in Chats.
pub fn is_chat(dir: &Path) -> bool {
    dir == crate::model::chats_dir()
}

/// Whether `tool` works in one worktree, which a chat must name. The others are about Tandom itself.
pub fn needs_worktree(tool: &str) -> bool {
    !tool.starts_with("workspace_") && !tool.starts_with("worktree_")
}

/// The rules with which a chat reads in the projects folder without asking: to see how the other projects
/// are laid out when it starts a new one. They also cover `ls` and `cat`; git, commands and every change
/// still ask (checked with Claude Code 2.1.358 on 2027-01-01). Not for a folder that holds the whole home folder.
pub fn look_rules(projects_dir: &Path) -> Vec<String> {
    let home = dirs::home_dir().unwrap_or_default();
    if !projects_dir.is_absolute() || home.starts_with(projects_dir) {
        return Vec::new();
    }
    // the CLI compares real paths too (`/private/tmp` for `/tmp`)
    let mut dirs = vec![projects_dir.to_path_buf()];
    dirs.extend(projects_dir.canonicalize().ok().filter(|real| real != projects_dir && !home.starts_with(real)));
    let dirs = dirs.iter().map(|dir| dir.display().to_string()).filter(|dir| !dir.contains(['*', '?', '[', ']', '{', '}', '!', '\\']));
    // (`//` is the root of the disk in such a rule)
    dirs.map(|dir| crate::rules::Rule { tool: "Read".into(), content: Some(format!("/{}/**", dir.trim_end_matches('/'))) }.to_string()).collect()
}

/// What a chat is told about the projects folder.
pub fn projects_note(projects_dir: &Path) -> String {
    let dir = projects_dir.display();
    format!(
        "The user's projects are in {dir}. A new project goes there, unless they say otherwise: {dir}/<name>/.workspace.json with \
{{\"name\": \"<name>\", \"repos\": {{\"<name>\": {{}}}}}}, and the git repository in {dir}/<name>/main. Then open {dir}/<name> with \
Tandom's workspace_open; if you do not have that tool, say that the user can open it with Open folder in the menu at the top left. If your \
sandbox keeps you from writing there, do not make it elsewhere: say that it needs Full access, or Claude as the agent. To look around in {dir}, use your file tools, ls and cat: those do not ask the user for permission. git and \
anything that changes something do, so look with separate commands, and make a new project in as few commands as you can."
    )
}

/// What the server tells a chat about itself, instead of what an agent in a worktree hears.
const INSTRUCTIONS: &str = "Tandom is the app the user has this conversation in. They build software in it: a project is a workspace, \
and each ticket in it a worktree, with an editor, browser tabs, terminal tabs and agents of its own. You are in none of them. \
workspace_list gives all workspaces and worktrees and what the user has on screen now: call it when they ask about Tandom or \
about what is open, or say \"this project\", \"this page\" or \"this file\".\n\
\n\
Leave the projects alone unless the user's message is about one: they name it, or say something like \"this project\", \"in the \
app\" or \"what I have open\". That a project is on screen is no reason to use it. \"Create a button\" is a question on its own: \
answer it with an example in the conversation, and do not look in a project for its framework or style. When it could well be \
meant for a project, answer it on its own and offer in one sentence to put it there.\n\
\n\
The tools for browser tabs, terminal tabs, files and the editor take the worktree they are for (worktree). Once the user \
brought a project up, it stays the subject until they move on to something else. Your working directory is not the project: use \
absolute paths, and read the project's CLAUDE.md or AGENTS.md, if it has one, before you change anything in it.";
/// More of [`INSTRUCTIONS`], for a chat that has the tools for it.
const WORKSPACE_INSTRUCTIONS: &str = " When the user asks for it, workspace_open and workspace_close open and close a project, \
worktree_create makes a worktree and worktree_finish removes one. For more than a small change in a project, offer to make a \
worktree with the task as its prompt: an agent there has the project at hand, and the user reads the prompt and sends it. \
terminal_run runs a command in a terminal tab of a worktree.";

pub(crate) fn instructions(access: Access) -> String {
    match access {
        Access::All => format!("{INSTRUCTIONS}{WORKSPACE_INSTRUCTIONS}"),
        Access::NoCommands | Access::Look => INSTRUCTIONS.to_string(),
    }
}

/// `tools` as a chat gets them.
pub(crate) fn adapt(tools: &mut [Value]) {
    for tool in tools {
        let name = tool["name"].as_str().unwrap_or_default().to_string();
        if needs_worktree(&name) {
            tool["inputSchema"]["properties"]["worktree"] = json!({
                "type": "string",
                "description": "The folder of the worktree this is for, from workspace_list. Only one the user's message is about.",
            });
            require(tool, "worktree");
            continue;
        }
        match name.as_str() {
            "workspace_list" => {
                tool["description"] = "The workspaces (projects) Tandom knows and the worktrees in each: name, folder, which are open, and where an agent is working. Then what the user has on screen now: the worktree, the tab in front, and its browser and terminal tabs.".into();
            }
            // (its folder says which workspace a worktree is in; a new one has none yet)
            "worktree_create" => {
                tool["inputSchema"]["properties"]["workspace"]["description"] = "The workspace to make it in.".into();
                require(tool, "workspace");
            }
            "worktree_open" | "worktree_finish" => {
                tool["inputSchema"]["properties"]["workspace"]["description"] = "The workspace it is in. Needed when worktree is a name that more than one workspace has.".into();
            }
            _ => {}
        }
    }
}

fn require(tool: &mut Value, property: &str) {
    match tool["inputSchema"]["required"].as_array_mut() {
        Some(required) => required.push(property.into()),
        None => tool["inputSchema"]["required"] = json!([property]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_tools::tool_definitions;

    #[test]
    fn a_chat_names_the_worktree_of_every_tool_that_works_in_one() {
        let mut tools = tool_definitions();
        adapt(&mut tools);
        for tool in &tools {
            let name = tool["name"].as_str().unwrap();
            let required: Vec<&str> = tool["inputSchema"]["required"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            for property in &required {
                assert!(tool["inputSchema"]["properties"][property].is_object(), "{name}: {property}");
            }
            let about_tandom = ["workspace_list", "workspace_open", "workspace_close", "worktree_create"].contains(&name);
            assert_eq!(required.contains(&"worktree"), !about_tandom, "{name}");
            assert!(!tool.to_string().contains("Default: the one you are in"), "{name}");
        }
    }

    #[test]
    fn a_chat_reads_in_the_projects_folder_only() {
        assert_eq!(look_rules(Path::new("/p/my projects")), ["Read(//p/my projects/**)"]);
        assert_eq!(look_rules(Path::new("/p (x)")), [r"Read(//p \(x\)/**)"]);
        let home = dirs::home_dir().unwrap();
        for wide in [Path::new("/"), Path::new(""), home.as_path(), home.parent().unwrap(), Path::new("/p/*")] {
            assert!(look_rules(wide).is_empty(), "{}", wide.display());
        }
        assert!(projects_note(Path::new("/p")).contains(r#"/p/<name>/.workspace.json with {"name": "<name>", "repos": {"<name>": {}}}"#));
    }

    #[test]
    fn a_chat_hears_only_of_the_tools_it_has() {
        assert!(instructions(Access::All).contains("worktree_create"));
        for access in [Access::NoCommands, Access::Look] {
            assert!(!instructions(access).contains("worktree_create") && !instructions(access).contains("terminal_run"));
        }
    }
}
