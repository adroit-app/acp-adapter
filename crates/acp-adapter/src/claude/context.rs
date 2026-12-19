//! What fills Claude Code's context window.
//!
//! Pure: Claude Code is asked with a `get_context_usage` control request, the
//! data behind its `/context`.

use serde_json::{Value, json};

use crate::context::{ContextBreakdown, ContextItem, ContextPart, PartKind};

/// The request. `summary` is answered at once, from the last response's
/// usage and Claude Code's own estimates; `full` would call the token-count
/// API for each part every time a client looks.
pub fn request() -> Value {
    json!({ "subtype": "get_context_usage", "detail": "summary" })
}

/// The breakdown an answer gives; none when it is not one.
pub fn breakdown(answer: &Value) -> Option<ContextBreakdown> {
    let parts = answer["categories"]
        .as_array()?
        .iter()
        .filter_map(|category| part(category, answer))
        .collect();
    Some(ContextBreakdown {
        model: text(&answer["model"]),
        used: answer["totalTokens"].as_u64()?,
        size: answer["rawMaxTokens"]
            .as_u64()
            .or_else(|| answer["maxTokens"].as_u64())?,
        parts,
    })
}

fn part(category: &Value, answer: &Value) -> Option<ContextPart> {
    let kind = match category["kind"].as_str() {
        Some("used") => PartKind::Used,
        Some("free") => PartKind::Free,
        Some("buffer") => PartKind::Reserved,
        Some("deferred") => PartKind::Deferred,
        // A part that cannot be placed would be counted wrong.
        _ => return None,
    };
    let mut items = items(category["id"].as_str().unwrap_or_default(), answer);
    items.retain(|item| item.tokens > 0);
    items.sort_by_key(|item| std::cmp::Reverse(item.tokens));
    Some(ContextPart {
        name: text(&category["name"])?,
        tokens: category["tokens"].as_u64()?,
        kind,
        items,
    })
}

/// What the part `id` is made of. Claude Code lists each kind of thing apart
/// from the parts, under names of its own.
fn items(id: &str, answer: &Value) -> Vec<ContextItem> {
    let listed = |list: &Value, name: &str, sources: &[&str]| -> Vec<ContextItem> {
        list.as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| {
                Some(ContextItem {
                    name: text(&item[name])?,
                    source: sources.iter().find_map(|source| text(&item[*source])),
                    tokens: item["tokens"].as_u64()?,
                })
            })
            .collect()
    };
    // A tool is in the window unless Claude Code says it is not loaded.
    let loaded = |list: &Value, wanted: bool| -> Value {
        list.as_array()
            .into_iter()
            .flatten()
            .filter(|tool| (tool["isLoaded"] != false) == wanted)
            .cloned()
            .collect()
    };
    match id {
        "system_prompt" => listed(&answer["systemPromptSections"], "name", &[]),
        "system_tools" => listed(&answer["systemTools"], "name", &[]),
        "system_tools_deferred" => {
            listed(&loaded(&answer["deferredBuiltinTools"], false), "name", &[])
        }
        "mcp_tools" => listed(&loaded(&answer["mcpTools"], true), "name", &["serverName"]),
        "mcp_tools_deferred" => {
            listed(&loaded(&answer["mcpTools"], false), "name", &["serverName"])
        }
        "mcp_instructions" => listed(&answer["mcpInstructions"], "serverName", &[]),
        "custom_agents" => listed(&answer["agents"], "agentType", &["source"]),
        "memory_files" => listed(&answer["memoryFiles"], "path", &["type"]),
        "skills" => listed(
            &answer["skills"]["skillFrontmatter"],
            "name",
            &["pluginName", "source"],
        ),
        "messages" => messages(&answer["messageBreakdown"]),
        _ => Vec::new(),
    }
}

fn messages(breakdown: &Value) -> Vec<ContextItem> {
    [
        ("User messages", "userMessageTokens"),
        ("Assistant messages", "assistantMessageTokens"),
        ("Tool calls", "toolCallTokens"),
        ("Tool results", "toolResultTokens"),
        ("Attachments", "attachmentTokens"),
    ]
    .into_iter()
    .filter_map(|(name, tokens)| {
        Some(ContextItem {
            name: name.into(),
            source: None,
            tokens: breakdown[tokens].as_u64()?,
        })
    })
    .collect()
}

fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn item(name: &str, source: Option<&str>, tokens: u64) -> ContextItem {
        ContextItem {
            name: name.into(),
            source: source.map(Into::into),
            tokens,
        }
    }

    fn items_of(id: &str, mut answer: Value) -> Vec<ContextItem> {
        answer["categories"] = json!([{ "id": id, "name": "Part", "tokens": 9, "kind": "used" }]);
        answer["totalTokens"] = json!(9);
        answer["rawMaxTokens"] = json!(100);
        breakdown(&answer).unwrap().parts.remove(0).items
    }

    #[test]
    fn each_part_is_told_with_how_it_stands_to_the_window() {
        let answer = json!({
            "categories": [
                { "id": "system_prompt", "name": "System prompt", "tokens": 2253, "color": "promptBorder", "kind": "used" },
                { "id": "system_tools_deferred", "name": "System tools (deferred)", "tokens": 10246, "isDeferred": true, "kind": "deferred" },
                { "id": "autocompact_buffer", "name": "Autocompact buffer", "tokens": 33000, "kind": "buffer" },
                { "id": "free_space", "name": "Free space", "tokens": 164747, "kind": "free" },
            ],
            "totalTokens": 2253, "maxTokens": 180000, "rawMaxTokens": 200000,
            "model": "claude-opus-5-5",
        });
        let part = |name: &str, tokens, kind| ContextPart {
            name: name.into(),
            tokens,
            kind,
            items: Vec::new(),
        };
        assert_eq!(
            breakdown(&answer),
            Some(ContextBreakdown {
                model: Some("claude-opus-5-5".into()),
                used: 2253,
                size: 200000,
                parts: vec![
                    part("System prompt", 2253, PartKind::Used),
                    part("System tools (deferred)", 10246, PartKind::Deferred),
                    part("Autocompact buffer", 33000, PartKind::Reserved),
                    part("Free space", 164747, PartKind::Free),
                ],
            })
        );
    }

    #[test]
    fn a_part_lists_what_it_is_made_of_largest_first() {
        assert_eq!(
            items_of(
                "memory_files",
                json!({ "memoryFiles": [
                    { "path": "/work/CLAUDE.md", "type": "Project", "tokens": 10 },
                    { "path": "/home/me/CLAUDE.md", "type": "User", "tokens": 30 },
                ] })
            ),
            [
                item("/home/me/CLAUDE.md", Some("User"), 30),
                item("/work/CLAUDE.md", Some("Project"), 10),
            ]
        );
        assert_eq!(
            items_of(
                "skills",
                json!({ "skills": { "skillFrontmatter": [
                    { "name": "pdf", "source": "plugin", "pluginName": "office", "tokens": 5 },
                    { "name": "run", "source": "built-in", "tokens": 4 },
                ] } })
            ),
            [
                item("pdf", Some("office"), 5),
                item("run", Some("built-in"), 4)
            ]
        );
    }

    #[test]
    fn the_tools_out_of_the_window_are_told_apart_from_those_in_it() {
        let tools = json!({ "mcpTools": [
            { "name": "search", "serverName": "docs", "tokens": 7 },
            { "name": "read", "serverName": "docs", "tokens": 6, "isLoaded": true },
            { "name": "write", "serverName": "docs", "tokens": 5, "isLoaded": false },
        ] });
        assert_eq!(
            items_of("mcp_tools", tools.clone()),
            [
                item("search", Some("docs"), 7),
                item("read", Some("docs"), 6)
            ]
        );
        assert_eq!(
            items_of("mcp_tools_deferred", tools),
            [item("write", Some("docs"), 5)]
        );
    }

    #[test]
    fn the_messages_are_told_by_who_wrote_them_without_what_there_is_none_of() {
        assert_eq!(
            items_of(
                "messages",
                json!({ "messageBreakdown": {
                    "toolCallTokens": 3, "toolResultTokens": 40, "attachmentTokens": 0,
                    "assistantMessageTokens": 20, "userMessageTokens": 10,
                } })
            ),
            [
                item("Tool results", None, 40),
                item("Assistant messages", None, 20),
                item("User messages", None, 10),
                item("Tool calls", None, 3),
            ]
        );
    }

    #[test]
    fn an_answer_without_parts_is_no_breakdown() {
        assert_eq!(breakdown(&json!({})), None);
    }
}
