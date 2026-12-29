//! Goose's ACP replayed through the translation and compared with what the
//! client is told and what Goose is sent. `unconfigured.jsonl` was recorded
//! from Goose 1.60 with no provider configured; `turn.jsonl` is hand-written
//! in the shapes Goose 1.60 writes, as a turn needs a provider. The
//! `.expected.jsonl` files are the golden record: run with `UPDATE_GOLDEN=1`
//! to rewrite them, then review the difference.

use std::path::{Path, PathBuf};

use acp_adapter::acp::v1::schema::{ContentBlock, PermissionOptionKind};
use acp_adapter::adapter::{AgentCommand, AgentEvent, Answer, ClientSide, PromptId, Question};
use acp_adapter::goose::auth;
use acp_adapter::wrap::translate::{Start, Step, Translation};
use serde_json::{Value, json};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/goose")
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

fn translation() -> Translation {
    Translation::with_ids(
        Start {
            cwd: PathBuf::from("/work"),
            client: ClientSide::offered(true, true, false),
            ..Start::default()
        },
        "m",
    )
}

/// Every line of a step: what the client is told and what Goose is sent.
/// A session Goose refuses is refused to the client as the backend refuses
/// it.
fn lines(step: Step, records: &mut Vec<Value>) {
    records.extend(step.events.iter().map(record));
    records.extend(step.send.iter().map(|message| json!({ "send": message })));
    match step.opened {
        Some(Ok(opened)) => records.push(json!({ "opened": opened.id.0 })),
        Some(Err(error)) => records.push(json!({ "refused": auth::refusal(error) })),
        None => {}
    }
}

#[test]
fn a_goose_without_a_provider_is_refused_as_needing_its_configuration() {
    let mut translation = translation();
    let mut records = Vec::new();
    lines(translation.begin(), &mut records);
    for message in transcript("unconfigured") {
        lines(translation.message(&message), &mut records);
    }
    compare("unconfigured", records);
}

#[test]
fn a_turn_with_goose_s_own_message_ids_a_title_an_allowed_shell_command_and_usage() {
    let mut translation = translation();
    let mut records = Vec::new();
    lines(translation.begin(), &mut records);
    let initialized = transcript("unconfigured").remove(0);
    lines(translation.message(&initialized), &mut records);
    lines(
        translation.message(
            &json!({ "jsonrpc": "2.0", "id": 1, "result": { "sessionId": "20261206_1" } }),
        ),
        &mut records,
    );
    let prompted = translation.command(AgentCommand::Prompt {
        id: PromptId("p1".into()),
        prompt: vec![ContentBlock::from("Fix the failing test".to_string())],
        context: Vec::new(),
    });
    assert_eq!(
        prompted.send[0]["id"], 2,
        "the transcript answers the prompt as 2"
    );
    lines(prompted, &mut records);
    for message in transcript("turn") {
        let step = translation.message(&message);
        let asked: Vec<_> = step
            .events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::Asked {
                    ask,
                    question: Question::Permission { options, .. },
                } => Some((ask.clone(), options.clone())),
                _ => None,
            })
            .collect();
        lines(step, &mut records);
        for (ask, options) in asked {
            let option = options
                .iter()
                .find(|option| option.kind == PermissionOptionKind::AllowOnce)
                .expect("an allow-once option");
            let answered = translation.command(AgentCommand::Answer {
                ask,
                answer: Answer::Selected {
                    option: option.option_id.0.to_string(),
                },
            });
            lines(answered, &mut records);
        }
    }
    compare("turn", records);
}
