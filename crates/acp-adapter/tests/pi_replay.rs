//! What Pi 1.7.0 wrote in RPC mode, recorded with a scripted model provider
//! and replayed through the translation. The records are compared with what
//! the client is to be told and what Pi is sent back. The `.expected.jsonl`
//! files are the golden record: run with `UPDATE_GOLDEN=1` to rewrite them,
//! then review the difference.
//!
//! The recording's commands carried their own ids; a recorded response is
//! given to the translation as the answer to the oldest command of the same
//! kind it sent and has not had answered.

use std::path::{Path, PathBuf};

use acp_adapter::acp::v1::schema::{ContentBlock, SessionId};
use acp_adapter::adapter::{AgentCommand, AgentEvent, Answer, ChangeId, PromptId};
use acp_adapter::pi::sessions;
use acp_adapter::pi::translate::{GATE_TITLE, MODEL, Pi, Step, THOUGHT_LEVEL};
use serde_json::{Value, json};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/pi")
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
    // The replays run in `/work`, and Pi's tools join a relative path to it
    // with the host's separator; the record keeps the one it was written
    // with, so it reads the same on every OS.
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

/// The translation, the commands it sent that wait on an answer, and what
/// it did.
struct Replay {
    pi: Pi,
    waiting: Vec<(Value, String)>,
    records: Vec<Value>,
}

impl Replay {
    fn take(&mut self, step: Step) {
        for sent in step.send {
            if let Some(kind) = sent["type"].as_str()
                && kind != "extension_ui_response"
            {
                self.waiting.push((sent["id"].clone(), kind.to_string()));
            }
            self.records.push(json!({ "sent": sent }));
        }
        if let Some(opened) = step.opened {
            let ready = opened.expect("the session opens");
            self.records
                .push(json!({ "opened": ready.id, "configOptions": ready.config_options }));
        }
        self.records.extend(step.events.iter().map(record));
    }

    fn command(&mut self, command: AgentCommand) {
        let step = self.pi.command(command);
        self.take(step);
    }

    fn message(&mut self, mut message: Value) {
        if message["type"] == "response" {
            let kind = message["command"].as_str().unwrap_or_default().to_string();
            let Some(at) = self.waiting.iter().position(|(_, sent)| *sent == kind) else {
                // A command the client of the recording sent, not this one.
                return;
            };
            message["id"] = self.waiting.remove(at).0;
        }
        let step = self.pi.message(&message);
        self.take(step);
    }
}

fn prompt(id: &str, text: &str) -> AgentCommand {
    AgentCommand::Prompt {
        id: PromptId(id.into()),
        prompt: vec![ContentBlock::from(text.to_string())],
        context: Vec::new(),
    }
}

fn set(change: u64, config: &str, value: &str) -> AgentCommand {
    AgentCommand::SetConfigOption {
        change: ChangeId(change),
        config: config.to_string().into(),
        value: value.into(),
    }
}

/// Replays the recorded session as the client of the recording drove it:
/// a prompt whose calls the user allows but the write; a thinking level
/// and two models picked; a prompt interrupted while its command runs; and
/// a compaction with nothing to compact.
fn replay() -> Vec<Value> {
    let mut replay = Replay {
        pi: Pi::with_clock(SessionId::new("s1"), PathBuf::from("/work"), || {
            1_796_489_600_000
        }),
        waiting: Vec::new(),
        records: Vec::new(),
    };
    let begun = replay.pi.begin();
    replay.take(begun);
    let recording: Vec<Value> = std::fs::read_to_string(fixture("session.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for (at, message) in recording.iter().cloned().enumerate() {
        let answered = message["type"] == "response";
        let gate = (message["type"] == "extension_ui_request" && message["title"] == GATE_TITLE)
            .then(|| {
                let call: Value =
                    serde_json::from_str(message["message"].as_str().unwrap()).unwrap();
                call["toolName"].as_str().unwrap().to_string()
            });
        let asked = replay.records.len();
        replay.message(message);
        if let Some(tool) = gate {
            let ask = replay.records[asked..]
                .iter()
                .find_map(|record| record["asked"].as_str())
                .expect("the gate asks")
                .to_string();
            let option = if tool == "write" { "reject" } else { "allow" };
            replay.command(AgentCommand::Answer {
                ask: acp_adapter::adapter::AskId(ask),
                answer: Answer::Selected {
                    option: option.into(),
                },
            });
            if tool == "bash" && replay.records.iter().any(|record| record["taken"] == "p2") {
                replay.command(AgentCommand::Interrupt);
            }
        }
        // The client of the recording sent its next command once it had
        // the answer to the one before.
        if !answered {
            continue;
        }
        let next = recording[at + 1..]
            .iter()
            .find(|message| message["type"] == "response");
        match next.and_then(|next| next["id"].as_str()) {
            Some("p1") => replay.command(prompt("p1", "Fix the failing test")),
            Some("t1") => replay.command(set(1, THOUGHT_LEVEL, "high")),
            Some("m1") => replay.command(set(2, MODEL, "fake/fake-2")),
            Some("m2") => replay.command(set(3, MODEL, "fake/fake-1")),
            Some("p2") => replay.command(prompt("p2", "Sleep a while")),
            Some("k1") => replay.command(prompt("k1", "/compact")),
            _ => {}
        }
    }
    replay.records
}

#[test]
fn a_session_with_tools_behind_the_gate_config_changes_an_interrupt_and_a_compaction() {
    compare("session", replay());
}

#[test]
fn every_prompt_is_taken_once_and_ends_once() {
    let records = replay();
    for id in ["p1", "p2", "k1"] {
        let taken = records
            .iter()
            .filter(|record| record["taken"] == id)
            .count();
        assert_eq!(taken, 1, "{id}");
    }
    let ends: Vec<&Value> = records
        .iter()
        .filter(|record| record.get("turnEnded").is_some() || record.get("turnFailed").is_some())
        .collect();
    assert_eq!(
        ends,
        [
            &json!({ "turnEnded": "end_turn" }),
            &json!({ "turnEnded": "cancelled" }),
            &json!({ "turnFailed": "Nothing to compact (session too small)" }),
        ]
    );
}

#[test]
fn every_tool_call_ends_with_the_time_it_started_and_ended() {
    for record in replay() {
        let update = &record["update"];
        if update["sessionUpdate"] == "tool_call_update" && update["status"].is_string() {
            let times = &update["_meta"]["acpAdapter"];
            assert!(times["startedAt"].is_u64(), "{update}");
            assert!(times["endedAt"].is_u64(), "{update}");
        }
    }
}

#[test]
fn a_session_file_replays_its_conversation_with_the_name_the_user_gave_it() {
    let jsonl = std::fs::read_to_string(fixture("history.jsonl")).unwrap();
    let history = sessions::read(
        &SessionId::new("0b5e7a51-9a0c-4e7c-9d0e-5a6b7c8d9e0f"),
        Path::new("/work"),
        &jsonl,
    );
    let mut records: Vec<Value> = history
        .updates
        .iter()
        .map(|(session, update)| json!({ "session": session.0, "update": update }))
        .collect();
    records.push(json!({ "title": history.title }));
    compare("history", records);
}
