//! Sessions recorded from OpenCode 2.4.1 (`opencode acp`), replayed through
//! the translation for agents that speak ACP and compared with what the
//! client is told and what OpenCode is sent. The recorder wrote each message
//! with its keys sorted, and the requests acp-adapter made outside a session
//! are left out. The `.expected.jsonl` files are the golden record: run with
//! `UPDATE_GOLDEN=1` to rewrite them, then review the difference.

use std::path::{Path, PathBuf};

use acp_adapter::acp::v1::schema::{ContentBlock, SessionId};
use acp_adapter::adapter::{AgentCommand, AgentEvent, ChangeId, ClientSide, PromptId};
use acp_adapter::wrap::translate::{Start, Step, Translation, describe};
use serde_json::{Value, json};

/// The session the recordings continue.
const SESSION: &str = "ses_db580d628ffeAPi1MTfJCXN6XZ";

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/opencode")
        .join(name)
}

fn transcript(name: &str) -> Vec<Value> {
    std::fs::read_to_string(fixture(&format!("{name}.jsonl")))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// An event as a line of the golden record.
fn record(event: &AgentEvent) -> Value {
    match event {
        AgentEvent::Taken { id } => json!({ "taken": id.0 }),
        AgentEvent::Recalled { id, recalled } => json!({ "recalled": id.0, "given": recalled }),
        AgentEvent::Update { session, update } => {
            json!({ "session": session.0, "update": update })
        }
        AgentEvent::TurnEnded { stop } => json!({ "turnEnded": stop }),
        AgentEvent::TurnFailed { error } => json!({ "turnFailed": error }),
        AgentEvent::SignInRequired { error } => json!({ "signInRequired": error }),
        AgentEvent::Asked { ask, question } => {
            json!({ "asked": ask.0, "session": question.session().0 })
        }
        AgentEvent::Withdrawn { ask } => json!({ "withdrawn": ask.0 }),
        AgentEvent::Exited => json!({ "exited": true }),
        AgentEvent::Titled { title, by_user } => json!({ "titled": title, "byUser": by_user }),
        AgentEvent::ConfigOptions { options, change } => {
            json!({ "configOptions": options, "change": change.map(|change| change.0) })
        }
        AgentEvent::ConfigRefused { change, error } => {
            json!({ "configRefused": error, "change": change.0 })
        }
        #[cfg(feature = "v2")]
        AgentEvent::ConfigurationReady { ready } => json!({"configurationReady":ready}),
        #[cfg(feature = "v2")]
        AgentEvent::Background { work } => json!({"background": work}),
        #[cfg(feature = "v2")]
        AgentEvent::V2Update { session, update } => {
            json!({ "session": session.0, "v2Update": update })
        }
        #[cfg(feature = "turn-usage")]
        AgentEvent::TurnUsage { usage } => json!({ "turnUsage": usage }),
        #[cfg(feature = "prompt-suggestions")]
        AgentEvent::Suggested { prompt } => json!({ "suggested": prompt }),
        AgentEvent::Doing(doing) => json!({ "doing": doing }),
        AgentEvent::UsageLimits(usage) => json!({ "usageLimits": usage }),
        AgentEvent::ContextRead { result, .. } => json!({ "context": result }),
        AgentEvent::McpAnswered { result, .. } => json!({ "mcp": format!("{result:?}") }),
    }
}

fn compare(name: &str, records: Vec<Value>) {
    let actual: String = records.iter().map(|record| format!("{record}\n")).collect();
    let path = fixture(&format!("{name}.expected.jsonl"));
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, &actual).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("{} is missing; run with UPDATE_GOLDEN=1", path.display()));
    pretty_assertions::assert_eq!(expected, actual, "{name} differs from its golden record");
}

fn translation(load: Option<&str>, replay: bool) -> Translation {
    Translation::with_ids(
        Start {
            cwd: PathBuf::from("/work"),
            load: load.map(SessionId::new),
            replay,
            client: ClientSide::offered(false, false, false),
            ..Start::default()
        },
        "m",
    )
}

/// Every line of a step: what the client is told, what the session opened
/// with and what OpenCode is sent.
fn lines(step: &Step, records: &mut Vec<Value>) {
    records.extend(step.events.iter().map(record));
    if let Some(opened) = &step.opened {
        let opened = opened.as_ref().expect("opened");
        records.push(json!({ "opened": opened.id.0, "configOptions": opened.config_options }));
        records.extend(
            opened
                .history
                .iter()
                .map(|(session, update)| json!({ "history": session.0, "update": update })),
        );
    }
    records.extend(step.send.iter().map(|message| json!({ "send": message })));
}

#[test]
fn opencode_is_described_from_what_it_advertises() {
    let initialized = &transcript("session")[0]["result"];
    let info = describe(initialized, Vec::new()).expect("described");
    assert_eq!(info.title.as_deref(), Some("OpenCode (acp-adapter)"));
    assert!(info.load_session && info.list_sessions && info.image && info.embedded_context);
    assert!(!info.logout && !info.set_title);
    let own: Vec<_> = info
        .auth_methods
        .iter()
        .map(|method| method.id().0.to_string())
        .collect();
    assert_eq!(
        own,
        ["opencode-login"],
        "the backend for OpenCode leaves it out"
    );
}

#[test]
fn a_new_session_switched_to_plan_and_back_then_a_turn_then_closed() {
    let mut translation = translation(None, false);
    let mut records = Vec::new();
    lines(&translation.begin(), &mut records);
    for message in transcript("session") {
        let step = translation.message(&message);
        lines(&step, &mut records);
        if step.opened.is_some() {
            for (token, mode) in [(1, "plan"), (2, "build")] {
                let set = translation.command(AgentCommand::SetConfigOption {
                    change: ChangeId(token),
                    config: "mode".into(),
                    value: mode.into(),
                });
                lines(&set, &mut records);
            }
            let prompted = translation.command(AgentCommand::Prompt {
                id: PromptId("p1".into()),
                prompt: vec![ContentBlock::from(
                    "Reply with the single word: pong".to_string(),
                )],
                context: Vec::new(),
            });
            lines(&prompted, &mut records);
        }
        if step
            .events
            .iter()
            .any(|event| matches!(event, AgentEvent::TurnEnded { .. }))
        {
            lines(&translation.close(), &mut records);
        }
    }
    assert!(!translation.closing(), "OpenCode answered the close");
    compare("session", records);
}

#[test]
fn a_session_resumed_without_its_history_replays_nothing_and_closes() {
    let mut translation = translation(Some(SESSION), false);
    let mut records = Vec::new();
    lines(&translation.begin(), &mut records);
    for message in transcript("resume") {
        let step = translation.message(&message);
        lines(&step, &mut records);
        if step.opened.is_some() {
            lines(&translation.close(), &mut records);
        }
    }
    assert!(!translation.closing(), "OpenCode answered the close");
    compare("resume", records);
}

#[test]
fn a_session_loaded_with_its_history_replays_it() {
    let mut translation = translation(Some(SESSION), true);
    let mut records = Vec::new();
    lines(&translation.begin(), &mut records);
    for message in transcript("load") {
        lines(&translation.message(&message), &mut records);
    }
    compare("load", records);
}
