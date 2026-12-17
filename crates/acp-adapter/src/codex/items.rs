//! How Codex's thread items look in ACP: the kind and title of each tool
//! call, the files it touches, a file change as diffs, and its result.

use std::path::Path;

use crate::acp::v1::schema::{
    ContentBlock, Diff, PlanEntry, PlanEntryPriority, PlanEntryStatus, ToolCallContent,
    ToolCallLocation, ToolCallStatus, ToolKind,
};
use serde_json::{Value, json};

use crate::claude::tools::{fenced, language_of};

/// What a tool call shows when it starts.
#[derive(Clone, Debug, PartialEq)]
pub struct Described {
    pub title: String,
    pub kind: ToolKind,
    pub locations: Vec<ToolCallLocation>,
    pub content: Vec<ToolCallContent>,
    pub raw_input: Value,
}

/// What a tool call shows when it ends.
#[derive(Clone, Debug, PartialEq)]
pub struct Ended {
    pub status: ToolCallStatus,
    /// The result to show, when there is one beyond what the call showed
    /// already.
    pub content: Option<Vec<ToolCallContent>>,
    pub raw_output: Option<Value>,
}

/// A local path as a file URI, without reading the image or its directory.
pub(crate) fn file_uri(path: &str) -> String {
    let windows = path.as_bytes().get(1) == Some(&b':');
    let path = if windows {
        format!("/{}", path.replace('\\', "/"))
    } else {
        path.to_string()
    };
    let mut uri = "file://".to_string();
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~:".contains(&byte) {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

/// The item types that are tool calls. Messages, reasoning and the user's
/// own input are not.
pub fn is_tool(item: &Value) -> bool {
    matches!(
        item["type"].as_str(),
        Some(
            "commandExecution"
                | "fileChange"
                | "mcpToolCall"
                | "dynamicToolCall"
                | "webSearch"
                | "imageView"
                | "collabAgentToolCall"
                | "sleep"
                | "imageGeneration"
        )
    )
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty())
}

/// A shell command without the shell Codex wraps it in: `bash -lc 'ls'` and
/// `/opt/homebrew/bin/bash -lc 'ls'` are both `ls`.
pub fn strip_shell(command: &str) -> String {
    unwrap_shell(command).unwrap_or_else(|| command.to_string())
}

fn unwrap_shell(command: &str) -> Option<String> {
    let (shell, rest) = command.split_once(' ')?;
    let name = shell.rsplit('/').next()?;
    if !["bash", "zsh", "sh", "dash", "ksh"].contains(&name) {
        return None;
    }
    let script = ["-lc ", "-c ", "-l -c "]
        .iter()
        .find_map(|flag| rest.trim_start().strip_prefix(flag))?;
    shell_word(script.trim()).filter(|script| !script.is_empty())
}

/// The text of `source` read as exactly one POSIX shell word, or `None` when
/// it is not one. Anything a shell would expand or split on outside quotes
/// makes it not one word: the title would otherwise claim a script the shell
/// never ran.
fn shell_word(source: &str) -> Option<String> {
    let mut word = String::new();
    let mut chars = source.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => loop {
                match chars.next()? {
                    '\'' => break,
                    c => word.push(c),
                }
            },
            '"' => loop {
                match chars.next()? {
                    '"' => break,
                    '\\' => match chars.next()? {
                        '\n' => {}
                        c @ ('$' | '`' | '"' | '\\') => word.push(c),
                        c => {
                            word.push('\\');
                            word.push(c);
                        }
                    },
                    c => word.push(c),
                }
            },
            '\\' => match chars.next()? {
                '\n' => {}
                c => word.push(c),
            },
            c if c.is_whitespace() || ";&|<>()$`".contains(c) => return None,
            c => word.push(c),
        }
    }
    Some(word)
}

/// The one action a command was parsed as, when Codex parsed it as one.
fn single_action(item: &Value) -> Option<&Value> {
    match item["commandActions"].as_array().map(Vec::as_slice) {
        Some([action]) if action["type"] != "unknown" => Some(action),
        _ => None,
    }
}

/// Describes a tool item as it starts.
pub fn describe(item: &Value) -> Described {
    let (title, kind, locations, content, raw_input) = match item["type"].as_str() {
        Some("commandExecution") => {
            let command = strip_shell(item["command"].as_str().unwrap_or_default());
            let raw_input = json!({ "command": command, "cwd": item["cwd"] });
            match single_action(item) {
                Some(action) if action["type"] == "read" => {
                    let path = action["path"].as_str().unwrap_or_default();
                    (
                        format!("Read {path}"),
                        ToolKind::Read,
                        vec![ToolCallLocation::new(path)],
                        Vec::new(),
                        raw_input,
                    )
                }
                Some(action) if action["type"] == "search" => {
                    let title = match (text(&action["query"]), text(&action["path"])) {
                        (Some(query), Some(path)) => format!("Search for {query} in {path}"),
                        (Some(query), None) => format!("Search for {query}"),
                        (None, Some(path)) => format!("Search {path}"),
                        (None, None) => command.clone(),
                    };
                    (title, ToolKind::Search, Vec::new(), Vec::new(), raw_input)
                }
                Some(action) if action["type"] == "listFiles" => {
                    let title = match text(&action["path"]) {
                        Some(path) => format!("List {path}"),
                        None => "List files".to_string(),
                    };
                    (title, ToolKind::Search, Vec::new(), Vec::new(), raw_input)
                }
                _ => (
                    command.clone(),
                    ToolKind::Execute,
                    Vec::new(),
                    Vec::new(),
                    raw_input,
                ),
            }
        }
        Some("fileChange") => {
            let changes = item["changes"].as_array().cloned().unwrap_or_default();
            let paths: Vec<String> = changes.iter().map(changed_path).collect();
            let deletes = changes
                .iter()
                .all(|change| change["kind"]["type"] == "delete");
            let title = match (&paths[..], changes.first()) {
                ([path], Some(change)) => match change["kind"]["type"].as_str() {
                    Some("add") => format!("Write {path}"),
                    Some("delete") => format!("Delete {path}"),
                    _ => match text(&change["kind"]["move_path"]) {
                        Some(to) => format!(
                            "Move {} to {to}",
                            change["path"].as_str().unwrap_or_default()
                        ),
                        None => format!("Edit {path}"),
                    },
                },
                _ => format!("Edit {} files", paths.len()),
            };
            let kind = if deletes && !changes.is_empty() {
                ToolKind::Delete
            } else {
                ToolKind::Edit
            };
            (
                title,
                kind,
                paths.iter().map(ToolCallLocation::new).collect(),
                changes.iter().flat_map(diffs).collect(),
                json!({ "changes": item["changes"] }),
            )
        }
        Some("mcpToolCall") => (
            format!(
                "{}.{}",
                item["server"].as_str().unwrap_or_default(),
                item["tool"].as_str().unwrap_or_default()
            ),
            ToolKind::Other,
            Vec::new(),
            Vec::new(),
            item["arguments"].clone(),
        ),
        Some("dynamicToolCall") => {
            let tool = item["tool"].as_str().unwrap_or_default();
            let title = match text(&item["namespace"]) {
                Some(namespace) => format!("{namespace}.{tool}"),
                None => tool.to_string(),
            };
            (
                title,
                ToolKind::Other,
                Vec::new(),
                Vec::new(),
                item["arguments"].clone(),
            )
        }
        Some("sleep") => (
            format!("Wait {} ms", item["durationMs"].as_u64().unwrap_or(0)),
            ToolKind::Think,
            Vec::new(),
            Vec::new(),
            json!({ "durationMs": item["durationMs"] }),
        ),
        Some("imageGeneration") => (
            "Generate an image".to_string(),
            ToolKind::Other,
            item["savedPath"]
                .as_str()
                .map(ToolCallLocation::new)
                .into_iter()
                .collect(),
            Vec::new(),
            json!({ "prompt": item["revisedPrompt"], "inputImages": item["inputImages"] }),
        ),
        Some("webSearch") => {
            let action = &item["action"];
            let (title, kind) = match action["type"].as_str() {
                Some("openPage") => (
                    format!("Fetch {}", action["url"].as_str().unwrap_or_default()),
                    ToolKind::Fetch,
                ),
                Some("findInPage") => (
                    format!(
                        "Find {} in {}",
                        action["pattern"].as_str().unwrap_or_default(),
                        action["url"].as_str().unwrap_or_default()
                    ),
                    ToolKind::Fetch,
                ),
                _ => match text(&item["query"]).or(text(&action["query"])) {
                    Some(query) => (format!("Search the web for {query}"), ToolKind::Fetch),
                    None => ("Search the web".to_string(), ToolKind::Fetch),
                },
            };
            (
                title,
                kind,
                Vec::new(),
                Vec::new(),
                json!({ "query": item["query"], "action": item["action"] }),
            )
        }
        Some("imageView") => {
            let path = item["path"].as_str().unwrap_or_default();
            (
                format!("View {path}"),
                ToolKind::Read,
                vec![ToolCallLocation::new(path)],
                Vec::new(),
                json!({ "path": path }),
            )
        }
        Some("collabAgentToolCall") => (
            collab_title(item),
            ToolKind::Think,
            Vec::new(),
            Vec::new(),
            json!({
                "tool": item["tool"],
                "prompt": item["prompt"],
                "model": item["model"],
                "receiverThreadIds": item["receiverThreadIds"],
            }),
        ),
        other => (
            other.unwrap_or("tool").to_string(),
            ToolKind::Other,
            Vec::new(),
            Vec::new(),
            item.clone(),
        ),
    };
    Described {
        title,
        kind,
        locations,
        content,
        raw_input,
    }
}

/// The first line of a subagent's task, as its title.
pub fn task_title(prompt: &str) -> Option<String> {
    let line = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    const LIMIT: usize = 80;
    Some(if line.chars().count() > LIMIT {
        let cut: String = line.chars().take(LIMIT - 1).collect();
        format!("{cut}…")
    } else {
        line.to_string()
    })
}

fn collab_title(item: &Value) -> String {
    match item["tool"].as_str() {
        Some("spawnAgent") => item["prompt"]
            .as_str()
            .and_then(task_title)
            .unwrap_or_else(|| "Start a subagent".to_string()),
        Some("wait") => "Wait for subagents".to_string(),
        Some("sendInput" | "sendMessage" | "followupTask") => "Message a subagent".to_string(),
        Some("resumeAgent") => "Resume a subagent".to_string(),
        Some("interruptAgent") => "Interrupt a subagent".to_string(),
        Some("closeAgent") => "Close a subagent".to_string(),
        Some("listAgents") => "List subagents".to_string(),
        _ => "Subagents".to_string(),
    }
}

/// The path a change leaves the file at.
fn changed_path(change: &Value) -> String {
    text(&change["kind"]["move_path"])
        .or(change["path"].as_str())
        .unwrap_or_default()
        .to_string()
}

/// One file change as ACP diffs: a whole file for an added or deleted
/// file, one diff per hunk for an update. Codex gives an update as a
/// unified diff of hunks; a diff that does not parse shows nothing.
pub fn diffs(change: &Value) -> Vec<ToolCallContent> {
    let path = changed_path(change);
    let diff = change["diff"].as_str().unwrap_or_default();
    match change["kind"]["type"].as_str() {
        Some("add") => vec![ToolCallContent::Diff(Diff::new(path, diff))],
        Some("delete") => vec![ToolCallContent::Diff(
            Diff::new(path, "").old_text(diff.to_string()),
        )],
        _ => hunks(diff)
            .into_iter()
            .map(|(old, new)| ToolCallContent::Diff(Diff::new(path.clone(), new).old_text(old)))
            .collect(),
    }
}

/// The old and new text of each hunk of a unified diff, context included.
pub fn hunks(diff: &str) -> Vec<(String, String)> {
    let mut hunks = Vec::new();
    let mut current: Option<(String, String)> = None;
    let mut last = ' ';
    for line in diff.lines() {
        if line.starts_with("@@") {
            hunks.extend(current.take());
            current = Some((String::new(), String::new()));
            continue;
        }
        let Some((old, new)) = current.as_mut() else {
            // File headers before the first hunk.
            continue;
        };
        let mut chars = line.chars();
        let sign = chars.next().unwrap_or(' ');
        let rest = chars.as_str();
        match sign {
            '-' => {
                old.push_str(rest);
                old.push('\n');
            }
            '+' => {
                new.push_str(rest);
                new.push('\n');
            }
            '\\' => {
                // "\ No newline at end of file" belongs to the line before.
                if last != '+' && old.ends_with('\n') {
                    old.pop();
                }
                if last != '-' && new.ends_with('\n') {
                    new.pop();
                }
            }
            _ => {
                // A context line; one whose leading space was trimmed is
                // kept whole.
                let context = if sign == ' ' { rest } else { line };
                old.push_str(context);
                old.push('\n');
                new.push_str(context);
                new.push('\n');
            }
        }
        last = sign;
    }
    hunks.extend(current);
    hunks
}

/// A command's output as shown: a file's contents in its language, a
/// listing or search as plain code, anything else as console output.
fn shown_output(item: &Value, output: &str) -> String {
    let language = match single_action(item) {
        Some(action) if action["type"] == "read" => action["path"]
            .as_str()
            .and_then(|path| Path::new(path).extension())
            .and_then(|extension| extension.to_str())
            .map_or("", language_of),
        Some(_) => "",
        None => "console",
    };
    // The fence closes on a line of its own; the output's last line break
    // would show as an empty line.
    fenced(output.strip_suffix('\n').unwrap_or(output), language)
}

/// MCP content that ACP can render, preserving images and resources too.
fn content_blocks(blocks: &Value) -> Option<Vec<ToolCallContent>> {
    let content: Vec<_> = blocks
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|block| serde_json::from_value::<ContentBlock>(block.clone()).ok())
        .map(ToolCallContent::from)
        .collect();
    (!content.is_empty()).then_some(content)
}

/// Dynamic tool text content.
fn content_text(blocks: &Value) -> String {
    blocks
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn shown(text: String) -> Option<Vec<ToolCallContent>> {
    (!text.is_empty()).then(|| vec![ContentBlock::from(text).into()])
}

/// Describes how a tool item ended.
pub fn ended(item: &Value) -> Ended {
    let status = match item["status"].as_str() {
        Some("failed" | "declined" | "interrupted") => ToolCallStatus::Failed,
        _ => ToolCallStatus::Completed,
    };
    match item["type"].as_str() {
        Some("commandExecution") => {
            let output = item["aggregatedOutput"].as_str().unwrap_or_default();
            let failed = status == ToolCallStatus::Failed
                || item["exitCode"].as_i64().is_some_and(|code| code != 0);
            Ended {
                status: if failed {
                    ToolCallStatus::Failed
                } else {
                    ToolCallStatus::Completed
                },
                content: (!output.is_empty())
                    .then(|| vec![ContentBlock::from(shown_output(item, output)).into()]),
                raw_output: Some(json!({ "output": output, "exitCode": item["exitCode"] })),
            }
        }
        // A file change's diff already says what it did.
        Some("fileChange") => Ended {
            status,
            content: None,
            raw_output: None,
        },
        Some("mcpToolCall") => match item["error"]["message"].as_str() {
            Some(error) => Ended {
                status: ToolCallStatus::Failed,
                content: shown(error.to_string()),
                raw_output: Some(item["error"].clone()),
            },
            None => Ended {
                status,
                content: content_blocks(&item["result"]["content"]),
                raw_output: Some(item["result"].clone()),
            },
        },
        Some("dynamicToolCall") => Ended {
            status: if item["success"] == false {
                ToolCallStatus::Failed
            } else {
                status
            },
            content: shown(content_text(&item["contentItems"])),
            raw_output: Some(item["contentItems"].clone()),
        },
        Some("imageGeneration") => {
            let content = item["result"]
                .as_str()
                .filter(|data| !data.is_empty())
                .map(|data| {
                    vec![
                        ContentBlock::Image(crate::acp::v1::schema::ImageContent::new(
                            data,
                            "image/png",
                        ))
                        .into(),
                    ]
                })
                .or_else(|| {
                    item["savedPath"].as_str().map(|path| {
                        vec![
                            ContentBlock::ResourceLink(crate::acp::v1::schema::ResourceLink::new(
                                "Generated image",
                                file_uri(path),
                            ))
                            .into(),
                        ]
                    })
                });
            Ended {
                status: if !item["failure"].is_null() {
                    ToolCallStatus::Failed
                } else {
                    status
                },
                content,
                raw_output: Some(item.clone()),
            }
        }
        Some("collabAgentToolCall") => {
            let messages: Vec<&str> = item["agentsStates"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(_, state)| text(&state["message"]))
                .collect();
            Ended {
                status,
                content: shown(messages.join("\n\n")),
                raw_output: Some(json!({ "agentsStates": item["agentsStates"] })),
            }
        }
        Some("webSearch") => Ended {
            status,
            content: None,
            raw_output: (!item["results"].is_null()).then(|| item["results"].clone()),
        },
        _ => Ended {
            status,
            content: None,
            raw_output: None,
        },
    }
}

/// The steps of `turn/plan/updated` as a plan.
pub fn plan(steps: &Value) -> Vec<PlanEntry> {
    steps
        .as_array()
        .into_iter()
        .flatten()
        .map(|step| {
            let status = match step["status"].as_str() {
                Some("completed") => PlanEntryStatus::Completed,
                Some("inProgress") => PlanEntryStatus::InProgress,
                _ => PlanEntryStatus::Pending,
            };
            PlanEntry::new(
                step["step"].as_str().unwrap_or_default(),
                PlanEntryPriority::Medium,
                status,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn command(command: &str, actions: Value) -> Value {
        json!({ "type": "commandExecution", "id": "c1", "command": command, "cwd": "/work", "commandActions": actions, "status": "inProgress" })
    }

    #[test]
    fn replayed_image_links_use_file_uris_with_escaped_paths() {
        assert_eq!(file_uri("/work/a b#c.png"), "file:///work/a%20b%23c.png");
        assert_eq!(file_uri(r"C:\work\a.png"), "file:///C:/work/a.png");
    }

    #[test]
    fn mcp_images_are_content_and_not_only_hidden_in_raw_output() {
        let result = ended(
            &json!({ "type": "mcpToolCall", "status": "completed", "result": { "content": [
            { "type": "text", "text": "Look" }, { "type": "image", "data": "aGk=", "mimeType": "image/png" }
        ] } }),
        );
        assert_eq!(result.content.unwrap().len(), 2);
    }

    #[test]
    fn sleep_and_image_generation_are_visible_tool_calls() {
        assert!(is_tool(&json!({ "type": "sleep" })));
        assert!(is_tool(&json!({ "type": "imageGeneration" })));
    }

    #[test]
    fn each_tool_item_has_the_acp_kind_of_what_it_does() {
        for (item, kind) in [
            (
                command(
                    "bash -lc 'cat a.rs'",
                    json!([{ "type": "read", "command": "cat a.rs", "name": "a.rs", "path": "/work/a.rs" }]),
                ),
                ToolKind::Read,
            ),
            (
                command(
                    "rg x",
                    json!([{ "type": "search", "command": "rg x", "query": "x" }]),
                ),
                ToolKind::Search,
            ),
            (
                command("ls", json!([{ "type": "listFiles", "command": "ls" }])),
                ToolKind::Search,
            ),
            (
                command(
                    "cargo test",
                    json!([{ "type": "unknown", "command": "cargo test" }]),
                ),
                ToolKind::Execute,
            ),
            (
                json!({ "type": "fileChange", "changes": [{ "path": "/w/a", "kind": { "type": "update" }, "diff": "" }] }),
                ToolKind::Edit,
            ),
            (
                json!({ "type": "fileChange", "changes": [{ "path": "/w/a", "kind": { "type": "delete" }, "diff": "x" }] }),
                ToolKind::Delete,
            ),
            (
                json!({ "type": "mcpToolCall", "server": "github", "tool": "create_issue" }),
                ToolKind::Other,
            ),
            (
                json!({ "type": "webSearch", "query": "rust" }),
                ToolKind::Fetch,
            ),
            (
                json!({ "type": "imageView", "path": "/w/a.png" }),
                ToolKind::Read,
            ),
            (
                json!({ "type": "collabAgentToolCall", "tool": "spawnAgent" }),
                ToolKind::Think,
            ),
        ] {
            assert_eq!(describe(&item).kind, kind, "{item}");
        }
    }

    #[test]
    fn a_command_is_titled_by_itself_without_the_shell_codex_wraps_it_in() {
        let item = command(
            "/bin/zsh -lc 'cargo test -p acp-adapter'",
            json!([{ "type": "unknown", "command": "cargo test -p acp-adapter" }]),
        );
        let described = describe(&item);
        assert_eq!(described.title, "cargo test -p acp-adapter");
        assert_eq!(described.raw_input["command"], "cargo test -p acp-adapter");
        assert_eq!(strip_shell("ls -la"), "ls -la");
        assert_eq!(strip_shell("bash -c \"echo 'hi'\""), "echo 'hi'");
    }

    #[test]
    fn the_wrapping_shell_is_dropped_wherever_it_is_installed() {
        assert_eq!(
            strip_shell("/Users/alisue/.nix-profile/bin/zsh -lc 'cargo test'"),
            "cargo test"
        );
        assert_eq!(strip_shell("/opt/homebrew/bin/bash -c 'ls'"), "ls");
        assert_eq!(strip_shell("/usr/bin/sh -l -c 'pwd'"), "pwd");
    }

    #[test]
    fn a_program_only_resembling_a_shell_is_kept_whole() {
        assert_eq!(strip_shell("mybash -c 'x'"), "mybash -c 'x'");
        assert_eq!(
            strip_shell("/usr/bin/zshell -lc 'x'"),
            "/usr/bin/zshell -lc 'x'"
        );
        assert_eq!(strip_shell("/bin/zsh/ -lc 'x'"), "/bin/zsh/ -lc 'x'");
    }

    #[test]
    fn a_quoted_script_is_unquoted_as_the_shell_reads_it() {
        assert_eq!(
            strip_shell(r#"zsh -lc 'pwd; rg -g '"'"'AGENTS.md'"'"''"#),
            "pwd; rg -g 'AGENTS.md'"
        );
        assert_eq!(
            strip_shell(r"zsh -lc 'pwd; rg -g '\''AGENTS.md'\'''"),
            "pwd; rg -g 'AGENTS.md'"
        );
        assert_eq!(
            strip_shell(r#"bash -c "echo \"a\" \\ \$HOME \`x\` \n""#),
            r#"echo "a" \ $HOME `x` \n"#
        );
        assert_eq!(strip_shell("bash -c ls"), "ls");
    }

    #[test]
    fn a_script_that_is_not_exactly_one_shell_word_is_kept_as_it_is() {
        for command in [
            "bash -c 'ls' extra",
            "bash -c 'unterminated",
            "bash -c \"unterminated",
            "bash -c 'a'\\",
            "bash -c ''",
        ] {
            assert_eq!(strip_shell(command), command, "{command}");
        }
    }

    #[test]
    fn a_read_search_or_listing_is_titled_by_what_it_reads_or_looks_for() {
        let read = command(
            "cat a.rs",
            json!([{ "type": "read", "command": "cat a.rs", "name": "a.rs", "path": "/work/a.rs" }]),
        );
        assert_eq!(describe(&read).title, "Read /work/a.rs");
        assert_eq!(
            describe(&read).locations,
            [ToolCallLocation::new("/work/a.rs")]
        );
        let search = command(
            "rg -n TODO src",
            json!([{ "type": "search", "command": "rg", "query": "TODO", "path": "src" }]),
        );
        assert_eq!(describe(&search).title, "Search for TODO in src");
        let listing = command(
            "ls src",
            json!([{ "type": "listFiles", "command": "ls src", "path": "src" }]),
        );
        assert_eq!(describe(&listing).title, "List src");
    }

    #[test]
    fn a_command_parsed_as_several_actions_is_run_as_a_command() {
        let item = command(
            "cat a && cat b",
            json!([
                { "type": "read", "command": "cat a", "name": "a", "path": "/a" },
                { "type": "read", "command": "cat b", "name": "b", "path": "/b" },
            ]),
        );
        assert_eq!(describe(&item).kind, ToolKind::Execute);
        assert_eq!(describe(&item).title, "cat a && cat b");
    }

    #[test]
    fn a_command_s_output_is_console_code_and_a_read_file_is_code_in_its_language() {
        let mut run = command("ls", json!([{ "type": "unknown", "command": "ls" }]));
        run["aggregatedOutput"] = json!("a.rs\nb.rs");
        run["exitCode"] = json!(0);
        run["status"] = json!("completed");
        let ended_run = ended(&run);
        assert_eq!(ended_run.status, ToolCallStatus::Completed);
        assert_eq!(
            ended_run.content,
            Some(vec![
                ContentBlock::from("```console\na.rs\nb.rs\n```".to_string()).into()
            ])
        );
        let mut read = command(
            "cat main.rs",
            json!([{ "type": "read", "command": "cat main.rs", "name": "main.rs", "path": "/w/main.rs" }]),
        );
        read["aggregatedOutput"] = json!("fn main() {}");
        read["status"] = json!("completed");
        assert_eq!(
            ended(&read).content,
            Some(vec![
                ContentBlock::from("```rust\nfn main() {}\n```".to_string()).into()
            ])
        );
    }

    #[test]
    fn a_command_that_exits_non_zero_or_is_declined_failed() {
        let mut failed = command("false", json!([]));
        failed["status"] = json!("completed");
        failed["exitCode"] = json!(1);
        assert_eq!(ended(&failed).status, ToolCallStatus::Failed);
        let mut declined = command("rm -rf /", json!([]));
        declined["status"] = json!("declined");
        assert_eq!(ended(&declined).status, ToolCallStatus::Failed);
    }

    #[test]
    fn an_update_shows_one_diff_per_hunk_at_the_path_it_ends_at() {
        let change = json!({
            "path": "/w/src/a.rs",
            "kind": { "type": "update", "move_path": null },
            "diff": "--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,3 +1,3 @@\n fn a() {\n-    1\n+    2\n }\n@@ -10,1 +10,2 @@\n x\n+y\n",
        });
        assert_eq!(
            diffs(&change),
            [
                ToolCallContent::Diff(
                    Diff::new("/w/src/a.rs", "fn a() {\n    2\n}\n")
                        .old_text("fn a() {\n    1\n}\n".to_string())
                ),
                ToolCallContent::Diff(
                    Diff::new("/w/src/a.rs", "x\ny\n").old_text("x\n".to_string())
                ),
            ]
        );
    }

    #[test]
    fn an_added_file_is_a_diff_from_nothing_and_a_deleted_one_to_nothing() {
        let added = json!({ "path": "/w/new.txt", "kind": { "type": "add" }, "diff": "hello\n" });
        assert_eq!(
            diffs(&added),
            [ToolCallContent::Diff(Diff::new("/w/new.txt", "hello\n"))]
        );
        let deleted =
            json!({ "path": "/w/old.txt", "kind": { "type": "delete" }, "diff": "bye\n" });
        assert_eq!(
            diffs(&deleted),
            [ToolCallContent::Diff(
                Diff::new("/w/old.txt", "").old_text("bye\n".to_string())
            )]
        );
    }

    #[test]
    fn a_line_without_a_newline_at_the_end_keeps_none() {
        assert_eq!(
            hunks(
                "@@ -1 +1 @@\n-a\n\\ No newline at end of file\n+b\n\\ No newline at end of file\n"
            ),
            [("a".to_string(), "b".to_string())]
        );
    }

    #[test]
    fn a_file_change_is_titled_by_what_it_does_to_the_file() {
        let titled =
            |changes: Value| describe(&json!({ "type": "fileChange", "changes": changes })).title;
        assert_eq!(
            titled(json!([{ "path": "/w/a", "kind": { "type": "update" }, "diff": "" }])),
            "Edit /w/a"
        );
        assert_eq!(
            titled(json!([{ "path": "/w/a", "kind": { "type": "add" }, "diff": "" }])),
            "Write /w/a"
        );
        assert_eq!(
            titled(
                json!([{ "path": "/w/a", "kind": { "type": "update", "move_path": "/w/b" }, "diff": "" }])
            ),
            "Move /w/a to /w/b"
        );
        assert_eq!(
            titled(json!([
                { "path": "/w/a", "kind": { "type": "update" }, "diff": "" },
                { "path": "/w/b", "kind": { "type": "add" }, "diff": "" },
            ])),
            "Edit 2 files"
        );
    }

    #[test]
    fn an_mcp_call_is_titled_by_its_server_and_tool_and_shows_its_text_or_error() {
        let call = json!({ "type": "mcpToolCall", "server": "docs", "tool": "search", "arguments": { "q": "x" }, "status": "completed",
            "result": { "content": [{ "type": "text", "text": "**Found** it" }] } });
        assert_eq!(describe(&call).title, "docs.search");
        assert_eq!(describe(&call).raw_input, json!({ "q": "x" }));
        assert_eq!(
            ended(&call).content,
            Some(vec![ContentBlock::from("**Found** it".to_string()).into()])
        );
        let failed = json!({ "type": "mcpToolCall", "server": "docs", "tool": "search", "status": "failed", "error": { "message": "timed out" } });
        assert_eq!(ended(&failed).status, ToolCallStatus::Failed);
        assert_eq!(
            ended(&failed).content,
            Some(vec![ContentBlock::from("timed out".to_string()).into()])
        );
    }

    #[test]
    fn a_web_search_is_titled_by_its_query_or_the_page_it_opens() {
        assert_eq!(
            describe(&json!({ "type": "webSearch", "query": "acp spec", "action": { "type": "search", "query": "acp spec" } })).title,
            "Search the web for acp spec"
        );
        assert_eq!(
            describe(&json!({ "type": "webSearch", "query": "", "action": { "type": "openPage", "url": "https://example.com" } })).title,
            "Fetch https://example.com"
        );
    }

    #[test]
    fn a_subagent_is_titled_by_the_first_line_of_its_task() {
        let spawn = json!({ "type": "collabAgentToolCall", "tool": "spawnAgent", "prompt": "\nFind the flaky test\nand fix it" });
        assert_eq!(describe(&spawn).title, "Find the flaky test");
        let wait = json!({ "type": "collabAgentToolCall", "tool": "wait" });
        assert_eq!(describe(&wait).title, "Wait for subagents");
        let long = "x".repeat(100);
        assert_eq!(task_title(&long).unwrap().chars().count(), 80);
    }

    #[test]
    fn a_plan_s_steps_keep_their_status() {
        assert_eq!(
            plan(&json!([
                { "step": "write the test", "status": "completed" },
                { "step": "make it pass", "status": "inProgress" },
                { "step": "refactor", "status": "pending" },
            ])),
            [
                PlanEntry::new(
                    "write the test",
                    PlanEntryPriority::Medium,
                    PlanEntryStatus::Completed
                ),
                PlanEntry::new(
                    "make it pass",
                    PlanEntryPriority::Medium,
                    PlanEntryStatus::InProgress
                ),
                PlanEntry::new(
                    "refactor",
                    PlanEntryPriority::Medium,
                    PlanEntryStatus::Pending
                ),
            ]
        );
    }
}
