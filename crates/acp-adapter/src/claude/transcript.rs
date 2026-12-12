//! Claude Code's own record of a session, a JSONL transcript under its
//! projects directory, read back as the history `session/load` replays.

use std::path::{Path, PathBuf};

use crate::acp::v1::schema::StopReason;
use crate::acp::v1::schema::{
    ContentBlock, ContentChunk, ImageContent, MessageId, SessionId, SessionInfo, SessionUpdate,
};
use crate::adapter::{AgentEvent, Ending, HistoryEntry, ListQuery, PromptId, SessionPage};
use serde_json::Value;

use crate::claude::translate::{Claude, millis};

/// The environment variable that names Claude Code's configuration
/// directory.
pub const CONFIG_DIR_VAR: &str = "CLAUDE_CONFIG_DIR";

/// The configuration directory of a Claude Code run with `env`:
/// `CLAUDE_CONFIG_DIR` as `env` or else the inherited environment sets it,
/// or `.claude` in the home directory `env` gives.
pub fn config_dir(env: &[(std::ffi::OsString, std::ffi::OsString)]) -> Option<PathBuf> {
    if let Some(dir) = crate::command::var(env, CONFIG_DIR_VAR) {
        return Some(PathBuf::from(dir));
    }
    crate::command::home(env).map(|home| home.join(".claude"))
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
    pub entries: Vec<HistoryEntry>,
    /// The ids of the user's prompts, which are the ids they were sent under.
    pub prompts: Vec<PromptId>,
}

impl History {
    /// The updates told, without the turns they fall in.
    pub fn updates(&self) -> impl Iterator<Item = (&SessionId, &SessionUpdate)> {
        self.entries.iter().filter_map(|entry| match entry {
            HistoryEntry::Update { session, update } => Some((session, update.as_ref())),
            _ => None,
        })
    }
}

/// The turn a transcript is in as it is read.
#[derive(Default)]
struct Turn {
    open: bool,
    /// How the turn ends if nothing follows: the model's last stop, and when.
    ending: Option<(Ending, Option<u64>)>,
    /// When the latest entry was written.
    last: Option<u64>,
}

impl Turn {
    /// A prompt: it begins a turn, unless the model is still at work on
    /// the open one and takes it there.
    fn begin(&mut self, history: &mut History, at: Option<u64>) {
        if !self.open || self.ending.is_some() {
            self.end(history);
            self.open = true;
            history.entries.push(HistoryEntry::TurnBegan { at });
        }
    }

    /// The model stopped: the turn ends here, unless it goes on.
    fn stopped(&mut self, stop: StopReason, at: Option<u64>) {
        if self.open {
            self.ending = Some((Ending::Stopped(stop), at));
        }
    }

    /// Ends the open turn as it stands, at `at` when given.
    fn end_at(&mut self, history: &mut History, at: Option<u64>) {
        if let Some((_, end)) = &mut self.ending
            && at.is_some()
        {
            *end = at;
        }
        self.end(history);
    }

    fn end(&mut self, history: &mut History) {
        if !std::mem::take(&mut self.open) {
            return;
        }
        let (ending, at) = match self.ending.take() {
            Some((ending, at)) => (Some(ending), at),
            None => (None, self.last),
        };
        history.entries.push(HistoryEntry::TurnEnded { ending, at });
    }
}

/// The text Claude Code records where the user interrupted a turn.
fn interruption(text: &str) -> bool {
    text.trim_start()
        .starts_with("[Request interrupted by user")
}

/// Text Claude Code records as a user message that the user did not write:
/// the wrappers of slash commands and their output, and interruptions.
fn generated(text: &str) -> bool {
    interruption(text)
        || ["<command-", "<local-command-", "<system-reminder>"]
            .iter()
            .any(|prefix| text.trim_start().starts_with(prefix))
}

/// Reads `jsonl`, the transcript of `session` in `cwd`.
pub fn read(session: &SessionId, cwd: &Path, jsonl: &str) -> History {
    let mut claude = Claude::new(session.clone(), cwd.to_path_buf());
    let mut history = History::default();
    let mut turn = Turn::default();
    for line in jsonl.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        // A subagent's own entries and Claude Code's notes to the model are
        // not the conversation the user had.
        if entry["isSidechain"] == true || entry["isMeta"] == true {
            continue;
        }
        let at = entry["timestamp"].as_str().and_then(millis);
        if at.is_some() {
            turn.last = at;
        }
        match entry["type"].as_str() {
            Some("system") if entry["subtype"] == "turn_duration" => turn.end_at(&mut history, at),
            Some("system") if entry["subtype"] == "compact_boundary" => {
                collect(&mut history, claude.message(&entry));
            }
            Some("user") if entry["isCompactSummary"] == true => {
                collect(&mut history, claude.message(&entry));
            }
            Some("user") if let Some(notification) = task_notification(&entry) => {
                collect(&mut history, claude.message(&notification));
            }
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
                if interrupted(content) {
                    turn.stopped(StopReason::Cancelled, at);
                    turn.end(&mut history);
                }
                let id = entry["uuid"].as_str().map(str::to_string);
                let taken = !chunks.is_empty();
                if taken {
                    turn.begin(&mut history, at);
                    if let Some(id) = &id {
                        history.prompts.push(PromptId(id.clone()));
                    }
                }
                for chunk in chunks {
                    history.entries.push(HistoryEntry::from((
                        session.clone(),
                        SessionUpdate::UserMessageChunk(
                            ContentChunk::new(chunk).message_id(id.clone().map(MessageId::new)),
                        ),
                    )));
                }
                #[cfg(feature = "v2")]
                if taken && let (Some(id), Some(at)) = (&id, at) {
                    history
                        .entries
                        .push(HistoryEntry::user_message_taken(session.clone(), id, at));
                }
                collect(&mut history, claude.message(&entry));
            }
            Some("assistant") => {
                if let Some(stop) = model_stop(&entry["message"]["stop_reason"]) {
                    turn.stopped(stop, at);
                }
                collect(&mut history, claude.message(&entry));
            }
            _ => {}
        }
    }
    turn.end(&mut history);
    // A subagent the transcript never recorded the end of is not running in
    // the history.
    collect(&mut history, claude.ended());
    history
}

/// The task notification a transcript records as a user message, as the
/// `task_notification` Claude Code prints live.
fn task_notification(entry: &Value) -> Option<Value> {
    // The text alone could be a prompt the user pasted; the origin is
    // Claude Code's own.
    let origin = &entry["origin"];
    if origin["kind"] != "task-notification" {
        return None;
    }
    let content = &entry["message"]["content"];
    let text = content
        .as_str()
        .or_else(|| content[0]["text"].as_str())?
        .trim_start();
    if !text.starts_with("<task-notification>") {
        return None;
    }
    let tag = |name: &str| {
        let open = format!("<{name}>");
        let start = text.find(&open)? + open.len();
        let end = start + text[start..].find(&format!("</{name}>"))?;
        Some(text[start..end].trim().to_string())
    };
    Some(serde_json::json!({
        "type": "system",
        "subtype": "task_notification",
        "task_id": tag("task-id"),
        "tool_use_id": tag("tool-use-id"),
        "status": tag("status"),
        "run_id": origin["runId"],
    }))
}

/// Whether `content`, a user message, says the user interrupted the turn.
fn interrupted(content: &Value) -> bool {
    match content {
        Value::String(text) => interruption(text),
        Value::Array(blocks) => blocks
            .iter()
            .any(|block| block["text"].as_str().is_some_and(interruption)),
        _ => false,
    }
}

/// How the turn stands when the model stops with `reason`: `None` when the
/// model stopped to use a tool and the turn goes on.
fn model_stop(reason: &Value) -> Option<StopReason> {
    match reason.as_str()? {
        "end_turn" | "stop_sequence" => Some(StopReason::EndTurn),
        "max_tokens" => Some(StopReason::MaxTokens),
        "refusal" => Some(StopReason::Refusal),
        _ => None,
    }
}

fn collect(history: &mut History, events: Vec<AgentEvent>) {
    for event in events {
        match event {
            AgentEvent::Update { session, update } => {
                history.entries.push(HistoryEntry::from((session, update)));
            }
            #[cfg(feature = "v2")]
            AgentEvent::V2Update { session, update } => {
                history.entries.push(HistoryEntry::V2Update {
                    session,
                    update: Box::new(update),
                });
            }
            _ => {}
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

/// How many sessions a page of [`list`] holds.
const PAGE: usize = 50;

/// One page of the sessions Claude Code has transcripts of, most recently
/// written first: those of `query.cwd`'s project, or of every project
/// without one. A transcript is the user's session only when the user said
/// something in it; Claude Code also leaves transcripts that hold only its
/// own bookkeeping. A session listed without a folder asked for is in the
/// folder its transcript records, as the project directory's name cannot
/// be read back into a path.
pub fn list(config: &Path, query: &ListQuery) -> Result<SessionPage, crate::acp::Error> {
    let after = match &query.cursor {
        Some(cursor) => Some(parse_cursor(cursor).ok_or_else(|| {
            crate::acp::Error::invalid_params().data(format!("Unknown cursor {cursor}"))
        })?),
        None => None,
    };
    let projects = config.join("projects");
    let dirs: Vec<PathBuf> = match &query.cwd {
        Some(cwd) => {
            let mut dirs = vec![projects.join(escape(cwd))];
            if let Ok(real) = cwd.canonicalize()
                && real != *cwd
            {
                dirs.push(projects.join(escape(&real)));
            }
            dirs
        }
        None => std::fs::read_dir(&projects)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect(),
    };
    let mut found: Vec<(u128, String, PathBuf)> = dirs
        .iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension()? != "jsonl" {
                return None;
            }
            let id = path.file_stem()?.to_str()?.to_string();
            let metadata = entry
                .metadata()
                .ok()
                .filter(|metadata| metadata.is_file())?;
            let written = metadata
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_nanos();
            Some((written, id, path))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    // A folder and its real path may both have a project holding the same
    // session; the newest transcript is the one Claude Code goes on.
    let mut seen = std::collections::HashSet::new();
    found.retain(|(_, id, _)| seen.insert(id.clone()));
    let mut page = SessionPage::default();
    let mut rest = found
        .into_iter()
        .filter(|(written, id, _)| {
            after.as_ref().is_none_or(|(after_written, after_id)| {
                (written < after_written) || (written == after_written && id > after_id)
            })
        })
        .peekable();
    while page.sessions.len() < PAGE {
        let Some((written, id, path)) = rest.next() else {
            break;
        };
        let Ok(jsonl) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Some(recorded) = conversed(&jsonl) else {
            continue;
        };
        let Some(cwd) = query.cwd.clone().or(recorded) else {
            continue;
        };
        let seconds = (written / 1_000_000_000) as u64;
        page.sessions.push(
            SessionInfo::new(id.clone(), cwd)
                .title(title(&jsonl).map(|(title, _)| title))
                .updated_at(crate::codex::list::rfc3339(seconds)),
        );
        if page.sessions.len() == PAGE && rest.peek().is_some() {
            page.next_cursor = Some(format!("{written}/{id}"));
        }
    }
    Ok(page)
}

/// Where a page ended: the last session's write time and id.
fn parse_cursor(cursor: &str) -> Option<(u128, String)> {
    let (written, id) = cursor.split_once('/')?;
    Some((written.parse().ok()?, id.to_string()))
}

/// Whether the user said something in a transcript, and if so, the folder
/// it records the session ran in.
fn conversed(jsonl: &str) -> Option<Option<PathBuf>> {
    let entry = jsonl
        .lines()
        .filter(|line| line.contains("\"user\""))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|entry| {
            entry["type"] == "user" && entry["isSidechain"] != true && entry["isMeta"] != true
        })?;
    Some(entry["cwd"].as_str().map(PathBuf::from))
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
    use crate::acp::schema::MaybeUndefined;
    use crate::acp::v1::schema::CompactionStatus;
    use pretty_assertions::assert_eq;

    /// Each turn bound the history holds: `"began"` or how the turn ended,
    /// and when.
    fn turns(history: &History) -> Vec<(String, Option<u64>)> {
        history
            .entries
            .iter()
            .filter_map(|entry| match entry {
                HistoryEntry::TurnBegan { at } => Some(("began".into(), *at)),
                HistoryEntry::TurnEnded { ending, at } => Some((format!("{ending:?}"), *at)),
                _ => None,
            })
            .collect()
    }

    fn at(time: &str) -> Option<u64> {
        crate::claude::translate::millis(time)
    }

    #[test]
    fn a_turn_begins_at_a_prompt_and_ends_where_the_model_last_stopped() {
        let jsonl = [
            r#"{"type":"user","uuid":"u1","timestamp":"2026-12-12T14:09:30.526Z","message":{"role":"user","content":"run it"}}"#,
            r#"{"type":"assistant","uuid":"a1","timestamp":"2026-12-12T14:09:32.169Z","message":{"id":"m1","role":"assistant","stop_reason":"tool_use","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"echo TWO"}}]}}"#,
            r#"{"type":"user","uuid":"u2","timestamp":"2026-12-12T14:09:32.376Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"TWO"}]}}"#,
            r#"{"type":"assistant","uuid":"a2","timestamp":"2026-12-12T14:09:33.111Z","message":{"id":"m2","role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"TWO"}]}}"#,
        ]
        .join("\n");
        let history = read(&SessionId::new("s"), Path::new("/work"), &jsonl);
        assert_eq!(
            turns(&history),
            [
                ("began".into(), at("2026-12-12T14:09:30.526Z")),
                (
                    "Some(Stopped(EndTurn))".into(),
                    at("2026-12-12T14:09:33.111Z")
                ),
            ]
        );
        assert!(matches!(
            history.entries.first(),
            Some(HistoryEntry::TurnBegan { .. })
        ));
        assert!(matches!(
            history.entries.last(),
            Some(HistoryEntry::TurnEnded { .. })
        ));
    }

    #[test]
    fn a_turn_ends_where_claude_code_recorded_its_duration() {
        let jsonl = [
            r#"{"type":"user","uuid":"u1","timestamp":"2026-11-22T12:30:20.000Z","message":{"role":"user","content":"go"}}"#,
            r#"{"type":"assistant","uuid":"a1","timestamp":"2026-11-22T12:45:10.000Z","message":{"id":"m1","role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"done"}]}}"#,
            r#"{"type":"system","subtype":"turn_duration","durationMs":899093,"uuid":"d1","timestamp":"2026-11-22T12:45:20.033Z"}"#,
        ]
        .join("\n");
        let history = read(&SessionId::new("s"), Path::new("/work"), &jsonl);
        assert_eq!(
            turns(&history),
            [
                ("began".into(), at("2026-11-22T12:30:20.000Z")),
                (
                    "Some(Stopped(EndTurn))".into(),
                    at("2026-11-22T12:45:20.033Z")
                ),
            ]
        );
    }

    #[test]
    fn a_turn_the_model_went_on_with_after_stopping_ends_once() {
        let jsonl = [
            r#"{"type":"user","uuid":"u1","timestamp":"2026-12-01T00:00:01.000Z","message":{"role":"user","content":"go"}}"#,
            r#"{"type":"assistant","uuid":"a1","timestamp":"2026-12-01T00:00:02.000Z","message":{"id":"m1","role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"first"}]}}"#,
            r#"{"type":"assistant","uuid":"a2","timestamp":"2026-12-01T00:00:03.000Z","message":{"id":"m2","role":"assistant","stop_reason":"max_tokens","content":[{"type":"text","text":"then"}]}}"#,
        ]
        .join("\n");
        let history = read(&SessionId::new("s"), Path::new("/work"), &jsonl);
        assert_eq!(
            turns(&history),
            [
                ("began".into(), at("2026-12-01T00:00:01.000Z")),
                (
                    "Some(Stopped(MaxTokens))".into(),
                    at("2026-12-01T00:00:03.000Z")
                ),
            ]
        );
    }

    #[test]
    fn an_interrupted_turn_ends_cancelled_and_the_interruption_is_no_prompt() {
        let jsonl = [
            r#"{"type":"user","uuid":"u1","timestamp":"2026-12-12T02:55:20.000Z","message":{"role":"user","content":"go"}}"#,
            r#"{"type":"assistant","uuid":"a1","timestamp":"2026-12-12T02:55:24.854Z","message":{"id":"m1","role":"assistant","stop_reason":"tool_use","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"sleep 9"}}]}}"#,
            r#"{"type":"user","uuid":"u2","timestamp":"2026-12-12T02:55:26.432Z","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user]"}]}}"#,
            r#"{"type":"assistant","uuid":"a2","timestamp":"2026-12-12T02:55:48.350Z","message":{"id":"m2","role":"assistant","stop_reason":"stop_sequence","content":[{"type":"text","text":"No response requested."}]}}"#,
            r#"{"type":"user","uuid":"u3","timestamp":"2026-12-12T02:56:10.984Z","message":{"role":"user","content":"again"}}"#,
        ]
        .join("\n");
        let history = read(&SessionId::new("s"), Path::new("/work"), &jsonl);
        assert_eq!(
            turns(&history),
            [
                ("began".into(), at("2026-12-12T02:55:20.000Z")),
                (
                    "Some(Stopped(Cancelled))".into(),
                    at("2026-12-12T02:55:26.432Z")
                ),
                ("began".into(), at("2026-12-12T02:56:10.984Z")),
                ("None".into(), at("2026-12-12T02:56:10.984Z")),
            ]
        );
        assert_eq!(
            history.prompts,
            [PromptId("u1".into()), PromptId("u3".into())]
        );
    }

    #[test]
    fn a_prompt_taken_during_a_turn_begins_no_turn_of_its_own() {
        let jsonl = [
            r#"{"type":"user","uuid":"u1","timestamp":"2026-12-01T00:00:01.000Z","message":{"role":"user","content":"go"}}"#,
            r#"{"type":"assistant","uuid":"a1","timestamp":"2026-12-01T00:00:02.000Z","message":{"id":"m1","role":"assistant","stop_reason":"tool_use","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}}]}}"#,
            r#"{"type":"user","uuid":"u2","timestamp":"2026-12-01T00:00:03.000Z","message":{"role":"user","content":"and also this"}}"#,
            r#"{"type":"assistant","uuid":"a2","timestamp":"2026-12-01T00:00:04.000Z","message":{"id":"m2","role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"ok"}]}}"#,
        ]
        .join("\n");
        let history = read(&SessionId::new("s"), Path::new("/work"), &jsonl);
        assert_eq!(
            turns(&history),
            [
                ("began".into(), at("2026-12-01T00:00:01.000Z")),
                (
                    "Some(Stopped(EndTurn))".into(),
                    at("2026-12-01T00:00:04.000Z")
                ),
            ]
        );
    }

    #[test]
    fn without_a_configuration_directory_it_is_under_the_home_the_environment_gives() {
        if std::env::var_os(CONFIG_DIR_VAR).is_some() {
            // The inherited directory wins over any home; nothing to tell apart.
            return;
        }
        let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let env = crate::command::env([(home, "/home/work")]);
        assert_eq!(
            config_dir(&env),
            Some(PathBuf::from("/home/work").join(".claude"))
        );
    }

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

    /// Writes the transcript of `session` under the project of `dir`, last
    /// written `seconds` after the epoch.
    fn transcript(config: &Path, dir: &str, session: &str, seconds: u64, jsonl: &str) {
        let project = config.join("projects").join(dir);
        std::fs::create_dir_all(&project).unwrap();
        let path = project.join(format!("{session}.jsonl"));
        std::fs::write(&path, jsonl).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
            .unwrap();
    }

    const SAID: &str = r#"{"type":"user","cwd":"/work","message":{"role":"user","content":"hi"}}"#;

    fn ids(page: &SessionPage) -> Vec<&str> {
        page.sessions
            .iter()
            .map(|session| session.session_id.0.as_ref())
            .collect()
    }

    #[test]
    fn the_sessions_of_a_folder_are_listed_most_recent_first_with_their_titles() {
        let config = tempfile::tempdir().unwrap();
        let titled = format!("{SAID}\n{}", title_entry("old", "Release prep"));
        transcript(config.path(), "-work", "old", 1_000, &titled);
        transcript(config.path(), "-work", "new", 2_000, SAID);
        transcript(config.path(), "-elsewhere", "other", 3_000, SAID);
        let query = ListQuery {
            cwd: Some(PathBuf::from("/work")),
            cursor: None,
        };
        let page = list(config.path(), &query).unwrap();
        assert_eq!(ids(&page), ["new", "old"]);
        assert_eq!(page.sessions[0].title, None);
        assert_eq!(page.sessions[1].title.as_deref(), Some("Release prep"));
        assert_eq!(
            page.sessions[1].updated_at.as_deref(),
            Some("1970-01-01T00:16:40Z")
        );
        assert_eq!(page.sessions[1].cwd, Path::new("/work"));
        assert_eq!(page.next_cursor, None);
    }

    #[test]
    fn a_transcript_without_a_word_from_the_user_or_of_a_subagent_is_not_listed() {
        let config = tempfile::tempdir().unwrap();
        transcript(config.path(), "-work", "said", 1_000, SAID);
        transcript(
            config.path(),
            "-work",
            "silent",
            2_000,
            r#"{"type":"file-history-snapshot","snapshot":{}}"#,
        );
        transcript(
            config.path(),
            "-work/said/subagents",
            "agent-a1",
            3_000,
            SAID,
        );
        let query = ListQuery {
            cwd: Some(PathBuf::from("/work")),
            cursor: None,
        };
        assert_eq!(ids(&list(config.path(), &query).unwrap()), ["said"]);
    }

    #[test]
    fn a_long_listing_goes_on_from_where_its_page_ended() {
        let config = tempfile::tempdir().unwrap();
        let count = PAGE + 5;
        for n in 0..count {
            transcript(config.path(), "-work", &format!("s{n:03}"), n as u64, SAID);
        }
        let mut query = ListQuery {
            cwd: Some(PathBuf::from("/work")),
            cursor: None,
        };
        let first = list(config.path(), &query).unwrap();
        assert_eq!(first.sessions.len(), PAGE);
        assert_eq!(ids(&first)[0], format!("s{:03}", count - 1));
        query.cursor = first.next_cursor.clone();
        assert!(query.cursor.is_some());
        let second = list(config.path(), &query).unwrap();
        assert_eq!(ids(&second), ["s004", "s003", "s002", "s001", "s000"]);
        assert_eq!(second.next_cursor, None);
    }

    #[test]
    fn a_cursor_no_listing_gave_is_refused() {
        let config = tempfile::tempdir().unwrap();
        let query = ListQuery {
            cwd: None,
            cursor: Some("nonsense".into()),
        };
        assert!(list(config.path(), &query).is_err());
    }

    #[test]
    fn without_a_folder_every_session_is_listed_in_the_folder_it_was_started_in() {
        let config = tempfile::tempdir().unwrap();
        transcript(config.path(), "-work", "here", 1_000, SAID);
        let there = r#"{"type":"user","cwd":"/there","message":{"role":"user","content":"hi"}}"#;
        transcript(config.path(), "-there", "there", 2_000, there);
        let page = list(config.path(), &ListQuery::default()).unwrap();
        assert_eq!(ids(&page), ["there", "here"]);
        assert_eq!(page.sessions[0].cwd, Path::new("/there"));
        assert_eq!(page.sessions[1].cwd, Path::new("/work"));
    }

    #[test]
    fn without_a_projects_directory_nothing_is_listed() {
        let config = tempfile::tempdir().unwrap();
        let page = list(config.path(), &ListQuery::default()).unwrap();
        assert_eq!(page, SessionPage::default());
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
        assert_eq!(history.updates().count(), 1);
    }

    fn compactions(
        history: &History,
    ) -> Vec<(String, CompactionStatus, Option<Vec<ContentBlock>>)> {
        history
            .updates()
            .filter_map(|(_, update)| match update {
                SessionUpdate::CompactionUpdate(update) => Some((
                    update.compaction_id.0.to_string(),
                    update.status.clone(),
                    match &update.summary {
                        MaybeUndefined::Value(summary) => Some(summary.clone()),
                        _ => None,
                    },
                )),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_compaction_is_replayed_with_its_summary_and_the_summary_is_no_prompt() {
        let jsonl = [
            r#"{"type":"user","uuid":"u1","message":{"role":"user","content":"hello"}}"#,
            r#"{"type":"system","subtype":"compact_boundary","content":"Conversation compacted","uuid":"b1","compactMetadata":{"trigger":"auto","preTokens":180000}}"#,
            r#"{"type":"user","uuid":"u2","isCompactSummary":true,"isVisibleInTranscriptOnly":true,"message":{"role":"user","content":"This session is being continued"}}"#,
            r#"{"type":"user","uuid":"u3","message":{"role":"user","content":"go on"}}"#,
        ]
        .join("\n");
        let history = read(&SessionId::new("s"), Path::new("/work"), &jsonl);
        assert_eq!(
            history.prompts,
            [PromptId("u1".into()), PromptId("u3".into())]
        );
        assert_eq!(
            compactions(&history),
            [
                ("b1".to_string(), CompactionStatus::Completed, None),
                (
                    "b1".to_string(),
                    CompactionStatus::Completed,
                    Some(vec![ContentBlock::from(
                        "This session is being continued".to_string()
                    )])
                ),
            ]
        );
        assert!(
            !history.updates().any(|(_, update)| matches!(
                update,
                SessionUpdate::UserMessageChunk(chunk)
                    if chunk.message_id.as_ref().is_some_and(|id| id.0.as_ref() == "u2")
            )),
            "the summary is not the user's message"
        );
    }

    const BACKGROUND_AGENT: [&str; 3] = [
        r#"{"type":"user","uuid":"u1","message":{"role":"user","content":"Say hello in the background"}}"#,
        r#"{"type":"assistant","uuid":"e1","message":{"id":"m1","role":"assistant","content":[{"type":"tool_use","id":"a1","name":"Agent","input":{"description":"Say hello","prompt":"echo HELLO","subagent_type":"general-purpose","run_in_background":true}}]}}"#,
        r#"{"type":"user","uuid":"e2","message":{"role":"user","content":[{"tool_use_id":"a1","type":"tool_result","content":[{"type":"text","text":"Async agent launched successfully."}]}]},"toolUseResult":{"isAsync":true,"status":"async_launched","agentId":"t1"}}"#,
    ];

    fn notification(tool_use: &str, status: &str) -> String {
        let content = format!(
            "<task-notification>\n<task-id>t1</task-id>\n{tool_use}<status>{status}</status>\n<summary>Agent \"Say hello\" finished</summary>\n</task-notification>"
        );
        serde_json::json!({
            "type": "user", "uuid": "n1",
            "origin": { "kind": "task-notification", "producer": "session-task", "runId": "r1" },
            "message": { "role": "user", "content": content },
        })
        .to_string()
    }

    #[test]
    fn a_recorded_task_notification_tells_the_run_it_ended() {
        let entry: Value = serde_json::from_str(&notification(
            "<tool-use-id>a1</tool-use-id>\n",
            "completed",
        ))
        .unwrap();
        assert_eq!(
            task_notification(&entry).map(|frame| frame["run_id"].clone()),
            Some(serde_json::json!("r1"))
        );
    }

    #[test]
    fn a_user_prompt_that_reads_like_a_task_notification_stays_the_users_prompt() {
        let mut pasted: Value = serde_json::from_str(&notification(
            "<tool-use-id>a1</tool-use-id>\n",
            "completed",
        ))
        .unwrap();
        pasted.as_object_mut().unwrap().remove("origin");
        pasted["uuid"] = serde_json::json!("u2");
        let jsonl = [BACKGROUND_AGENT.join("\n"), pasted.to_string()].join("\n");
        let history = read(&SessionId::new("s"), Path::new("/work"), &jsonl);
        assert_eq!(
            history.prompts,
            [PromptId("u1".into()), PromptId("u2".into())]
        );
        assert_eq!(
            subagent_states(&history),
            [
                serde_json::json!({ "state": "running" }),
                serde_json::json!({ "state": "idle", "stopReason": "cancelled" }),
            ],
            "it ends no subagent"
        );
    }

    /// The state each subagent update tells, in order.
    fn subagent_states(history: &History) -> Vec<Value> {
        history
            .updates()
            .filter_map(|(_, update)| match update {
                SessionUpdate::SubagentUpdate(update) => {
                    Some(serde_json::to_value(update).unwrap()["state"].clone())
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_background_subagent_is_replayed_running_until_its_task_notification() {
        let jsonl = [
            BACKGROUND_AGENT.join("\n"),
            r#"{"type":"assistant","uuid":"e3","message":{"id":"m2","role":"assistant","content":[{"type":"text","text":"LAUNCHED"}]}}"#.into(),
            notification("<tool-use-id>a1</tool-use-id>\n", "completed"),
        ]
        .join("\n");
        let history = read(&SessionId::new("s"), Path::new("/work"), &jsonl);
        assert_eq!(
            subagent_states(&history),
            [
                serde_json::json!({ "state": "running" }),
                serde_json::json!({ "state": "idle", "stopReason": "end_turn" }),
            ]
        );
        assert!(
            matches!(
                history.updates().last(),
                Some((_, SessionUpdate::SubagentUpdate(_)))
            ),
            "it ends after the turn that launched it went on"
        );
        assert_eq!(
            history.prompts,
            [PromptId("u1".into())],
            "the notification is not the user's prompt"
        );
    }

    #[test]
    fn a_task_notification_without_its_tool_use_ends_the_subagent_its_task_names() {
        let jsonl = [BACKGROUND_AGENT.join("\n"), notification("", "stopped")].join("\n");
        let history = read(&SessionId::new("s"), Path::new("/work"), &jsonl);
        assert_eq!(
            subagent_states(&history),
            [
                serde_json::json!({ "state": "running" }),
                serde_json::json!({ "state": "idle", "stopReason": "cancelled" }),
            ]
        );
    }

    #[test]
    fn a_background_subagent_whose_end_the_transcript_never_recorded_is_cancelled_at_its_end() {
        let history = read(
            &SessionId::new("s"),
            Path::new("/work"),
            &BACKGROUND_AGENT.join("\n"),
        );
        assert_eq!(
            subagent_states(&history),
            [
                serde_json::json!({ "state": "running" }),
                serde_json::json!({ "state": "idle", "stopReason": "cancelled" }),
            ]
        );
    }

    #[test]
    fn a_summary_without_a_boundary_is_a_compaction_of_its_own() {
        let jsonl = r#"{"type":"user","uuid":"u2","isCompactSummary":true,"message":{"role":"user","content":[{"type":"text","text":"Summary"}]}}"#;
        let history = read(&SessionId::new("s"), Path::new("/work"), jsonl);
        assert!(history.prompts.is_empty());
        assert_eq!(
            compactions(&history),
            [(
                "u2".to_string(),
                CompactionStatus::Completed,
                Some(vec![ContentBlock::from("Summary".to_string())])
            )]
        );
        assert_eq!(history.updates().count(), 1);
    }

    #[cfg(feature = "v2")]
    #[test]
    fn a_replayed_prompt_says_when_it_was_taken() {
        let jsonl = r#"{"type":"user","uuid":"u1","timestamp":"2026-12-12T14:09:30.526Z","message":{"role":"user","content":"run it"}}"#;
        let history = read(&SessionId::new("s"), Path::new("/work"), jsonl);
        let taken: Vec<Value> = history
            .entries
            .iter()
            .filter_map(|entry| match entry {
                HistoryEntry::V2Update { update, .. } => serde_json::to_value(update).ok(),
                _ => None,
            })
            .collect();
        assert_eq!(
            taken,
            [serde_json::json!({
                "sessionUpdate": "user_message", "messageId": "u1",
                "_meta": { "acpAdapter": { "at": at("2026-12-12T14:09:30.526Z") } },
            })]
        );
    }
}
