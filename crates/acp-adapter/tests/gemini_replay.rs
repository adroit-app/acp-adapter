//! Gemini CLI's ACP, replayed through the translation the adapter runs it
//! with, and compared with what the client is told and what Gemini CLI is
//! sent.
//!
//! - `open.jsonl` is recorded from Gemini CLI 0.47.0, run in a throwaway
//!   home with no sign-in: its `initialize` answer, its refusal of
//!   `session/new` without an API key, its answer to `authenticate` with one
//!   in `_meta` (a made-up key), and the session it then opened.
//! - `turn.jsonl` is hand-written in the shapes Gemini CLI 0.47.0's ACP code
//!   writes, as a turn needs a model to answer.
//!
//! The `.expected.jsonl` files are the golden record: run with
//! `UPDATE_GOLDEN=1` to rewrite them, then review the difference.

use std::path::{Path, PathBuf};

use acp_adapter::acp::v1::schema::{ContentBlock, PermissionOptionKind};
use acp_adapter::adapter::{AgentCommand, AgentEvent, Answer, ClientSide, PromptId, Question};
use acp_adapter::wrap::translate::{Start, Step, Translation, describe};
use serde_json::{Value, json};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/gemini")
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

/// Every line of a step: what the client is told, what is forwarded to it
/// and what Gemini CLI is sent.
fn lines(step: &Step, records: &mut Vec<Value>) {
    records.extend(step.events.iter().map(record));
    records.extend(step.calls.iter().map(
        |call| json!({ "call": { "id": call.id, "method": call.method, "params": call.params } }),
    ));
    records.extend(step.send.iter().map(|message| json!({ "send": message })));
    if let Some(opened) = &step.opened {
        match opened {
            Ok(opened) => records.push(json!({ "opened": opened.id.0 })),
            Err(error) => records.push(json!({ "refused": error })),
        }
    }
}

/// Feeds `messages` to `translation`. The user allows each permission once;
/// the client reads every file as `contents` and writes every file.
fn replay(translation: &mut Translation, messages: &[Value], records: &mut Vec<Value>) {
    for message in messages {
        let step = translation.message(message);
        lines(&step, records);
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
            let answer = match call.method.as_str() {
                "fs/read_text_file" => json!({ "content": "contents" }),
                _ => json!({}),
            };
            lines(&translation.replied(call.id.clone(), Ok(answer)), records);
        }
    }
}

/// A translation that signs in again as the client did when it signed in
/// through the adapter, for a client that reads and writes files but runs
/// no terminal.
fn translation() -> Translation {
    Translation::with_ids(
        Start {
            cwd: PathBuf::from("/work"),
            client: ClientSide::offered(true, true, false),
            sign_in: Some(json!({
                "methodId": "gemini-api-key",
                "_meta": { "api-key": "not-a-real-key" },
            })),
            ..Start::default()
        },
        "m",
    )
}

#[test]
fn gemini_is_described_from_its_initialize_answer_with_its_own_sign_in_methods() {
    let open = transcript("open");
    let info = describe(&open[0]["result"], Vec::new()).expect("described");
    assert_eq!(info.title.as_deref(), Some("Gemini CLI (acp-adapter)"));
    assert!(info.load_session && info.image && info.embedded_context);
    assert!(!info.list_sessions && !info.logout && !info.set_title);
    let methods: Vec<&str> = info
        .auth_methods
        .iter()
        .map(|method| method.id().0.as_ref())
        .collect();
    assert_eq!(
        methods,
        ["oauth-personal", "gemini-api-key", "vertex-ai", "gateway"]
    );
}

#[test]
fn a_session_gemini_refuses_without_its_key_opens_after_the_client_s_sign_in_is_sent_again() {
    let mut translation = translation();
    let mut records = Vec::new();
    lines(&translation.begin(), &mut records);
    replay(&mut translation, &transcript("open"), &mut records);
    compare("open", records);
}

#[test]
fn a_turn_with_a_thought_a_read_and_an_allowed_edit_through_the_client() {
    let mut translation = translation();
    translation.begin();
    replay(&mut translation, &transcript("open"), &mut Vec::new());
    let mut records = Vec::new();
    let prompted = translation.command(AgentCommand::Prompt {
        id: PromptId("p1".into()),
        prompt: vec![ContentBlock::from("Fix the failing test".to_string())],
        context: Vec::new(),
    });
    assert_eq!(
        prompted.send[0]["id"], 4,
        "the transcript answers the prompt as 4"
    );
    lines(&prompted, &mut records);
    replay(&mut translation, &transcript("turn"), &mut records);
    compare("turn", records);
}
