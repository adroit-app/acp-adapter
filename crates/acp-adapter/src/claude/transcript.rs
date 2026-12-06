//! Claude Code's own record of a session, a JSONL transcript under its
//! projects directory, read back as the history `session/load` replays.

use std::path::{Path, PathBuf};

use crate::acp::v1::schema::{
    ContentBlock, ContentChunk, ImageContent, MessageId, SessionId, SessionUpdate,
};
use crate::adapter::{AgentEvent, PromptId};
use serde_json::Value;

use crate::claude::translate::Claude;

/// Claude Code's configuration directory: `CLAUDE_CONFIG_DIR`, or `.claude`
/// in the home directory.
pub fn config_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR") {
        return Some(PathBuf::from(dir));
    }
    std::env::home_dir().map(|home| home.join(".claude"))
}

/// The name Claude Code gives the projects directory of `cwd`: the path with
/// every character but ASCII letters and digits replaced by `-`.
pub fn escape(cwd: &Path) -> String {
    cwd.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Whether `session` is one plain file name on every platform: one normal
/// path component, and none of the separators, drive or device prefixes
/// (`C:`, `\\?\`) Windows reads into a name, which make a join leave the
/// directory it was made under.
fn names_a_file(session: &str) -> bool {
    use std::path::Component;
    if session.contains(['/', '\\', ':', '\0']) {
        return false;
    }
    let mut components = Path::new(session).components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(name)), None) if name == session
    )
}

/// Where the transcript of `session`, started in `cwd`, is, if it exists.
/// Claude Code names the directory after the real path of `cwd`; a session
/// started elsewhere is found by its file name. A session id that is not a
/// bare file name (Claude Code's are UUIDs) names no transcript, so an id a
/// client sends never reaches outside the projects directory.
pub fn find(config: &Path, cwd: &Path, session: &str) -> Option<PathBuf> {
    if !names_a_file(session) {
        return None;
    }
    let projects = config.join("projects");
    let file = format!("{session}.jsonl");
    let mut candidates = vec![projects.join(escape(cwd)).join(&file)];
    if let Ok(real) = cwd.canonicalize() {
        candidates.push(projects.join(escape(&real)).join(&file));
    }
    if let Some(found) = candidates.into_iter().find(|path| path.is_file()) {
        return Some(found);
    }
    std::fs::read_dir(&projects)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path().join(&file))
        .find(|path| path.is_file())
}

/// A transcript read back.
#[derive(Debug, Default, PartialEq)]
pub struct History {
    pub updates: Vec<(SessionId, SessionUpdate)>,
    /// The ids of the user's prompts, which are the ids they were sent under.
    pub prompts: Vec<PromptId>,
}

/// Text Claude Code records as a user message that the user did not write:
/// the wrappers of slash commands and their output.
fn generated(text: &str) -> bool {
    ["<command-", "<local-command-", "<system-reminder>"]
        .iter()
        .any(|prefix| text.trim_start().starts_with(prefix))
}

/// Reads `jsonl`, the transcript of `session` in `cwd`.
pub fn read(session: &SessionId, cwd: &Path, jsonl: &str) -> History {
    let mut claude = Claude::new(session.clone(), cwd.to_path_buf());
    let mut history = History::default();
    for line in jsonl.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        // A subagent's own entries and Claude Code's notes to the model are
        // not the conversation the user had.
        if entry["isSidechain"] == true || entry["isMeta"] == true {
            continue;
        }
        match entry["type"].as_str() {
            Some("user") => {
                let content = &entry["message"]["content"];
                let mut chunks = Vec::new();
                match content {
                    Value::String(text) if !generated(text) => {
                        chunks.push(ContentBlock::from(text.clone()));
                    }
                    Value::Array(blocks) => {
                        for block in blocks {
                            match block["type"].as_str() {
                                Some("text") => {
                                    if let Some(text) =
                                        block["text"].as_str().filter(|text| !generated(text))
                                    {
                                        chunks.push(ContentBlock::from(text.to_string()));
                                    }
                                }
                                Some("image") => {
                                    let source = &block["source"];
                                    if let (Some(data), Some(mime)) =
                                        (source["data"].as_str(), source["media_type"].as_str())
                                    {
                                        chunks.push(ContentBlock::Image(ImageContent::new(
                                            data, mime,
                                        )));
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
                let id = entry["uuid"].as_str().map(str::to_string);
                if !chunks.is_empty()
                    && let Some(id) = &id
                {
                    history.prompts.push(PromptId(id.clone()));
                }
                for chunk in chunks {
                    history.updates.push((
                        session.clone(),
                        SessionUpdate::UserMessageChunk(
                            ContentChunk::new(chunk).message_id(id.clone().map(MessageId::new)),
                        ),
                    ));
                }
                collect(&mut history, claude.message(&entry));
            }
            Some("assistant") => collect(&mut history, claude.message(&entry)),
            _ => {}
        }
    }
    history
}

fn collect(history: &mut History, events: Vec<AgentEvent>) {
    for event in events {
        if let AgentEvent::Update { session, update } = event {
            history.updates.push((session, update));
        }
    }
}

/// The session's title a transcript holds, and whether the user set it:
/// the latest title the user set (`custom-title`), or else the latest one
/// Claude Code generated (`ai-title`).
pub fn title(jsonl: &str) -> Option<(String, bool)> {
    let (mut custom, mut generated) = (None, None);
    for line in jsonl.lines().filter(|line| line.contains("-title\"")) {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let text = |key: &str| {
            entry[key]
                .as_str()
                .map(str::trim)
                .filter(|title| !title.is_empty())
                .map(str::to_string)
        };
        match entry["type"].as_str() {
            Some("custom-title") => custom = text("customTitle").or(custom),
            Some("ai-title") => generated = text("aiTitle").or(generated),
            _ => {}
        }
    }
    custom
        .map(|title| (title, true))
        .or(generated.map(|title| (title, false)))
}

/// The transcript line that records a title the user set, as Claude Code
/// records its own renames.
pub fn title_entry(session: &str, title: &str) -> String {
    serde_json::json!({ "type": "custom-title", "customTitle": title, "sessionId": session })
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn the_user_s_latest_title_wins_over_the_generated_ones() {
        let jsonl = [
            r#"{"type":"ai-title","aiTitle":"First guess","sessionId":"s"}"#,
            r#"{"type":"user","message":{"role":"user","content":"hi"}}"#,
            r#"{"type":"custom-title","customTitle":"Mine","sessionId":"s"}"#,
            r#"{"type":"ai-title","aiTitle":"Later guess","sessionId":"s"}"#,
        ]
        .join("\n");
        assert_eq!(title(&jsonl), Some(("Mine".to_string(), true)));
    }

    #[test]
    fn without_one_the_latest_generated_title_stands() {
        let jsonl = [
            r#"{"type":"ai-title","aiTitle":"First guess","sessionId":"s"}"#,
            r#"{"type":"ai-title","aiTitle":"Better guess","sessionId":"s"}"#,
        ]
        .join("\n");
        assert_eq!(title(&jsonl), Some(("Better guess".to_string(), false)));
        assert_eq!(title(r#"{"type":"user"}"#), None);
    }

    #[test]
    fn a_title_the_user_sets_is_recorded_as_claude_code_records_a_rename() {
        let line = title_entry("s1", "Release prep");
        assert_eq!(title(&line), Some(("Release prep".to_string(), true)));
    }

    #[test]
    fn a_project_directory_is_named_after_its_path_with_punctuation_as_dashes() {
        assert_eq!(
            escape(Path::new(
                "/private/var/folders/qq/10gg_nj12/T/claude-probe"
            )),
            "-private-var-folders-qq-10gg-nj12-T-claude-probe"
        );
    }

    #[test]
    fn a_transcript_is_found_under_its_project_or_by_its_name() {
        let config = tempfile::tempdir().unwrap();
        let elsewhere = config.path().join("projects").join("-somewhere-else");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("s1.jsonl"), "").unwrap();
        assert_eq!(
            find(config.path(), Path::new("/work"), "s1"),
            Some(elsewhere.join("s1.jsonl"))
        );
        assert_eq!(find(config.path(), Path::new("/work"), "s2"), None);
    }

    #[test]
    fn a_session_id_that_is_a_path_finds_no_transcript_outside_the_projects() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        let project = config.join("projects").join("-work");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(root.path().join("victim.jsonl"), "").unwrap();
        std::fs::write(project.join("s1.jsonl"), "").unwrap();
        let outside = root.path().join("victim");
        assert_eq!(
            find(&config, Path::new("/work"), &outside.to_string_lossy()),
            None
        );
        assert_eq!(find(&config, Path::new("/work"), "../../victim"), None);
        assert_eq!(find(&config, Path::new("/work"), ".."), None);
        assert_eq!(find(&config, Path::new("/work"), ""), None);
        // Paths as Windows reads them name no file on any host.
        for id in [
            "C:victim",
            "C:",
            r"\\?\C:\victim",
            r"\\server\share\victim",
            r"..\victim",
            "a/b",
        ] {
            assert!(!names_a_file(id), "{id}");
        }
        assert!(names_a_file("0d3c2a9e-5b8f-4e0c-9a51-7f2e6b1c4d3a"));
        assert!(names_a_file("s1"));
        assert_eq!(
            find(&config, Path::new("/work"), "s1"),
            Some(project.join("s1.jsonl"))
        );
    }

    #[test]
    fn generated_user_text_is_not_replayed_as_the_user_s() {
        let jsonl = [
            r#"{"type":"user","uuid":"u1","message":{"role":"user","content":"<command-name>/clear</command-name>"}}"#,
            r#"{"type":"user","uuid":"u2","isMeta":true,"message":{"role":"user","content":"Caveat"}}"#,
            r#"{"type":"user","uuid":"u3","message":{"role":"user","content":"hello"}}"#,
        ]
        .join("\n");
        let history = read(&SessionId::new("s"), Path::new("/work"), &jsonl);
        assert_eq!(history.prompts, [PromptId("u3".into())]);
        assert_eq!(history.updates.len(), 1);
    }
}
