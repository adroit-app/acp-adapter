//! How Claude Code's tools look in ACP: their kind, title, the files they
//! touch and, for edits, the diff.

use std::path::{Path, PathBuf};

use crate::acp::v1::schema::{
    Diff, PlanEntry, PlanEntryPriority, PlanEntryStatus, ToolCallContent, ToolCallLocation,
    ToolKind,
};
use serde_json::Value;

/// What a tool call shows before it runs.
#[derive(Clone, Debug, PartialEq)]
pub struct Described {
    pub title: String,
    pub kind: ToolKind,
    pub locations: Vec<ToolCallLocation>,
    pub content: Vec<ToolCallContent>,
}

/// Tools whose calls start a subagent.
pub fn is_subagent(name: &str) -> bool {
    matches!(name, "Task" | "Agent")
}

/// The tool that keeps Claude Code's to-do list, which ACP shows as a plan.
pub const TODO_WRITE: &str = "TodoWrite";

/// The tool that asks the user questions with options.
pub const ASK_USER_QUESTION: &str = "AskUserQuestion";

/// The input keys that hold the path of the file a call touches.
pub const PATH_KEYS: [&str; 2] = ["file_path", "notebook_path"];

/// The input key that holds what a call of tool `name` writes or runs, for a
/// tool whose input is as long as that is.
pub fn written_key(name: &str) -> Option<&'static str> {
    match name {
        "Write" => Some("content"),
        "Edit" | "MultiEdit" => Some("new_string"),
        "NotebookEdit" => Some("new_source"),
        "Bash" => Some("command"),
        _ => None,
    }
}

fn path_in(cwd: &Path, path: &str) -> PathBuf {
    let path = Path::new(path);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

fn text(input: &Value, key: &str) -> Option<String> {
    input[key].as_str().map(str::to_string)
}

/// Describes a call of tool `name` with `input`, in `cwd`.
pub fn describe(name: &str, input: &Value, cwd: &Path) -> Described {
    let file = PATH_KEYS
        .iter()
        .find_map(|key| text(input, key))
        .map(|path| path_in(cwd, &path));
    let located = |line: Option<u32>| {
        file.iter()
            .map(|path| ToolCallLocation::new(path.clone()).line(line))
            .collect::<Vec<_>>()
    };
    let shown = |path: &Option<PathBuf>| {
        path.as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_default()
    };
    let (title, kind, locations, content) = match name {
        "Read" => {
            let line = input["offset"].as_u64().map(|line| line as u32);
            (
                format!("Read {}", shown(&file)),
                ToolKind::Read,
                located(line),
                Vec::new(),
            )
        }
        "Write" => {
            let content = file
                .iter()
                .map(|path| {
                    ToolCallContent::Diff(Diff::new(
                        path.clone(),
                        text(input, "content").unwrap_or_default(),
                    ))
                })
                .collect();
            (
                format!("Write {}", shown(&file)),
                ToolKind::Edit,
                located(None),
                content,
            )
        }
        "Edit" => {
            let content = file
                .iter()
                .map(|path| {
                    ToolCallContent::Diff(
                        Diff::new(path.clone(), text(input, "new_string").unwrap_or_default())
                            .old_text(text(input, "old_string")),
                    )
                })
                .collect();
            (
                format!("Edit {}", shown(&file)),
                ToolKind::Edit,
                located(None),
                content,
            )
        }
        "MultiEdit" => {
            let content = file
                .iter()
                .flat_map(|path| {
                    input["edits"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(move |edit| {
                            ToolCallContent::Diff(
                                Diff::new(
                                    path.clone(),
                                    text(edit, "new_string").unwrap_or_default(),
                                )
                                .old_text(text(edit, "old_string")),
                            )
                        })
                })
                .collect();
            (
                format!("Edit {}", shown(&file)),
                ToolKind::Edit,
                located(None),
                content,
            )
        }
        "NotebookEdit" => (
            format!("Edit {}", shown(&file)),
            ToolKind::Edit,
            located(None),
            Vec::new(),
        ),
        "Bash" => {
            let command = text(input, "command").unwrap_or_default();
            let title = text(input, "description").unwrap_or(command);
            (title, ToolKind::Execute, Vec::new(), Vec::new())
        }
        "BashOutput" | "KillShell" | "KillBash" => {
            (name.to_string(), ToolKind::Execute, Vec::new(), Vec::new())
        }
        "Glob" => (
            format!("Find {}", text(input, "pattern").unwrap_or_default()),
            ToolKind::Search,
            Vec::new(),
            Vec::new(),
        ),
        "Grep" => (
            format!("Search for {}", text(input, "pattern").unwrap_or_default()),
            ToolKind::Search,
            Vec::new(),
            Vec::new(),
        ),
        "WebFetch" => (
            format!("Fetch {}", text(input, "url").unwrap_or_default()),
            ToolKind::Fetch,
            Vec::new(),
            Vec::new(),
        ),
        "WebSearch" => (
            format!(
                "Search the web for {}",
                text(input, "query").unwrap_or_default()
            ),
            ToolKind::Fetch,
            Vec::new(),
            Vec::new(),
        ),
        _ if is_subagent(name) => (
            text(input, "description").unwrap_or_else(|| name.to_string()),
            ToolKind::Think,
            Vec::new(),
            Vec::new(),
        ),
        TODO_WRITE => (
            "Update the plan".to_string(),
            ToolKind::Think,
            Vec::new(),
            Vec::new(),
        ),
        ASK_USER_QUESTION => (
            text(&input["questions"][0], "question").unwrap_or_else(|| "Ask the user".to_string()),
            ToolKind::Think,
            Vec::new(),
            Vec::new(),
        ),
        "EnterPlanMode" | "ExitPlanMode" => (
            name.to_string(),
            ToolKind::SwitchMode,
            Vec::new(),
            Vec::new(),
        ),
        _ => (name.to_string(), ToolKind::Other, Vec::new(), Vec::new()),
    };
    Described {
        title,
        kind,
        locations,
        content,
    }
}

/// What an "always allow" answer to a permission for this call allows from
/// then on: the same command for Bash, the tool otherwise.
pub fn rule(name: &str, input: &Value) -> String {
    match (name, input["command"].as_str()) {
        ("Bash", Some(command)) => format!("Bash({command})"),
        _ => name.to_string(),
    }
}

/// The plan a TodoWrite call sets.
pub fn plan(input: &Value) -> Vec<PlanEntry> {
    input["todos"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|todo| {
            let status = match todo["status"].as_str() {
                Some("in_progress") => PlanEntryStatus::InProgress,
                Some("completed") => PlanEntryStatus::Completed,
                _ => PlanEntryStatus::Pending,
            };
            let priority = match todo["priority"].as_str() {
                Some("high") => PlanEntryPriority::High,
                Some("low") => PlanEntryPriority::Low,
                _ => PlanEntryPriority::Medium,
            };
            PlanEntry::new(
                todo["content"].as_str().unwrap_or_default(),
                priority,
                status,
            )
        })
        .collect()
}

/// A tool result's content as text: a string, or its text blocks joined.
pub fn result_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// A tool's result as the text its content shows. ACP clients render text
/// as Markdown, so output that is not Markdown — a command's output, a
/// file's contents, a search listing — is shown as a fenced code block;
/// a fence keeps it verbatim in any client that renders Markdown, where an
/// embedded resource would show differently from client to client. Prose,
/// such as a subagent's report or a fetched page's summary, stays Markdown.
pub fn shown_result(name: &str, input: &Value, text: &str) -> String {
    let language = match name {
        "Bash" | "BashOutput" | "KillShell" | "KillBash" => Some("console"),
        "Read" => Some(
            input["file_path"]
                .as_str()
                .and_then(|path| Path::new(path).extension())
                .and_then(|extension| extension.to_str())
                .map_or("", language_of),
        ),
        "Grep" | "Glob" | "LS" => Some(""),
        _ => None,
    };
    match language {
        Some(language) => fenced(text, language),
        None => text.to_string(),
    }
}

/// `text` in a code fence longer than any run of backticks inside it.
pub(crate) fn fenced(text: &str, language: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}{language}\n{text}\n{fence}")
}

/// The Markdown language name of a file extension, where they differ or are
/// known; the extension itself otherwise.
pub(crate) fn language_of(extension: &str) -> &str {
    match extension {
        "rs" => "rust",
        "py" => "python",
        "js" | "mjs" | "cjs" => "javascript",
        "ts" | "mts" | "cts" => "typescript",
        "rb" => "ruby",
        "md" => "markdown",
        "sh" | "bash" | "zsh" => "sh",
        "yml" => "yaml",
        "kt" => "kotlin",
        "hs" => "haskell",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn cwd() -> PathBuf {
        PathBuf::from("/work")
    }

    #[test]
    fn each_tool_has_the_acp_kind_of_what_it_does() {
        for (name, kind) in [
            ("Read", ToolKind::Read),
            ("Write", ToolKind::Edit),
            ("Edit", ToolKind::Edit),
            ("MultiEdit", ToolKind::Edit),
            ("NotebookEdit", ToolKind::Edit),
            ("Bash", ToolKind::Execute),
            ("BashOutput", ToolKind::Execute),
            ("Glob", ToolKind::Search),
            ("Grep", ToolKind::Search),
            ("WebFetch", ToolKind::Fetch),
            ("WebSearch", ToolKind::Fetch),
            ("Task", ToolKind::Think),
            ("Agent", ToolKind::Think),
            ("TodoWrite", ToolKind::Think),
            ("ExitPlanMode", ToolKind::SwitchMode),
            ("mcp__github__create_issue", ToolKind::Other),
        ] {
            assert_eq!(describe(name, &json!({}), &cwd()).kind, kind, "{name}");
        }
    }

    #[test]
    fn an_edit_shows_as_a_diff_of_the_file_it_changes() {
        let file = cwd().join("src/a.rs");
        let file = file.to_string_lossy();
        let described = describe(
            "Edit",
            &json!({ "file_path": "src/a.rs", "old_string": "a", "new_string": "b" }),
            &cwd(),
        );
        assert_eq!(described.title, format!("Edit {file}"));
        assert_eq!(
            described.content,
            [ToolCallContent::Diff(
                Diff::new(file.as_ref(), "b").old_text("a".to_string())
            )]
        );
        assert_eq!(described.locations, [ToolCallLocation::new(file.as_ref())]);
    }

    #[test]
    fn a_write_shows_as_a_diff_from_nothing() {
        let described = describe(
            "Write",
            &json!({ "file_path": "/tmp/new.txt", "content": "hello" }),
            &cwd(),
        );
        assert_eq!(
            described.content,
            [ToolCallContent::Diff(Diff::new("/tmp/new.txt", "hello"))]
        );
    }

    #[test]
    fn a_read_points_at_the_line_it_starts_from() {
        let described = describe(
            "Read",
            &json!({ "file_path": "/a.rs", "offset": 40 }),
            &cwd(),
        );
        assert_eq!(
            described.locations,
            [ToolCallLocation::new("/a.rs").line(40)]
        );
    }

    #[test]
    fn a_command_is_titled_by_its_description_or_else_itself() {
        assert_eq!(
            describe(
                "Bash",
                &json!({ "command": "ls", "description": "List files" }),
                &cwd()
            )
            .title,
            "List files"
        );
        assert_eq!(
            describe("Bash", &json!({ "command": "ls" }), &cwd()).title,
            "ls"
        );
    }

    #[test]
    fn always_allowing_a_command_allows_that_command_and_other_tools_wholesale() {
        assert_eq!(
            rule("Bash", &json!({ "command": "cargo test" })),
            "Bash(cargo test)"
        );
        assert_eq!(rule("Edit", &json!({ "file_path": "a" })), "Edit");
    }

    #[test]
    fn a_todo_list_becomes_a_plan() {
        let entries = plan(&json!({ "todos": [
            { "content": "write the test", "status": "completed" },
            { "content": "make it pass", "status": "in_progress" },
            { "content": "refactor", "status": "pending" },
        ] }));
        assert_eq!(
            entries,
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

    #[test]
    fn a_result_is_its_text_whether_a_string_or_blocks() {
        assert_eq!(result_text(&json!("done")), "done");
        assert_eq!(
            result_text(&json!([{ "type": "text", "text": "a" }, { "type": "text", "text": "b" }])),
            "a\nb"
        );
    }
    #[test]
    fn command_output_is_shown_as_a_console_code_block() {
        assert_eq!(
            shown_result("Bash", &json!({ "command": "ls" }), "a.rs\nb.rs"),
            "```console\na.rs\nb.rs\n```"
        );
    }

    #[test]
    fn a_file_s_contents_are_code_in_the_file_s_language() {
        assert_eq!(
            shown_result(
                "Read",
                &json!({ "file_path": "/w/src/main.rs" }),
                "fn main() {}"
            ),
            "```rust\nfn main() {}\n```"
        );
        assert_eq!(
            shown_result(
                "Read",
                &json!({ "file_path": "/w/notes" }),
                "# not a heading"
            ),
            "```\n# not a heading\n```"
        );
    }

    #[test]
    fn search_listings_are_code_without_a_language() {
        assert_eq!(
            shown_result("Grep", &json!({ "pattern": "x" }), "src/a.rs:1: x"),
            "```\nsrc/a.rs:1: x\n```"
        );
        assert_eq!(
            shown_result("Glob", &json!({ "pattern": "*.rs" }), "a.rs"),
            "```\na.rs\n```"
        );
    }

    #[test]
    fn the_fence_is_longer_than_any_run_of_backticks_inside() {
        assert_eq!(
            shown_result(
                "Read",
                &json!({ "file_path": "/w/README.md" }),
                "```sh\nls\n```"
            ),
            "````markdown\n```sh\nls\n```\n````"
        );
    }

    #[test]
    fn prose_results_stay_markdown() {
        for name in [
            "Task",
            "Agent",
            "WebFetch",
            "WebSearch",
            "Skill",
            "mcp__docs__search",
        ] {
            assert_eq!(
                shown_result(name, &json!({}), "**Found** it"),
                "**Found** it",
                "{name}"
            );
        }
    }
}
