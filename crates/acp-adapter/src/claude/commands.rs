//! Claude Code's slash commands, known before Claude Code runs: its
//! built-in commands, and the skills and commands found on disk for the
//! user, the project and the enabled plugins.
//!
//! Claude Code says its own list only once it runs, at a session's first
//! prompt; this list is what a client completes from until then.
//!
//! The built-in commands are those Claude Code 2.1 offers in print mode, as
//! its documentation describes them; they were not captured from a running
//! Claude Code. Skills and commands are read from where Claude Code keeps
//! them: `skills/<name>/SKILL.md` and `commands/**/*.md` in its
//! configuration directory and in the project's `.claude`, and the same in
//! each enabled plugin's install directory, named `<plugin>:<name>`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::acp::v1::schema::{AvailableCommand, AvailableCommandInput, UnstructuredCommandInput};
use serde_json::Value;

/// Claude Code's built-in commands that work in print mode: name,
/// description, and the input it takes.
const BUILT_IN: &[(&str, &str, Option<&str>)] = &[
    (
        "compact",
        "Clear conversation history but keep a summary in context",
        Some("<optional custom summarization instructions>"),
    ),
    ("context", "Visualize current context usage", None),
    (
        "cost",
        "Show the total cost and duration of the current session",
        None,
    ),
    (
        "init",
        "Initialize a new CLAUDE.md file with codebase documentation",
        None,
    ),
    (
        "pr-comments",
        "Get comments from a GitHub pull request",
        Some("<pull request>"),
    ),
    ("release-notes", "View release notes", None),
    ("review", "Review a pull request", Some("<pull request>")),
    (
        "security-review",
        "Complete a security review of the pending changes on the current branch",
        None,
    ),
];

/// A command with what it does and the input it takes.
pub fn command(name: &str, description: &str, hint: Option<&str>) -> AvailableCommand {
    let input = hint
        .filter(|hint| !hint.is_empty())
        .map(|hint| AvailableCommandInput::Unstructured(UnstructuredCommandInput::new(hint)));
    AvailableCommand::new(name, description).input(input)
}

/// Claude Code's built-in commands.
pub fn built_in() -> Vec<AvailableCommand> {
    BUILT_IN
        .iter()
        .map(|(name, description, hint)| command(name, description, *hint))
        .collect()
}

/// The `key: value` lines of a Markdown file's frontmatter, with quotes
/// taken off; a folded or literal block (`>`, `|`) is joined into one line.
pub fn frontmatter(markdown: &str) -> BTreeMap<String, String> {
    let mut fields = BTreeMap::new();
    let mut lines = markdown.lines();
    if lines.next().map(str::trim) != Some("---") {
        return fields;
    }
    let mut block: Option<(String, Vec<String>)> = None;
    for line in lines {
        if line.trim() == "---" {
            break;
        }
        if let Some((_, parts)) = block.as_mut()
            && (line.starts_with(' ') || line.starts_with('\t') || line.trim().is_empty())
        {
            parts.push(line.trim().to_string());
            continue;
        }
        if let Some((key, parts)) = block.take() {
            fields.insert(key, parts.join(" ").trim().to_string());
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let (key, value) = (key.trim().to_string(), value.trim());
        if matches!(value, ">" | "|" | ">-" | "|-") {
            block = Some((key, Vec::new()));
            continue;
        }
        let value = value
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .or_else(|| {
                value
                    .strip_prefix('\'')
                    .and_then(|value| value.strip_suffix('\''))
            })
            .unwrap_or(value);
        fields.insert(key, value.to_string());
    }
    if let Some((key, parts)) = block {
        fields.insert(key, parts.join(" ").trim().to_string());
    }
    fields
}

/// The first line of a Markdown file's body, after its frontmatter.
fn first_line(markdown: &str) -> String {
    let body = match markdown.strip_prefix("---") {
        Some(rest) => rest.split_once("\n---").map_or("", |(_, body)| body),
        None => markdown,
    };
    body.lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && *line != "---")
        .map(|line| line.trim_start_matches('#').trim().to_string())
        .unwrap_or_default()
}

/// The skills under `dir/skills`, each named by its frontmatter or its
/// directory, with `prefix` before the name.
fn skills(dir: &Path, prefix: &str, found: &mut Vec<AvailableCommand>) {
    let Ok(entries) = std::fs::read_dir(dir.join("skills")) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path().join("SKILL.md"))
        .filter(|path| path.is_file())
        .collect();
    paths.sort();
    for path in paths {
        let Ok(markdown) = std::fs::read_to_string(&path) else {
            continue;
        };
        let fields = frontmatter(&markdown);
        let directory = path
            .parent()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let name = fields.get("name").cloned().unwrap_or(directory);
        let description = fields
            .get("description")
            .cloned()
            .unwrap_or_else(|| first_line(&markdown));
        found.push(command(
            &format!("{prefix}{name}"),
            &description,
            fields.get("argument-hint").map(String::as_str),
        ));
    }
}

/// The commands under `dir/commands`, a subdirectory naming a namespace
/// (`git/commit.md` is `git:commit`), with `prefix` before the name.
fn commands(dir: &Path, prefix: &str, found: &mut Vec<AvailableCommand>) {
    let root = dir.join("commands");
    let mut stack = vec![root.clone()];
    let mut files = Vec::new();
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|extension| extension == "md") {
                files.push(path);
            }
        }
    }
    files.sort();
    for path in files {
        let Ok(markdown) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(relative) = path
            .with_extension("")
            .strip_prefix(&root)
            .map(Path::to_path_buf)
        else {
            continue;
        };
        let name = relative
            .components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(":");
        let fields = frontmatter(&markdown);
        let description = fields
            .get("description")
            .cloned()
            .unwrap_or_else(|| first_line(&markdown));
        found.push(command(
            &format!("{prefix}{name}"),
            &description,
            fields.get("argument-hint").map(String::as_str),
        ));
    }
}

fn read_json(path: &Path) -> Value {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null)
}

/// The install directories of the plugins enabled in the user's or the
/// project's settings, by plugin name.
fn enabled_plugins(config: &Path, cwd: &Path) -> Vec<(String, PathBuf)> {
    let mut enabled = BTreeMap::new();
    for settings in [
        config.join("settings.json"),
        cwd.join(".claude/settings.json"),
        cwd.join(".claude/settings.local.json"),
    ] {
        if let Some(plugins) = read_json(&settings)["enabledPlugins"].as_object() {
            for (key, on) in plugins {
                enabled.insert(key.clone(), on.as_bool() == Some(true));
            }
        }
    }
    let installed = read_json(&config.join("plugins/installed_plugins.json"));
    enabled
        .into_iter()
        .filter(|(_, on)| *on)
        .filter_map(|(key, _)| {
            let install = installed["plugins"][&key]
                .as_array()?
                .iter()
                .find_map(|entry| entry["installPath"].as_str())?;
            let install = PathBuf::from(install);
            let manifest = read_json(&install.join(".claude-plugin/plugin.json"));
            let name = manifest["name"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| key.split('@').next().unwrap_or(&key).to_string());
            Some((name, install))
        })
        .collect()
}

/// The commands a session in `cwd` offers before Claude Code runs:
/// built-in ones, then the user's, the project's and the enabled plugins'
/// skills and commands. A later one of the same name replaces an earlier
/// one.
pub fn known(config: Option<&Path>, cwd: &Path) -> Vec<AvailableCommand> {
    let mut found = built_in();
    if let Some(config) = config {
        skills(config, "", &mut found);
        commands(config, "", &mut found);
    }
    let project = cwd.join(".claude");
    skills(&project, "", &mut found);
    commands(&project, "", &mut found);
    if let Some(config) = config {
        for (plugin, install) in enabled_plugins(config, cwd) {
            let prefix = format!("{plugin}:");
            skills(&install, &prefix, &mut found);
            commands(&install, &prefix, &mut found);
        }
    }
    let mut seen = std::collections::HashMap::new();
    let mut unique: Vec<AvailableCommand> = Vec::new();
    for command in found {
        match seen.get(&command.name) {
            Some(&index) => unique[index] = command,
            None => {
                seen.insert(command.name.clone(), unique.len());
                unique.push(command);
            }
        }
    }
    unique
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn hint(command: &AvailableCommand) -> Option<String> {
        match &command.input {
            Some(AvailableCommandInput::Unstructured(input)) => Some(input.hint.clone()),
            _ => None,
        }
    }

    #[test]
    fn frontmatter_gives_its_fields_unquoted_and_folded_blocks_joined() {
        let fields = frontmatter(
            "---\nname: deploy\ndescription: \"Ship it\"\nargument-hint: '<env>'\nlong: >\n  one\n  two\n---\nbody",
        );
        assert_eq!(fields["name"], "deploy");
        assert_eq!(fields["description"], "Ship it");
        assert_eq!(fields["argument-hint"], "<env>");
        assert_eq!(fields["long"], "one two");
    }

    #[test]
    fn the_built_in_commands_come_first_with_their_descriptions_and_input() {
        let dir = tempfile::tempdir().unwrap();
        let commands = known(None, dir.path());
        assert_eq!(commands[0].name, "compact");
        assert!(!commands[0].description.is_empty());
        assert!(hint(&commands[0]).is_some());
        assert!(commands.iter().any(|command| command.name == "review"));
    }

    #[test]
    fn the_user_s_and_the_project_s_skills_and_commands_are_found_with_their_frontmatter() {
        let config = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        write(
            &config.path().join("skills/deploy/SKILL.md"),
            "---\nname: deploy\ndescription: Deploy the app\nargument-hint: <env>\n---\n",
        );
        write(
            &config.path().join("commands/git/commit.md"),
            "---\ndescription: Commit the work\n---\nCommit it.",
        );
        write(
            &cwd.path().join(".claude/commands/fix.md"),
            "# Fix the failing test\n\nFind and fix it.",
        );
        write(
            &cwd.path().join(".claude/skills/notes/SKILL.md"),
            "---\ndescription: Take notes\n---\n",
        );
        let commands = known(Some(config.path()), cwd.path());
        let find = |name: &str| {
            commands
                .iter()
                .find(|command| command.name == name)
                .unwrap_or_else(|| panic!("{name} in {commands:?}"))
        };
        assert_eq!(find("deploy").description, "Deploy the app");
        assert_eq!(hint(find("deploy")).as_deref(), Some("<env>"));
        assert_eq!(find("git:commit").description, "Commit the work");
        assert_eq!(find("fix").description, "Fix the failing test");
        assert_eq!(find("notes").description, "Take notes");
    }

    #[test]
    fn an_enabled_plugin_s_skills_and_commands_are_named_after_the_plugin() {
        let config = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        let install = config.path().join("plugins/cache/market/tools/1.0.0");
        let disabled = config.path().join("plugins/cache/market/off/1.0.0");
        write(
            &install.join(".claude-plugin/plugin.json"),
            r#"{ "name": "tools" }"#,
        );
        write(
            &install.join("skills/lint/SKILL.md"),
            "---\nname: lint\ndescription: Lint the code\n---\n",
        );
        write(
            &install.join("commands/check.md"),
            "---\ndescription: Check\n---\n",
        );
        write(
            &disabled.join("skills/hidden/SKILL.md"),
            "---\nname: hidden\ndescription: Hidden\n---\n",
        );
        write(
            &config.path().join("plugins/installed_plugins.json"),
            &serde_json::json!({ "version": 2, "plugins": {
                "tools@market": [{ "scope": "user", "installPath": install }],
                "off@market": [{ "scope": "user", "installPath": disabled }],
            } })
            .to_string(),
        );
        write(
            &config.path().join("settings.json"),
            r#"{ "enabledPlugins": { "tools@market": true, "off@market": false } }"#,
        );
        let names: Vec<String> = known(Some(config.path()), cwd.path())
            .into_iter()
            .map(|command| command.name)
            .collect();
        assert!(names.contains(&"tools:lint".to_string()), "{names:?}");
        assert!(names.contains(&"tools:check".to_string()), "{names:?}");
        assert!(
            !names.iter().any(|name| name.contains("hidden")),
            "{names:?}"
        );
    }

    #[test]
    fn a_project_command_replaces_a_user_s_of_the_same_name() {
        let config = tempfile::tempdir().unwrap();
        let cwd = tempfile::tempdir().unwrap();
        write(&config.path().join("commands/fix.md"), "User's fix");
        write(&cwd.path().join(".claude/commands/fix.md"), "Project's fix");
        let commands = known(Some(config.path()), cwd.path());
        let fixes: Vec<&AvailableCommand> = commands
            .iter()
            .filter(|command| command.name == "fix")
            .collect();
        assert_eq!(fixes.len(), 1);
        assert_eq!(fixes[0].description, "Project's fix");
    }
}
