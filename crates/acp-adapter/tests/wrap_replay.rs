//! Hand-written transcripts of an agent that speaks ACP, in the shapes
//! Gemini CLI writes, replayed through the translation and compared with
//! what the client is told and what the agent is sent. The `.expected.jsonl`
//! files are the golden record: run with `UPDATE_GOLDEN=1` to rewrite them,
//! then review the difference.

use std::path::{Path, PathBuf};

use acp_adapter::acp::v1::schema::{ContentBlock, PermissionOptionKind, SessionId};
use acp_adapter::adapter::{AgentCommand, AgentEvent, Answer, ClientSide, PromptId, Question};
use acp_adapter::wrap::translate::{Start, Step, Translation};
use serde_json::{Value, json};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/wrap")
        .join(name)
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

/// A client that reads and writes files for the agent but runs no terminal.
fn client() -> ClientSide {
    ClientSide::offered(true, true, false)
}

fn translation(load: Option<&str>) -> Translation {
    Translation::with_ids(
        Start {
            cwd: PathBuf::from("/work"),
            load: load.map(SessionId::new),
            client: client(),
            ..Start::default()
        },
        "m",
    )
}

/// Every line of a step: what the client is told, what is forwarded to it
/// and what the agent is sent.
fn lines(step: &Step, records: &mut Vec<Value>) {
    records.extend(step.events.iter().map(record));
    records.extend(step.calls.iter().map(
        |call| json!({ "call": { "id": call.id, "method": call.method, "params": call.params } }),
    ));
    records.extend(step.send.iter().map(|message| json!({ "send": message })));
}

/// Feeds the transcript `name` to `translation`. The user allows each
/// permission once, and the client reads every file as `contents`.
fn replay(translation: &mut Translation, name: &str, records: &mut Vec<Value>) {
    let transcript = std::fs::read_to_string(fixture(&format!("{name}.jsonl"))).unwrap();
    for line in transcript.lines() {
        let step = translation.message(&serde_json::from_str(line).unwrap());
        lines(&step, records);
        if let Some(opened) = &step.opened {
            let opened = opened.as_ref().expect("opened");
            records.push(json!({ "opened": opened.id.0 }));
            records.extend(
                opened
                    .history
                    .iter()
                    .map(|(session, update)| json!({ "history": session.0, "update": update })),
            );
        }
        for event in &step.events {
            if let AgentEvent::Asked {
                ask,
                question: Question::Permission { options, .. },
            } = event
            {
                let option = options
                    .iter()
                    .find(|option| option.kind == PermissionOptionKind::AllowOnce)
                    .expect("an allow-once option");
                let answered = translation.command(AgentCommand::Answer {
                    ask: ask.clone(),
                    answer: Answer::Selected {
                        option: option.option_id.0.to_string(),
                    },
                });
                lines(&answered, records);
            }
        }
        for call in &step.calls {
            let replied =
                translation.replied(call.id.clone(), Ok(json!({ "content": "contents" })));
            lines(&replied, records);
        }
    }
}

const INITIALIZED: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"protocolVersion":1,"agentInfo":{"name":"gemini-cli","title":"Gemini CLI","version":"0.47.0"},"agentCapabilities":{"loadSession":true,"promptCapabilities":{"image":true,"audio":true,"embeddedContext":true},"mcpCapabilities":{"http":true,"sse":true}}}}"#;

#[test]
fn a_turn_with_thoughts_a_plan_a_read_through_the_client_an_allowed_edit_and_usage() {
    let mut translation = translation(None);
    let mut records = Vec::new();
    lines(&translation.begin(), &mut records);
    lines(
        &translation.message(&serde_json::from_str(INITIALIZED).unwrap()),
        &mut records,
    );
    let opened =
        translation.message(&json!({ "jsonrpc": "2.0", "id": 1, "result": { "sessionId": "s1" } }));
    assert!(matches!(opened.opened, Some(Ok(_))));
    let prompted = translation.command(AgentCommand::Prompt {
        id: PromptId("p1".into()),
        prompt: vec![ContentBlock::from("Fix the failing test".to_string())],
        context: Vec::new(),
    });
    assert_eq!(
        prompted.send[0]["id"], 2,
        "the transcript answers the prompt as 2"
    );
    lines(&prompted, &mut records);
    replay(&mut translation, "turn", &mut records);
    compare("turn", records);
}

#[test]
fn a_loaded_session_s_history_with_its_messages_named() {
    let mut translation = translation(Some("s1"));
    let mut records = Vec::new();
    lines(&translation.begin(), &mut records);
    lines(
        &translation.message(&serde_json::from_str(INITIALIZED).unwrap()),
        &mut records,
    );
    replay(&mut translation, "load", &mut records);
    compare("load", records);
}
