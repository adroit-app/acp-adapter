//! Qwen Code's ACP, replayed through the translation for agents that speak
//! ACP and compared with what the client is told and what Qwen Code is sent.
//!
//! - `signed-out.jsonl` is recorded: Qwen Code 0.28.7's answers to
//!   `initialize` and `session/new`, not signed in.
//! - `turn.jsonl` is written by hand in the shapes Qwen Code 0.28.7 writes,
//!   as a turn needs a sign-in to record.
//!
//! The `.expected.jsonl` files are the golden record: run with
//! `UPDATE_GOLDEN=1` to rewrite them, then review the difference.

use std::path::{Path, PathBuf};

use acp_adapter::acp::v1::schema::{
    AuthMethod, AuthMethodTerminal, ContentBlock, PermissionOptionKind,
};
use acp_adapter::adapter::{AgentCommand, AgentEvent, Answer, ClientSide, PromptId, Question};
use acp_adapter::wrap::translate::{self, Start, Step, Translation};
use serde_json::{Value, json};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/qwen")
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
            // A client that reads and writes files for the agent but runs no
            // terminal.
            client: ClientSide::offered(true, true, false),
            ..Start::default()
        },
        "m",
    )
}

/// Every line of a step: what the client is told, what is forwarded to it,
/// what the agent is sent and how the session opened.
fn lines(step: &Step, records: &mut Vec<Value>) {
    records.extend(step.events.iter().map(record));
    records.extend(step.calls.iter().map(
        |call| json!({ "call": { "id": call.id, "method": call.method, "params": call.params } }),
    ));
    records.extend(step.send.iter().map(|message| json!({ "send": message })));
    match &step.opened {
        Some(Ok(opened)) => records.push(json!({ "opened": opened.id.0 })),
        Some(Err(error)) => records.push(json!({ "refused": error })),
        None => {}
    }
}

#[test]
fn signed_out_qwen_code_is_described_from_what_it_advertises_and_refuses_the_session() {
    let recorded = transcript("signed-out");
    let mut translation = translation();
    let mut records = Vec::new();
    lines(&translation.begin(), &mut records);
    for message in &recorded {
        lines(&translation.message(message), &mut records);
    }
    compare("signed-out", records);

    let initialized = &recorded[0]["result"];
    let info = translate::describe(initialized, translate::carried_logins(initialized, &[]))
        .expect("described");
    assert_eq!(info.title.as_deref(), Some("Qwen Code (acp-adapter)"));
    assert!(info.load_session && info.image && info.embedded_context && info.list_sessions);
    assert!(!info.logout && !info.set_title);
    assert_eq!(
        info.auth_methods,
        [AuthMethod::Terminal(
            AuthMethodTerminal::new("openai", "Use OpenAI API key")
                .description(
                    "Requires setting the `OPENAI_API_KEY` environment variable".to_string()
                )
                .args(vec!["--login=openai".to_string()])
        )],
        "its one method is carried as the adapter's terminal login, and not run as its own"
    );
}

#[test]
fn a_turn_with_thoughts_a_read_through_the_client_an_allowed_edit_a_title_and_usage() {
    let recorded = transcript("signed-out");
    let mut translation = translation();
    let mut records = Vec::new();
    lines(&translation.begin(), &mut records);
    lines(&translation.message(&recorded[0]), &mut records);
    let opened =
        translation.message(&json!({ "jsonrpc": "2.0", "id": 1, "result": { "sessionId": "q1" } }));
    lines(&opened, &mut records);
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
    for message in transcript("turn") {
        let step = translation.message(&message);
        lines(&step, &mut records);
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
                lines(&answered, &mut records);
            }
        }
        for call in &step.calls {
            let replied = translation.replied(
                call.id.clone(),
                Ok(json!({ "content": "fn last(v: &[u8]) -> usize {\n    v.len()\n}\n" })),
            );
            lines(&replied, &mut records);
        }
    }
    compare("turn", records);
}
