//! Recorded Claude Code output replayed through the translation, compared
//! with what the client is to be told. The `.expected.jsonl` files are the
//! golden record: run with `UPDATE_GOLDEN=1` to rewrite them, then review the
//! difference.

use std::path::{Path, PathBuf};

use acp_adapter::acp::v1::schema::{ContentBlock, SessionId, SessionUpdate};
use acp_adapter::adapter::{AgentCommand, AgentEvent, Delivery, HistoryEntry, PromptId};
use acp_adapter::claude::transcript;
use acp_adapter::claude::translate::Claude;
use serde_json::{Value, json};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/claude")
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
    // The replays run in `/work`, and a relative path is joined to it with
    // the host's separator; the record keeps the one it was written with, so
    // it reads the same on every OS.
    let joined = json!(Path::new("/work").join("").to_string_lossy()).to_string();
    let actual = actual.replace(joined.trim_matches('"'), "/work/");
    let path = fixture(&format!("{name}.expected.jsonl"));
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, &actual).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("{} is missing; run with UPDATE_GOLDEN=1", path.display()));
    pretty_assertions::assert_eq!(expected, actual, "{name} differs from its golden record");
}

/// Sends the prompt `p1`, then feeds the recorded output of `name`.
fn replay(name: &str) -> Vec<Value> {
    let mut claude = Claude::with_clock(
        SessionId::new("s1"),
        PathBuf::from("/work"),
        // What Claude Code does not stamp is stamped with a time of its own.
        || 1_796_489_700_000,
    );
    claude.command(AgentCommand::Prompt {
        id: PromptId("p1".into()),
        prompt: vec![ContentBlock::from("Fix the failing test".to_string())],
        context: Vec::new(),
    });
    let output = std::fs::read_to_string(fixture(&format!("{name}.jsonl"))).unwrap();
    output
        .lines()
        .flat_map(|line| claude.message(&serde_json::from_str(line).unwrap()))
        .map(|event| record(&event))
        .filter(told_either_way)
        .collect()
}

/// Sends the prompt `p1`, feeds the recorded output of `name`, and delivers
/// `p2` as `delivery` while the turn's first tool runs, as the recording
/// delivered it. Gives where `p1` and `p2` were taken, where turns ended,
/// and the translation.
fn delivered(name: &str, delivery: Delivery) -> (usize, usize, Vec<usize>, Claude) {
    let mut claude = Claude::new(SessionId::new("s1"), PathBuf::from("/work"));
    claude.command(AgentCommand::Prompt {
        id: PromptId("p1".into()),
        prompt: vec![ContentBlock::from("Run two commands".to_string())],
        context: Vec::new(),
    });
    let output = std::fs::read_to_string(fixture(&format!("{name}.jsonl"))).unwrap();
    let mut events = Vec::new();
    let mut written = false;
    for line in output.lines() {
        for event in claude.message(&serde_json::from_str(line).unwrap()) {
            let tool = matches!(
                &event,
                AgentEvent::Update {
                    update: SessionUpdate::ToolCall(_),
                    ..
                }
            );
            if tool && !written {
                written = true;
                claude.command(AgentCommand::Deliver {
                    delivery,
                    id: PromptId("p2".into()),
                    prompt: vec![ContentBlock::from("Also say BANANA".to_string())],
                    context: Vec::new(),
                });
            }
            events.push(event);
        }
    }
    let taken = |id: &str| {
        events
            .iter()
            .position(|event| {
                *event
                    == AgentEvent::Taken {
                        id: PromptId(id.into()),
                    }
            })
            .unwrap_or_else(|| panic!("{id} is taken"))
    };
    let ends = events
        .iter()
        .enumerate()
        .filter(|(_, event)| matches!(event, AgentEvent::TurnEnded { .. }))
        .map(|(at, _)| at)
        .collect();
    (taken("p1"), taken("p2"), ends, claude)
}

#[test]
fn a_next_prompt_written_while_a_tool_runs_is_taken_into_the_turn() {
    for name in ["taken-mid-turn", "delivered-next"] {
        let (first, second, ends, claude) = delivered(name, Delivery::Next);
        assert_eq!(ends.len(), 1, "{name}: one turn holds both prompts");
        assert!(first < second, "{name}");
        assert!(second < ends[0], "{name}: taken before the turn ends");
        assert!(!claude.between_turns_untaken(), "{name}");
    }
}

#[test]
fn a_now_prompt_written_while_a_tool_runs_ends_the_turn_and_starts_its_own() {
    let (first, second, ends, claude) = delivered("delivered-now", Delivery::Now);
    assert_eq!(ends.len(), 2, "the turn ends, and the prompt's own follows");
    assert!(first < ends[0]);
    assert!(ends[0] < second, "taken once the first turn ended");
    assert!(second < ends[1]);
    assert!(!claude.between_turns_untaken());
}

#[test]
fn a_turn_with_thinking_a_plan_a_failed_command_and_an_edit() {
    compare("turn", replay("turn"));
}

#[test]
fn a_subagent_s_work_goes_to_its_child_session_and_an_overloaded_turn_fails() {
    compare("subagent", replay("subagent"));
}

#[test]
fn a_background_subagent_runs_past_its_turn_until_its_task_ends() {
    // The background work the v2 front reports is told only with that
    // feature on, so it is left out to keep one golden record for both.
    let records: Vec<Value> = replay("background-subagent")
        .into_iter()
        .filter(|record| record.get("background").is_none())
        .collect();
    let states: Vec<(usize, &Value)> = records
        .iter()
        .enumerate()
        .filter(|(_, record)| {
            record["update"]["sessionUpdate"] == "subagent_update"
                && record["update"].get("state").is_some()
        })
        .map(|(at, record)| (at, &record["update"]["state"]))
        .collect();
    let [(_, running), (ended_at, idle)] = &states[..] else {
        panic!("the subagent starts and ends once: {states:?}")
    };
    assert_eq!(**running, json!({ "state": "running" }));
    assert_eq!(**idle, json!({ "state": "idle", "stopReason": "end_turn" }));
    let first_turn_end = records
        .iter()
        .position(|record| record.get("turnEnded").is_some())
        .expect("the turn that launched it ends");
    assert!(
        first_turn_end < *ended_at,
        "it ends after the turn that launched it"
    );
    compare("background-subagent", records);
}

#[test]
fn a_transcript_replays_the_conversation_the_user_had_and_its_compactions() {
    let jsonl = std::fs::read_to_string(fixture("transcript.jsonl")).unwrap();
    let history = transcript::read(&SessionId::new("s1"), Path::new("/work"), &jsonl);
    compare("transcript", transcript_records(&history));
}

#[test]
fn a_transcript_replays_each_turn_where_it_began_and_ended() {
    let jsonl = std::fs::read_to_string(fixture("transcript-turns.jsonl")).unwrap();
    let history = transcript::read(&SessionId::new("s1"), Path::new("/tmp"), &jsonl);
    compare("transcript-turns", transcript_records(&history));
}

/// A transcript's history as records: its entries, then the prompts' ids.
fn transcript_records(history: &transcript::History) -> Vec<Value> {
    let mut records: Vec<Value> = history
        .entries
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
        json!({ "prompts": history.prompts.iter().map(|id| id.0.clone()).collect::<Vec<_>>() }),
    );
    records
}

#[test]
fn every_turn_started_in_a_recording_ends_once() {
    for name in ["turn", "subagent"] {
        let ends = replay(name)
            .iter()
            .filter(|record| {
                record.get("turnEnded").is_some() || record.get("turnFailed").is_some()
            })
            .count();
        assert_eq!(ends, 1, "{name}");
        let taken = replay(name)
            .iter()
            .filter(|record| record.get("taken").is_some())
            .count();
        assert_eq!(taken, 1, "{name}: the prompt is taken once");
    }
}

#[test]
fn a_background_shell_runs_past_its_turn_until_its_task_ends() {
    let records: Vec<Value> = replay("background-shell")
        .into_iter()
        .filter(|record| record.get("background").is_none())
        .collect();
    compare("background-shell", records);
}

#[cfg(feature = "v2")]
#[test]
fn a_background_shell_shows_as_a_terminal_that_exits_with_its_task() {
    use base64::Engine as _;
    let mut claude = Claude::new(SessionId::new("s1"), PathBuf::from("/work"));
    claude.command(AgentCommand::Prompt {
        id: PromptId("p1".into()),
        prompt: vec![ContentBlock::from("Run it in the background".to_string())],
        context: Vec::new(),
    });
    let output = std::fs::read_to_string(fixture("background-shell.jsonl")).unwrap();
    let mut events = Vec::new();
    for line in output.lines() {
        let message: Value = serde_json::from_str(line).unwrap();
        if claude.output_file(&message).is_some() {
            claude.read_output(b"DONE\n\n[exited with code 0]\n".to_vec());
        }
        events.extend(claude.message(&message));
    }
    let records: Vec<Value> = events.iter().map(record).collect();
    let terminal = |record: &Value| record["v2Update"]["sessionUpdate"] == "terminal_update";
    let shown = records
        .iter()
        .position(terminal)
        .expect("the shell shows as a terminal");
    assert_eq!(records[shown]["v2Update"]["command"], "sleep 4; echo DONE");
    let listed = |record: &Value| {
        record["background"]
            .as_array()
            .is_some_and(|work| work.iter().any(|item| item["type"] == "terminal"))
    };
    let pointed = records
        .iter()
        .position(|record| {
            record["v2Update"]["sessionUpdate"] == "tool_call_update"
                && record["v2Update"]["content"]
                    .as_array()
                    .is_some_and(|content| content.iter().any(|item| item["type"] == "terminal"))
        })
        .expect("its tool call points to it");
    let first_turn_end = records
        .iter()
        .position(|record| record.get("turnEnded").is_some())
        .expect("the turn that started it ends");
    let exited = records
        .iter()
        .rposition(terminal)
        .expect("the terminal exits");
    assert!(shown < pointed && pointed < first_turn_end && first_turn_end < exited);
    assert_eq!(
        records[exited]["v2Update"]["exitStatus"],
        json!({ "exitCode": 0 })
    );
    assert_eq!(
        records[exited]["v2Update"]["output"]["data"],
        base64::engine::general_purpose::STANDARD.encode("DONE\n")
    );
    let snapshot = |record: &&Value| record.get("background").is_some();
    assert!(
        records[..exited].iter().rfind(snapshot).is_some_and(listed),
        "listed past its turn until it exits"
    );
    assert!(
        records[exited..]
            .iter()
            .find(snapshot)
            .is_some_and(|record| !listed(record)),
        "and no longer once it exited"
    );
}
