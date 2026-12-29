//! Hand-written app-server transcripts, in the shapes of the schema Codex
//! generates, replayed through the translation and compared with what the
//! client is to be told. The `.expected.jsonl` files are the golden record:
//! run with `UPDATE_GOLDEN=1` to rewrite them, then review the difference.

use std::path::{Path, PathBuf};

use acp_adapter::acp::v1::schema::ContentBlock;
use acp_adapter::adapter::{AgentCommand, AgentEvent, Delivery, HistoryEntry, PromptId};
use acp_adapter::codex::translate::{Codex, Start};
use serde_json::{Value, json};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/codex")
        .join(name)
}

/// Whether `record` is told with the v2 feature and without it: what only v2
/// carries is left out of the golden records, which hold either way.
fn told_either_way(record: &Value) -> bool {
    record.get("v2Update").is_none() && record.get("turnUsage").is_none()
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
        AgentEvent::Asked { ask, .. } => json!({ "asked": ask.0 }),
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

/// A translation whose thread `thr-1` is open, with the prompt `p1` sent.
fn prompted() -> Codex {
    let mut codex = Codex::with_clock(
        Start {
            cwd: PathBuf::from("/work"),
            ..Start::default()
        },
        || 1_796_489_600_000,
    );
    codex.begin();
    codex.message(&json!({ "id": 1, "result": {} }));
    let opened = codex.message(&json!({ "id": 2, "result": { "thread": { "id": "thr-1" } } }));
    assert!(matches!(opened.opened, Some(Ok(_))));
    codex.message(&json!({ "id": 3, "result": { "data": [] } }));
    let step = codex.command(AgentCommand::Prompt {
        id: PromptId("p1".into()),
        prompt: vec![ContentBlock::from("Fix the failing test".to_string())],
        context: Vec::new(),
    });
    assert_eq!(
        step.send[0]["id"], 5,
        "the transcripts answer turn/start as 5"
    );
    codex
}

/// Feeds the transcript `name` to a prompted translation.
fn replay(name: &str) -> Vec<Value> {
    let mut codex = prompted();
    let transcript = std::fs::read_to_string(fixture(&format!("{name}.jsonl"))).unwrap();
    transcript
        .lines()
        .flat_map(|line| codex.message(&serde_json::from_str(line).unwrap()).events)
        .map(|event| record(&event))
        .filter(told_either_way)
        .collect()
}

#[test]
fn a_turn_with_reasoning_a_plan_a_search_an_edit_a_failed_command_and_mcp_and_web_calls() {
    compare("turn", replay("turn"));
}

#[test]
fn a_subagent_s_work_goes_to_its_child_session_and_an_overloaded_turn_fails() {
    compare("subagent", replay("subagent"));
}

#[test]
fn every_turn_started_in_a_transcript_is_taken_once_and_ends_once() {
    for name in ["turn", "subagent"] {
        let records = replay(name);
        let ends = records
            .iter()
            .filter(|record| {
                record.get("turnEnded").is_some() || record.get("turnFailed").is_some()
            })
            .count();
        assert_eq!(ends, 1, "{name}");
        let taken = records
            .iter()
            .filter(|record| record.get("taken").is_some())
            .count();
        assert_eq!(taken, 1, "{name}");
    }
}

#[test]
fn a_prompt_delivered_while_the_turn_runs_is_steered_into_it() {
    let mut codex = prompted();
    let transcript = std::fs::read_to_string(fixture("steered.jsonl")).unwrap();
    let mut records = Vec::new();
    let mut handed = false;
    for line in transcript.lines() {
        let message: Value = serde_json::from_str(line).unwrap();
        let step = codex.message(&message);
        let started = step.events.iter().any(|event| {
            *event
                == AgentEvent::Taken {
                    id: PromptId("p1".into()),
                }
        });
        records.extend(step.events.iter().map(record).filter(told_either_way));
        if started && !handed {
            handed = true;
            let step = codex.command(AgentCommand::Deliver {
                delivery: Delivery::Next,
                id: PromptId("p2".into()),
                prompt: vec![ContentBlock::from(
                    "Reply with the single word BANANA.".to_string(),
                )],
                context: Vec::new(),
            });
            assert_eq!(step.send[0]["method"], "turn/steer");
            assert_eq!(
                step.send[0]["id"], 6,
                "the transcript answers the steer as 6"
            );
            assert_eq!(step.send[0]["params"]["expectedTurnId"], "turn-1");
        }
    }
    assert!(handed, "the turn never took prompts in");
    let at = |wanted: &Value| records.iter().position(|record| record == wanted);
    let p1 = at(&json!({ "taken": "p1" })).expect("p1 taken");
    let p2 = at(&json!({ "taken": "p2" })).expect("p2 taken");
    let ended = records
        .iter()
        .position(|record| record.get("turnEnded").is_some())
        .expect("the turn ended");
    assert!(p1 < p2 && p2 < ended, "{records:#?}");
    let ends = records
        .iter()
        .filter(|record| record.get("turnEnded").is_some())
        .count();
    assert_eq!(ends, 1);
}

#[test]
fn every_tool_call_ends_with_the_time_it_started_and_ended() {
    for name in ["turn", "subagent"] {
        for record in replay(name) {
            let update = &record["update"];
            if update["sessionUpdate"] == "tool_call_update"
                && matches!(update["status"].as_str(), Some("completed" | "failed"))
            {
                let times = &update["_meta"]["acpAdapter"];
                assert!(times["startedAt"].is_u64(), "{name}: {update}");
                assert!(times["endedAt"].is_u64(), "{name}: {update}");
            }
        }
    }
}

#[test]
fn a_thread_s_history_replays_its_items_page_by_page_with_the_prompts_it_was_sent() {
    let mut codex = Codex::new(Start {
        cwd: PathBuf::from("/work"),
        thread: Some("thr-1".into()),
        replay: true,
        ..Start::default()
    });
    codex.begin();
    codex.message(&json!({ "id": 1, "result": {} }));
    let resumed = codex.message(&json!({ "id": 2, "result": { "thread": { "id": "thr-1" } } }));
    assert_eq!(resumed.send[0]["method"], "thread/items/list");
    assert_eq!(resumed.send[0]["params"]["sortDirection"], "asc");
    let pages = std::fs::read_to_string(fixture("history.jsonl")).unwrap();
    let mut opened = None;
    for line in pages.lines() {
        let step = codex.message(&serde_json::from_str(line).unwrap());
        if let Some(cursor) = step
            .send
            .first()
            .and_then(|sent| sent["params"]["cursor"].as_str())
        {
            assert_eq!(cursor, "page-2");
        }
        opened = opened.or(step.opened);
    }
    let thread = opened.expect("opened").expect("the thread");
    let mut records: Vec<Value> = thread
        .history
        .iter()
        // What only v2 carries is left out, so the record is the same with
        // the feature or without it.
        .flat_map(|entry| match entry {
            HistoryEntry::Update { session, update } => {
                Some(json!({ "session": session.0, "update": update }))
            }
            #[cfg(feature = "v2")]
            HistoryEntry::V2Update { .. } => None,
            HistoryEntry::TurnBegan { at } => Some(json!({ "turn": "began", "at": at })),
            HistoryEntry::TurnEnded { ending, at } => Some(json!({
                "turn": "ended",
                "ending": ending.as_ref().map(|ending| format!("{ending:?}")),
                "at": at,
            })),
        })
        .collect();
    records.push(
        json!({ "prompts": thread.prompts.iter().map(|id| id.0.clone()).collect::<Vec<_>>() }),
    );
    compare("history", records);
}
