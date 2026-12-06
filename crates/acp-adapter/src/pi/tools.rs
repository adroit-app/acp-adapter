//! How Pi's built-in tools look in ACP: their kind, title, the files they
//! touch and, for edits, the diff. Pi documents what each built-in tool does
//! and the arguments it takes; a tool it does not document, such as one an
//! extension or an MCP server adds, is told by its name alone.

use std::path::{Path, PathBuf};

use crate::acp::v1::schema::{Diff, ToolCallContent, ToolCallLocation, ToolKind};
use crate::claude::tools::{Described, fenced, language_of};
use serde_json::Value;

fn path_in(cwd: &Path, path: &str) -> PathBuf {
    let path = Path::new(path);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

fn text<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args[key].as_str()
}

/// Describes a call of Pi's tool `name` with `args`, in `cwd`.
pub fn describe(name: &str, args: &Value, cwd: &Path) -> Described {
    let file = text(args, "path").map(|path| path_in(cwd, path));
    let shown = file
        .as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    let located = |line: Option<u32>| {
        file.iter()
            .map(|path| ToolCallLocation::new(path.clone()).line(line))
            .collect::<Vec<_>>()
    };
    let (title, kind, locations, content) = match name {
        "read" => {
            let line = args["offset"].as_u64().map(|line| line as u32);
            (
                format!("Read {shown}"),
                ToolKind::Read,
                located(line),
                Vec::new(),
            )
        }
        "write" => {
            let content = file
                .iter()
                .map(|path| {
                    ToolCallContent::Diff(Diff::new(
                        path.clone(),
                        text(args, "content").unwrap_or_default(),
                    ))
                })
                .collect();
            (
                format!("Write {shown}"),
                ToolKind::Edit,
                located(None),
                content,
            )
        }
        "edit" => {
            let content = file
                .iter()
                .flat_map(|path| {
                    args["edits"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(move |edit| {
                            ToolCallContent::Diff(
                                Diff::new(path.clone(), text(edit, "newText").unwrap_or_default())
                                    .old_text(text(edit, "oldText").map(str::to_string)),
                            )
                        })
                })
                .collect();
            (
                format!("Edit {shown}"),
                ToolKind::Edit,
                located(None),
                content,
            )
        }
        "bash" | "powershell" => (
            text(args, "command").unwrap_or(name).to_string(),
            ToolKind::Execute,
            Vec::new(),
            Vec::new(),
        ),
        "grep" => {
            let pattern = text(args, "pattern").unwrap_or_default();
            let title = match text(args, "path") {
                Some(path) => format!("Search for {pattern} in {path}"),
                None => format!("Search for {pattern}"),
            };
            (title, ToolKind::Search, Vec::new(), Vec::new())
        }
        "find" => {
            let pattern = text(args, "pattern").unwrap_or_default();
            let title = match text(args, "path") {
                Some(path) => format!("Find {pattern} in {path}"),
                None => format!("Find {pattern}"),
            };
            (title, ToolKind::Search, Vec::new(), Vec::new())
        }
        "ls" => (
            format!("List {}", text(args, "path").unwrap_or(".")),
            ToolKind::Read,
            located(None),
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
/// then on: the same command for `bash`, the tool otherwise.
pub fn rule(name: &str, args: &Value) -> String {
    match (name, text(args, "command")) {
        ("bash" | "powershell", Some(command)) => format!("{name}({command})"),
        _ => name.to_string(),
    }
}

/// A tool result's content as text: its text blocks joined.
pub fn result_text(result: &Value) -> String {
    result["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A tool's result as the text its content shows: output that is not
/// Markdown — a command's output, a file's contents, a listing — in a fenced
/// code block, as for Claude Code; prose as it is.
pub fn shown_result(name: &str, args: &Value, text: &str) -> String {
    let language = match name {
        "bash" | "powershell" => Some("console"),
        "read" => Some(
            args["path"]
                .as_str()
                .and_then(|path| Path::new(path).extension())
                .and_then(|extension| extension.to_str())
                .map_or("", language_of),
        ),
        "grep" | "find" | "ls" => Some(""),
        _ => None,
    };
    match language {
        Some(language) => fenced(text, language),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    const CWD: &str = "/work";

    #[test]
    fn a_command_is_titled_by_itself_and_executes() {
        let described = describe("bash", &json!({ "command": "cargo test" }), Path::new(CWD));
        assert_eq!(described.title, "cargo test");
        assert_eq!(described.kind, ToolKind::Execute);
    }

    #[test]
    fn a_read_names_the_file_from_the_folder_and_the_line_it_starts_at() {
        let described = describe(
            "read",
            &json!({ "path": "src/lib.rs", "offset": 10 }),
            Path::new(CWD),
        );
        let file = Path::new(CWD).join("src/lib.rs");
        assert_eq!(described.title, format!("Read {}", file.display()));
        assert_eq!(described.kind, ToolKind::Read);
        assert_eq!(
            described.locations,
            [ToolCallLocation::new(file).line(Some(10))]
        );
    }

    #[test]
    fn an_edit_shows_each_replacement_as_a_diff() {
        let described = describe(
            "edit",
            &json!({ "path": "/work/a.rs", "edits": [
                { "oldText": "a", "newText": "b" },
                { "oldText": "c", "newText": "d" },
            ] }),
            Path::new(CWD),
        );
        assert_eq!(described.kind, ToolKind::Edit);
        assert_eq!(
            described.content,
            [
                ToolCallContent::Diff(Diff::new("/work/a.rs", "b").old_text("a".to_string())),
                ToolCallContent::Diff(Diff::new("/work/a.rs", "d").old_text("c".to_string())),
            ]
        );
    }

    #[test]
    fn a_write_shows_the_new_file_as_a_diff() {
        let described = describe(
            "write",
            &json!({ "path": "/work/a.md", "content": "hi" }),
            Path::new(CWD),
        );
        assert_eq!(described.title, "Write /work/a.md");
        assert_eq!(
            described.content,
            [ToolCallContent::Diff(Diff::new("/work/a.md", "hi"))]
        );
    }

    #[test]
    fn searches_are_titled_by_what_they_look_for_and_where() {
        let cwd = Path::new(CWD);
        let grep = describe("grep", &json!({ "pattern": "fn main", "path": "src" }), cwd);
        assert_eq!(
            (grep.title.as_str(), grep.kind),
            ("Search for fn main in src", ToolKind::Search)
        );
        let find = describe("find", &json!({ "pattern": "*.rs" }), cwd);
        assert_eq!(
            (find.title.as_str(), find.kind),
            ("Find *.rs", ToolKind::Search)
        );
        assert_eq!(describe("ls", &json!({}), cwd).title, "List .");
    }

    #[test]
    fn a_tool_pi_does_not_document_is_told_by_its_name() {
        let described = describe("mcp__docs__search", &json!({ "q": "x" }), Path::new(CWD));
        assert_eq!(described.title, "mcp__docs__search");
        assert_eq!(described.kind, ToolKind::Other);
    }

    #[test]
    fn always_allowing_a_command_allows_that_command_and_other_tools_wholly() {
        assert_eq!(rule("bash", &json!({ "command": "ls" })), "bash(ls)");
        assert_eq!(rule("edit", &json!({ "path": "a" })), "edit");
    }

    #[test]
    fn output_that_is_not_prose_is_fenced() {
        assert_eq!(
            shown_result("bash", &json!({}), "ok"),
            "```console\nok\n```"
        );
        assert_eq!(
            shown_result("read", &json!({ "path": "a.rs" }), "fn a() {}"),
            "```rust\nfn a() {}\n```"
        );
        assert_eq!(shown_result("edit", &json!({}), "Done."), "Done.");
    }
}
