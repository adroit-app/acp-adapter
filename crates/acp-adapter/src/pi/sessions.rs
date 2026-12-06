//! Pi's own record of its sessions: JSONL files under its sessions
//! directory, one a session, found by the session's id, listed for
//! `session/list` and read back as the history `session/load` replays.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::acp::v1::schema::{
    ContentBlock, ContentChunk, ImageContent, MessageId, SessionId, SessionInfo, SessionUpdate,
    ToolCallContent, ToolCallStatus, ToolCallUpdate,
};
use crate::adapter::{ListQuery, SessionPage};
use crate::claude::translate::millis;
use crate::pi::translate::{ended, timing, tool_call};
use serde_json::Value;

/// The agent directory of a Pi run with `env`: `PI_CODING_AGENT_DIR` as
/// `env` or else the inherited environment sets it, or `.pi/agent` in the
/// home directory `env` gives.
pub fn agent_dir(env: &[(OsString, OsString)]) -> Option<PathBuf> {
    match crate::command::var(env, "PI_CODING_AGENT_DIR") {
        Some(dir) => {
            let dir = PathBuf::from(dir);
            match dir.strip_prefix("~") {
                Ok(rest) => crate::command::home(env).map(|home| home.join(rest)),
                Err(_) => Some(dir),
            }
        }
        None => crate::command::home(env).map(|home| home.join(".pi").join("agent")),
    }
}

/// Where a Pi run with `env` keeps its sessions: the directory acp-adapter
/// was given, which it also gives Pi; `PI_CODING_AGENT_SESSION_DIR`, which
/// Pi reads too, as `env` or else the inherited environment sets it; or
/// `sessions` in the agent directory.
pub fn sessions_dir(given: Option<&Path>, env: &[(OsString, OsString)]) -> Option<PathBuf> {
    if let Some(dir) = given {
        return Some(dir.to_path_buf());
    }
    if let Some(dir) = crate::command::var(env, "PI_CODING_AGENT_SESSION_DIR") {
        return Some(PathBuf::from(dir));
    }
    agent_dir(env).map(|dir| dir.join("sessions"))
}

/// The session files under `root`: in it, and in the folder Pi gives each
/// working directory there.
fn files(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return found;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            if let Ok(inner) = std::fs::read_dir(&path) {
                found.extend(
                    inner
                        .filter_map(Result::ok)
                        .map(|entry| entry.path())
                        .filter(|path| is_session_file(path)),
                );
            }
        } else if is_session_file(&path) {
            found.push(path);
        }
    }
    found
}

fn is_session_file(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == "jsonl")
        && path.is_file()
}

/// Whether `id` can be a session id Pi named a file after; anything else,
/// such as a path, names none.
fn plain(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        && !id.starts_with('.')
}

/// The first line of a session file: its header.
fn header(path: &Path) -> Option<Value> {
    use std::io::BufRead;
    let file = std::fs::File::open(path).ok()?;
    let mut line = String::new();
    std::io::BufReader::new(file).read_line(&mut line).ok()?;
    let header: Value = serde_json::from_str(&line).ok()?;
    (header["type"] == "session").then_some(header)
}

/// The file of session `id` under `root`, if Pi has one. Pi names a file
/// `<time>_<id>.jsonl`; its header says the id.
pub fn find(root: &Path, id: &str) -> Option<PathBuf> {
    if !plain(id) {
        return None;
    }
    let suffix = format!("_{id}.jsonl");
    files(root).into_iter().find(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(&suffix))
            && header(path).is_some_and(|header| header["id"] == id)
    })
}

/// A session file read back.
#[derive(Debug, Default, PartialEq)]
pub struct History {
    pub updates: Vec<(SessionId, SessionUpdate)>,
    /// The name the user gave the session.
    pub title: Option<String>,
}

/// The entries of the branch the session is on: from the first to the last
/// one written, by their parents. Pi keeps every branch it left in the same
/// file; the conversation goes on from the last entry.
fn branch(jsonl: &str) -> Vec<Value> {
    let entries: Vec<Value> = jsonl
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|entry| entry["id"].is_string() && entry["type"] != "session")
        .collect();
    let by_id: HashMap<&str, &Value> = entries
        .iter()
        .filter_map(|entry| Some((entry["id"].as_str()?, entry)))
        .collect();
    let mut path = Vec::new();
    let mut next = entries.last();
    while let Some(entry) = next {
        if path.len() > entries.len() {
            break;
        }
        path.push(entry.clone());
        next = entry["parentId"]
            .as_str()
            .and_then(|parent| by_id.get(parent).copied());
    }
    path.reverse();
    path
}

/// The text and images of a user message.
fn user_blocks(content: &Value) -> Vec<ContentBlock> {
    match content {
        Value::String(text) => vec![ContentBlock::from(text.clone())],
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| match part["type"].as_str() {
                Some("text") => part["text"]
                    .as_str()
                    .map(|text| ContentBlock::from(text.to_string())),
                Some("image") => match (part["data"].as_str(), part["mimeType"].as_str()) {
                    (Some(data), Some(mime)) => {
                        Some(ContentBlock::Image(ImageContent::new(data, mime)))
                    }
                    _ => None,
                },
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Reads `jsonl`, the file of `session` in `cwd`, as the conversation the
/// user had on its current branch.
pub fn read(session: &SessionId, cwd: &Path, jsonl: &str) -> History {
    let mut history = History::default();
    let mut calls: HashMap<String, (String, Value, u64)> = HashMap::new();
    let mut tell = |update: SessionUpdate| history.updates.push((session.clone(), update));
    let mut title = None;
    for entry in branch(jsonl) {
        let id = entry["id"].as_str().unwrap_or_default().to_string();
        let at = entry["timestamp"].as_str().and_then(millis).unwrap_or(0);
        match entry["type"].as_str() {
            Some("session_info") => {
                title = entry["name"]
                    .as_str()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_string);
            }
            Some("message") => {
                let message = &entry["message"];
                match message["role"].as_str() {
                    Some("user") => {
                        for block in user_blocks(&message["content"]) {
                            tell(SessionUpdate::UserMessageChunk(
                                ContentChunk::new(block).message_id(MessageId::new(id.as_str())),
                            ));
                        }
                    }
                    Some("assistant") => {
                        for part in message["content"].as_array().into_iter().flatten() {
                            match part["type"].as_str() {
                                Some("thinking") => {
                                    if let Some(text) =
                                        part["thinking"].as_str().filter(|text| !text.is_empty())
                                    {
                                        tell(SessionUpdate::AgentThoughtChunk(
                                            ContentChunk::new(ContentBlock::from(text.to_string()))
                                                .message_id(MessageId::new(format!(
                                                    "{id}/thinking"
                                                ))),
                                        ));
                                    }
                                }
                                Some("text") => {
                                    if let Some(text) =
                                        part["text"].as_str().filter(|text| !text.is_empty())
                                    {
                                        tell(SessionUpdate::AgentMessageChunk(
                                            ContentChunk::new(ContentBlock::from(text.to_string()))
                                                .message_id(MessageId::new(id.as_str())),
                                        ));
                                    }
                                }
                                Some("toolCall") => {
                                    let (Some(call), Some(name)) =
                                        (part["id"].as_str(), part["name"].as_str())
                                    else {
                                        continue;
                                    };
                                    let args = part["arguments"].clone();
                                    tell(SessionUpdate::ToolCall(tool_call(
                                        call,
                                        name,
                                        &args,
                                        cwd,
                                        ToolCallStatus::InProgress,
                                        timing(at, None),
                                    )));
                                    calls.insert(call.to_string(), (name.to_string(), args, at));
                                }
                                _ => {}
                            }
                        }
                    }
                    Some("toolResult") => {
                        let Some((name, args, started)) = message["toolCallId"]
                            .as_str()
                            .and_then(|call| calls.remove(call))
                        else {
                            continue;
                        };
                        let fields = ended(&name, &args, message, message["isError"] == true);
                        tell(SessionUpdate::ToolCallUpdate(
                            ToolCallUpdate::new(
                                message["toolCallId"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .to_string(),
                                fields,
                            )
                            .meta(timing(started, Some(at))),
                        ));
                    }
                    Some("bashExecution") => {
                        // A command the user ran in Pi itself.
                        let command = message["command"].as_str().unwrap_or_default();
                        let args = serde_json::json!({ "command": command });
                        let output = message["output"].as_str().unwrap_or_default();
                        let mut call = tool_call(
                            &id,
                            "bash",
                            &args,
                            cwd,
                            ToolCallStatus::Completed,
                            timing(at, Some(at)),
                        );
                        if !output.is_empty() {
                            call = call.content(vec![ToolCallContent::from(ContentBlock::from(
                                crate::pi::tools::shown_result("bash", &args, output),
                            ))]);
                        }
                        tell(SessionUpdate::ToolCall(call));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    history.title = title;
    history
}

/// The longest title a first message gives a listed session, in characters.
const TITLE_LIMIT: usize = 60;

/// A listed session's title: the name the user gave it, or else the first
/// line of its first message.
fn title(jsonl: &str) -> Option<String> {
    let mut name = None;
    let mut first = None;
    for entry in jsonl
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    {
        match entry["type"].as_str() {
            Some("session_info") => {
                name = entry["name"]
                    .as_str()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_string);
            }
            Some("message") if first.is_none() && entry["message"]["role"] == "user" => {
                first = user_blocks(&entry["message"]["content"])
                    .iter()
                    .find_map(|block| match block {
                        ContentBlock::Text(text) => text
                            .text
                            .lines()
                            .map(str::trim)
                            .find(|line| !line.is_empty())
                            .map(str::to_string),
                        _ => None,
                    });
            }
            _ => {}
        }
    }
    name.or(first.map(|line| {
        if line.chars().count() <= TITLE_LIMIT {
            line
        } else {
            let cut: String = line.chars().take(TITLE_LIMIT - 1).collect();
            format!("{}…", cut.trim_end())
        }
    }))
}

/// Whether the user said something in a session.
fn conversed(jsonl: &str) -> bool {
    jsonl
        .lines()
        .filter(|line| line.contains("\"user\""))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .any(|entry| entry["type"] == "message" && entry["message"]["role"] == "user")
}

/// How many sessions a page of [`list`] holds.
const PAGE: usize = 50;

/// One page of the sessions Pi has under `root`, most recently written
/// first: those that ran in `query.cwd`, or all of them without one. A
/// session is listed once the user said something in it.
pub fn list(root: &Path, query: &ListQuery) -> Result<SessionPage, crate::acp::Error> {
    let after = match &query.cursor {
        Some(cursor) => Some(
            cursor
                .split_once('/')
                .and_then(|(written, id)| Some((written.parse::<u128>().ok()?, id.to_string())))
                .ok_or_else(|| {
                    crate::acp::Error::invalid_params().data(format!("Unknown cursor {cursor}"))
                })?,
        ),
        None => None,
    };
    let cwds: Vec<PathBuf> = query
        .cwd
        .iter()
        .flat_map(|cwd| {
            let mut cwds = vec![cwd.clone()];
            if let Ok(real) = cwd.canonicalize()
                && real != *cwd
            {
                cwds.push(real);
            }
            cwds
        })
        .collect();
    let mut found: Vec<(u128, String, PathBuf, PathBuf)> = files(root)
        .into_iter()
        .filter_map(|path| {
            let header = header(&path)?;
            let id = header["id"].as_str()?.to_string();
            let cwd = PathBuf::from(header["cwd"].as_str()?);
            if !cwds.is_empty() && !cwds.contains(&cwd) {
                return None;
            }
            let written = std::fs::metadata(&path)
                .ok()?
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_nanos();
            Some((written, id, cwd, path))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut page = SessionPage::default();
    let mut rest = found
        .into_iter()
        .filter(|(written, id, _, _)| {
            after.as_ref().is_none_or(|(after_written, after_id)| {
                written < after_written || (written == after_written && id > after_id)
            })
        })
        .peekable();
    while page.sessions.len() < PAGE {
        let Some((written, id, cwd, path)) = rest.next() else {
            break;
        };
        let Ok(jsonl) = std::fs::read_to_string(&path) else {
            continue;
        };
        if !conversed(&jsonl) {
            continue;
        }
        let seconds = (written / 1_000_000_000) as u64;
        page.sessions.push(
            SessionInfo::new(id.clone(), query.cwd.clone().unwrap_or(cwd))
                .title(title(&jsonl))
                .updated_at(crate::codex::list::rfc3339(seconds)),
        );
        if page.sessions.len() == PAGE && rest.peek().is_some() {
            page.next_cursor = Some(format!("{written}/{id}"));
        }
    }
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn the_agent_directory_is_under_the_home_the_environment_gives() {
        let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let work = PathBuf::from("/home/work");
        let tilde = crate::command::env([(home, "/home/work"), ("PI_CODING_AGENT_DIR", "~/pi")]);
        assert_eq!(agent_dir(&tilde), Some(work.join("pi")));
        if std::env::var_os("PI_CODING_AGENT_DIR").is_none() {
            let plain = crate::command::env([(home, "/home/work")]);
            assert_eq!(agent_dir(&plain), Some(work.join(".pi").join("agent")));
        }
    }

    fn line(value: Value) -> String {
        format!("{value}\n")
    }

    fn session(id: &str, cwd: &str, entries: &[Value]) -> String {
        let mut jsonl = line(serde_json::json!({
            "type": "session", "version": 3, "id": id,
            "timestamp": "2026-12-06T07:54:35.915Z", "cwd": cwd,
        }));
        for entry in entries {
            jsonl.push_str(&line(entry.clone()));
        }
        jsonl
    }

    fn user(id: &str, parent: Option<&str>, text: &str) -> Value {
        serde_json::json!({
            "type": "message", "id": id, "parentId": parent,
            "timestamp": "2026-12-06T07:54:36.000Z",
            "message": { "role": "user", "content": [{ "type": "text", "text": text }] },
        })
    }

    #[test]
    fn a_session_is_found_by_its_id_in_its_folder_s_directory() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("--work--");
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("2026-12-06T07-54-35-915Z_s1.jsonl");
        std::fs::write(&file, session("s1", "/work", &[])).unwrap();
        assert_eq!(find(root.path(), "s1"), Some(file));
        assert_eq!(find(root.path(), "s2"), None);
    }

    #[test]
    fn an_id_that_is_a_path_names_no_session() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(find(root.path(), "../s1"), None);
        assert_eq!(find(root.path(), "a/b"), None);
    }

    #[test]
    fn the_history_is_the_branch_the_session_went_on_with() {
        let jsonl = session(
            "s1",
            "/work",
            &[
                user("a", None, "first"),
                user("b", Some("a"), "left behind"),
                user("c", Some("a"), "went on"),
            ],
        );
        let history = read(&SessionId::new("s1"), Path::new("/work"), &jsonl);
        let said: Vec<String> = history
            .updates
            .iter()
            .filter_map(|(_, update)| match update {
                SessionUpdate::UserMessageChunk(chunk) => match &chunk.content {
                    ContentBlock::Text(text) => Some(text.text.clone()),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(said, ["first", "went on"]);
    }

    #[test]
    fn a_listed_session_is_titled_by_its_name_or_else_its_first_line() {
        let named = session(
            "s1",
            "/work",
            &[
                user("a", None, "fix it\nplease"),
                serde_json::json!({ "type": "session_info", "id": "b", "parentId": "a", "name": "Mine" }),
            ],
        );
        assert_eq!(title(&named).as_deref(), Some("Mine"));
        let plain = session("s1", "/work", &[user("a", None, "\nfix it\nplease")]);
        assert_eq!(title(&plain).as_deref(), Some("fix it"));
    }

    #[test]
    fn sessions_are_listed_for_their_folder_once_the_user_said_something() {
        let root = tempfile::tempdir().unwrap();
        let write =
            |name: &str, jsonl: String| std::fs::write(root.path().join(name), jsonl).unwrap();
        write(
            "1_s1.jsonl",
            session("s1", "/work", &[user("a", None, "hi")]),
        );
        write(
            "2_s2.jsonl",
            session("s2", "/elsewhere", &[user("a", None, "hi")]),
        );
        write("3_s3.jsonl", session("s3", "/work", &[]));
        let page = list(
            root.path(),
            &ListQuery {
                cwd: Some(PathBuf::from("/work")),
                cursor: None,
            },
        )
        .unwrap();
        let ids: Vec<&str> = page
            .sessions
            .iter()
            .map(|info| info.session_id.0.as_ref())
            .collect();
        assert_eq!(ids, ["s1"]);
        let all = list(root.path(), &ListQuery::default()).unwrap();
        assert_eq!(all.sessions.len(), 2);
    }
}
