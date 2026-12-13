use super::*;
use crate::acp::v1::schema::ContentBlock;
use crate::adapter::{ChangeId, PromptId};

fn client(read: bool, write: bool, terminal: bool) -> ClientSide {
    let (calls, _) = tokio::sync::mpsc::unbounded_channel();
    crate::adapter::client::ClientSide::new(read, write, terminal, calls)
}

fn initialized(capabilities: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": 0, "result": {
        "protocolVersion": 1, "agentCapabilities": capabilities,
        "agentInfo": { "name": "fake", "version": "1" },
    } })
}

/// A translation with session `s1` open, made new.
fn open() -> Translation {
    let mut translation = Translation::with_ids(
        Start {
            cwd: "/work".into(),
            client: client(true, true, false),
            ..Start::default()
        },
        "m",
    );
    translation.begin();
    translation.message(&initialized(json!({})));
    let step =
        translation.message(&json!({ "jsonrpc": "2.0", "id": 1, "result": { "sessionId": "s1" } }));
    assert!(matches!(step.opened, Some(Ok(_))));
    translation
}

fn prompted() -> Translation {
    let mut translation = open();
    translation.command(AgentCommand::Prompt {
        id: PromptId("p1".into()),
        prompt: vec![ContentBlock::from("hi".to_string())],
        context: Vec::new(),
    });
    translation
}

fn update(update: Value) -> Value {
    json!({ "jsonrpc": "2.0", "method": "session/update",
        "params": { "sessionId": "s1", "update": update } })
}

fn chunk(kind: &str, text: &str) -> Value {
    update(json!({ "sessionUpdate": kind, "content": { "type": "text", "text": text } }))
}

fn message_id(event: &AgentEvent) -> Option<String> {
    let AgentEvent::Update { update, .. } = event else {
        return None;
    };
    serde_json::to_value(update).unwrap()["messageId"]
        .as_str()
        .map(str::to_string)
}

#[test]
fn initialize_tells_the_agent_what_the_client_does_for_it() {
    let mut translation = Translation::new(Start {
        client: client(true, false, true),
        ..Start::default()
    });
    let step = translation.begin();
    let params = &step.send[0]["params"];
    assert_eq!(step.send[0]["method"], "initialize");
    assert_eq!(params["protocolVersion"], 1);
    assert_eq!(
        params["clientCapabilities"],
        json!({ "fs": { "readTextFile": true, "writeTextFile": false }, "terminal": true, "elicitation": { "form": {} } })
    );
}

#[test]
fn a_new_session_is_known_by_the_id_the_agent_gives_it() {
    let mut translation = Translation::new(Start {
        cwd: "/work".into(),
        ..Start::default()
    });
    translation.begin();
    let step = translation.message(&initialized(json!({})));
    assert_eq!(step.send[0]["method"], "session/new");
    assert_eq!(step.send[0]["params"]["cwd"], "/work");
    let step =
        translation.message(&json!({ "jsonrpc": "2.0", "id": 1, "result": { "sessionId": "s1" } }));
    let opened = step.opened.expect("opened").expect("open");
    assert_eq!(opened.id, SessionId::new("s1"));
}

#[test]
fn what_the_agent_says_while_a_new_session_opens_reaches_the_client_once_it_is_open() {
    let mut translation = Translation::new(Start::default());
    translation.begin();
    translation.message(&initialized(json!({})));
    let commands = json!({ "sessionUpdate": "available_commands_update",
        "availableCommands": [{ "name": "init", "description": "create AGENTS.md" }] });
    let early = translation.message(&update(commands.clone()));
    assert!(early.events.is_empty(), "nothing is told before it is open");
    let step =
        translation.message(&json!({ "jsonrpc": "2.0", "id": 1, "result": { "sessionId": "s1" } }));
    let opened = step.opened.expect("opened").expect("open");
    assert!(opened.history.is_empty(), "a new session has no history");
    let [AgentEvent::Update { session, update }] = &step.events[..] else {
        panic!("one update: {:?}", step.events);
    };
    assert_eq!(session, &SessionId::new("s1"));
    assert_eq!(serde_json::to_value(update).unwrap(), commands);
}

/// A model option, as an agent gives it, set to `current`.
fn model(current: &str) -> Value {
    json!({ "id": "model", "name": "Model", "category": "model", "type": "select",
        "currentValue": current,
        "options": [{ "value": "small", "name": "Small" }, { "value": "large", "name": "Large" }] })
}

#[test]
fn a_session_s_config_options_are_the_ones_the_agent_opened_it_with() {
    let mut translation = Translation::new(Start::default());
    translation.begin();
    translation.message(&initialized(json!({})));
    let step = translation.message(&json!({ "jsonrpc": "2.0", "id": 1,
        "result": { "sessionId": "s1", "configOptions": [model("small")] } }));
    let opened = step.opened.expect("opened").expect("open");
    assert_eq!(
        serde_json::to_value(&opened.config_options).unwrap(),
        json!([model("small")])
    );
}

/// The command that sets `model` to `value` as change `change`.
fn set_model(change: u64, value: &str) -> AgentCommand {
    AgentCommand::SetConfigOption {
        change: ChangeId(change),
        config: "model".into(),
        value: value.into(),
    }
}

#[test]
fn a_config_option_is_set_on_the_agent_and_answered_with_its_options() {
    let mut translation = open();
    let step = translation.command(set_model(7, "large"));
    assert_eq!(step.send[0]["method"], "session/set_config_option");
    assert_eq!(
        step.send[0]["params"],
        json!({ "sessionId": "s1", "configId": "model", "value": "large" })
    );
    let id = step.send[0]["id"].clone();
    let step = translation.message(
        &json!({ "jsonrpc": "2.0", "id": id, "result": { "configOptions": [model("large")] } }),
    );
    let [AgentEvent::ConfigOptions { options, change }] = &step.events[..] else {
        panic!("configured: {:?}", step.events);
    };
    assert_eq!(*change, Some(ChangeId(7)));
    assert_eq!(
        serde_json::to_value(options).unwrap(),
        json!([model("large")])
    );
    let step = translation.command(set_model(8, "huge"));
    let id = step.send[0]["id"].clone();
    let step = translation.message(&json!({ "jsonrpc": "2.0", "id": id,
        "error": { "code": -32602, "message": "Invalid params", "data": "no such model" } }));
    assert_eq!(
        step.events,
        [AgentEvent::ConfigRefused {
            change: ChangeId(8),
            error: "Invalid params: no such model".into()
        }]
    );
}

#[test]
fn a_config_option_set_once_the_agent_ended_is_refused_without_asking_it() {
    let mut translation = open();
    translation.exited();
    let step = translation.command(set_model(1, "large"));
    assert!(step.send.is_empty());
    assert!(matches!(
        step.events[..],
        [AgentEvent::ConfigRefused {
            change: ChangeId(1),
            ..
        }]
    ));
}

#[test]
fn a_config_change_the_agent_ended_before_answering_is_refused() {
    let mut translation = open();
    translation.command(set_model(7, "large"));
    translation.command(set_model(8, "small"));
    assert_eq!(
        translation.exited().events,
        [
            AgentEvent::ConfigRefused {
                change: ChangeId(7),
                error: "the agent has ended".into()
            },
            AgentEvent::ConfigRefused {
                change: ChangeId(8),
                error: "the agent has ended".into()
            },
            AgentEvent::Exited,
        ]
    );
}

#[test]
fn options_the_agent_changes_on_its_own_are_kept_by_the_session() {
    let mut translation = open();
    let step = translation.message(&update(
        json!({ "sessionUpdate": "config_option_update", "configOptions": [model("large")] }),
    ));
    let [
        AgentEvent::ConfigOptions {
            options,
            change: None,
        },
    ] = &step.events[..]
    else {
        panic!("options: {:?}", step.events);
    };
    assert_eq!(
        serde_json::to_value(options).unwrap(),
        json!([model("large")])
    );
}

#[test]
fn an_agent_that_answers_another_protocol_version_is_refused() {
    let mut translation = Translation::new(Start::default());
    translation.begin();
    let step = translation
        .message(&json!({ "jsonrpc": "2.0", "id": 0, "result": { "protocolVersion": 2 } }));
    assert!(matches!(step.opened, Some(Err(_))));
    assert!(step.send.is_empty());
}

#[test]
fn an_agent_that_refuses_the_session_refuses_it_with_its_own_error() {
    let mut translation = Translation::new(Start::default());
    translation.begin();
    translation.message(&initialized(json!({})));
    let step = translation.message(&json!({ "jsonrpc": "2.0", "id": 1,
        "error": { "code": -32000, "message": "Authentication required" } }));
    let error = step.opened.expect("answered").expect_err("refused");
    assert_eq!(error.code, crate::acp::Error::auth_required().code);
}

fn signed_in(load: Option<&str>) -> Translation {
    Translation::new(Start {
        load: load.map(SessionId::new),
        sign_in: Some(json!({ "methodId": "gemini-api-key", "_meta": { "api-key": "k" } })),
        ..Start::default()
    })
}

const NOT_SIGNED_IN: &str =
    r#"{"code":-32000,"message":"Gemini API key is missing or not configured."}"#;

#[test]
fn a_session_refused_as_not_signed_in_gets_the_client_s_sign_in_and_is_asked_again() {
    for (load, method) in [(None, "session/new"), (Some("s1"), "session/load")] {
        let mut translation = signed_in(load);
        translation.begin();
        let asked = translation.message(&initialized(json!({ "loadSession": true })));
        assert_eq!(asked.send[0]["method"], method);
        let refused = asked.send[0]["id"].clone();
        let step = translation.message(&json!({ "jsonrpc": "2.0", "id": refused,
            "error": serde_json::from_str::<Value>(NOT_SIGNED_IN).unwrap() }));
        assert!(step.opened.is_none(), "{method}: not refused yet");
        assert_eq!(step.send[0]["method"], "authenticate");
        assert_eq!(
            step.send[0]["params"],
            json!({ "methodId": "gemini-api-key", "_meta": { "api-key": "k" } })
        );
        let signing_in = step.send[0]["id"].clone();
        let step =
            translation.message(&json!({ "jsonrpc": "2.0", "id": signing_in, "result": {} }));
        assert_eq!(step.send[0]["method"], method, "asked again");
        let again = step.send[0]["id"].clone();
        let result = if load.is_some() {
            json!(null)
        } else {
            json!({ "sessionId": "s1" })
        };
        let step = translation.message(&json!({ "jsonrpc": "2.0", "id": again, "result": result }));
        assert!(matches!(step.opened, Some(Ok(_))), "{method}");
    }
}

#[test]
fn the_sign_in_is_sent_again_once_and_its_failure_refuses_the_session() {
    let mut translation = signed_in(None);
    translation.begin();
    translation.message(&initialized(json!({})));
    let step = translation.message(&json!({ "jsonrpc": "2.0", "id": 1,
        "error": serde_json::from_str::<Value>(NOT_SIGNED_IN).unwrap() }));
    let signing_in = step.send[0]["id"].clone();
    let step = translation.message(&json!({ "jsonrpc": "2.0", "id": signing_in,
        "error": { "code": -32000, "message": "API key not valid" } }));
    let error = step.opened.expect("answered").expect_err("refused");
    assert_eq!(error.message, "API key not valid");

    let mut translation = signed_in(None);
    translation.begin();
    translation.message(&initialized(json!({})));
    let step = translation.message(&json!({ "jsonrpc": "2.0", "id": 1,
        "error": serde_json::from_str::<Value>(NOT_SIGNED_IN).unwrap() }));
    let signing_in = step.send[0]["id"].clone();
    let step = translation.message(&json!({ "jsonrpc": "2.0", "id": signing_in, "result": {} }));
    let again = step.send[0]["id"].clone();
    let step = translation.message(&json!({ "jsonrpc": "2.0", "id": again,
        "error": serde_json::from_str::<Value>(NOT_SIGNED_IN).unwrap() }));
    assert!(step.send.is_empty(), "not signed in a second time");
    let error = step.opened.expect("answered").expect_err("refused");
    assert_eq!(error.code, crate::acp::Error::auth_required().code);
}

#[test]
fn a_session_refused_for_another_reason_is_not_signed_in_again() {
    let mut translation = signed_in(None);
    translation.begin();
    translation.message(&initialized(json!({})));
    let step = translation.message(&json!({ "jsonrpc": "2.0", "id": 1,
        "error": { "code": -32603, "message": "Internal error" } }));
    assert!(step.send.is_empty());
    assert!(matches!(step.opened, Some(Err(_))));
}

#[test]
fn a_loaded_session_keeps_what_the_agent_replayed_as_its_history_with_message_ids() {
    let mut translation = Translation::with_ids(
        Start {
            load: Some(SessionId::new("s1")),
            ..Start::default()
        },
        "m",
    );
    translation.begin();
    let step = translation.message(&initialized(json!({ "loadSession": true })));
    assert_eq!(step.send[0]["method"], "session/load");
    assert_eq!(step.send[0]["params"]["sessionId"], "s1");
    translation.message(&chunk("user_message_chunk", "Fix it"));
    translation.message(&chunk("agent_message_chunk", "Done"));
    let titled = translation.message(&update(
        json!({ "sessionUpdate": "session_info_update", "title": "Fixing" }),
    ));
    let step = translation.message(&json!({ "jsonrpc": "2.0", "id": 1, "result": null }));
    let opened = step.opened.expect("opened").expect("open");
    let ids: Vec<Value> = opened
        .history
        .iter()
        .map(|(_, update)| serde_json::to_value(update).unwrap()["messageId"].clone())
        .collect();
    assert_eq!(ids, [json!("m-1"), json!("m-2")]);
    assert_eq!(
        titled.events,
        [AgentEvent::Titled {
            title: "Fixing".into(),
            by_user: false
        }]
    );
}

#[test]
fn a_load_the_agent_does_not_advertise_is_refused_without_asking_it() {
    let mut translation = Translation::new(Start {
        load: Some(SessionId::new("s1")),
        ..Start::default()
    });
    translation.begin();
    let step = translation.message(&initialized(json!({})));
    assert!(step.send.is_empty());
    let error = step.opened.expect("answered").expect_err("refused");
    assert_eq!(error.code, crate::acp::Error::method_not_found().code);
}

#[test]
fn a_prompt_is_taken_as_it_is_sent_and_its_turn_ends_as_the_agent_answers() {
    let mut translation = open();
    let step = translation.command(AgentCommand::Prompt {
        id: PromptId("p1".into()),
        prompt: vec![ContentBlock::from("hi".to_string())],
        context: Vec::new(),
    });
    assert_eq!(step.send[0]["method"], "session/prompt");
    assert_eq!(step.send[0]["params"]["sessionId"], "s1");
    assert_eq!(step.send[0]["params"]["prompt"][0]["text"], "hi");
    assert_eq!(
        step.events,
        [AgentEvent::Taken {
            id: PromptId("p1".into())
        }]
    );
    let id = step.send[0]["id"].clone();
    let step = translation
        .message(&json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": "max_tokens" } }));
    assert_eq!(
        step.events,
        [AgentEvent::TurnEnded {
            stop: StopReason::MaxTokens
        }]
    );
}

#[test]
fn a_turn_refused_for_a_sign_in_needs_one_and_any_other_error_fails_it() {
    let mut translation = prompted();
    let step = translation.message(&json!({ "jsonrpc": "2.0", "id": 2,
        "error": { "code": -32000, "message": "Authentication required" } }));
    assert!(matches!(
        step.events[..],
        [AgentEvent::SignInRequired { .. }]
    ));
    translation.command(AgentCommand::Prompt {
        id: PromptId("p2".into()),
        prompt: Vec::new(),
        context: Vec::new(),
    });
    let step = translation.message(&json!({ "jsonrpc": "2.0", "id": 3,
        "error": { "code": -32603, "message": "Internal error", "data": "overloaded" } }));
    assert_eq!(
        step.events,
        [AgentEvent::TurnFailed {
            error: "Internal error: overloaded".into()
        }]
    );
}

#[test]
fn a_prompt_sent_once_the_agent_ended_fails_its_turn_without_asking_it() {
    let mut translation = open();
    translation.exited();
    let step = translation.command(AgentCommand::Prompt {
        id: PromptId("p1".into()),
        prompt: vec![ContentBlock::from("hi".to_string())],
        context: Vec::new(),
    });
    assert!(step.send.is_empty());
    assert_eq!(
        step.events,
        [AgentEvent::TurnFailed {
            error: "the agent has ended".into()
        }]
    );
}

#[test]
fn a_cancel_or_an_answer_once_the_agent_ended_is_dropped_as_nothing_waits_on_it() {
    let mut translation = prompted();
    translation.exited();
    for command in [
        AgentCommand::Interrupt,
        AgentCommand::Answer {
            ask: crate::adapter::AskId("a1".into()),
            answer: Answer::Cancelled,
        },
    ] {
        let step = translation.command(command);
        assert!(step.send.is_empty());
        assert!(step.events.is_empty());
    }
}

#[test]
fn chunks_without_an_id_share_one_per_message_and_a_tool_call_starts_the_next() {
    let mut translation = prompted();
    let mut events = Vec::new();
    for message in [
        chunk("agent_thought_chunk", "Thinking"),
        chunk("agent_message_chunk", "Let me "),
        chunk("agent_message_chunk", "look."),
        update(
            json!({ "sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Read a.rs", "kind": "read" }),
        ),
        chunk("agent_message_chunk", "Found it."),
    ] {
        events.extend(translation.message(&message).events);
    }
    let ids: Vec<Option<String>> = events.iter().map(message_id).collect();
    assert_eq!(
        ids,
        [
            Some("m-1".into()),
            Some("m-2".into()),
            Some("m-2".into()),
            None,
            Some("m-3".into()),
        ]
    );
}

#[test]
fn a_chunk_with_its_own_message_id_keeps_it() {
    let mut translation = prompted();
    let step = translation.message(&update(json!({ "sessionUpdate": "agent_message_chunk",
        "content": { "type": "text", "text": "hi" }, "messageId": "own" })));
    assert_eq!(message_id(&step.events[0]).as_deref(), Some("own"));
}

#[test]
fn the_agent_s_echo_of_a_prompt_during_a_turn_is_left_out() {
    let mut translation = prompted();
    let step = translation.message(&chunk("user_message_chunk", "hi"));
    assert!(step.events.is_empty());
}

#[test]
fn other_updates_pass_through_as_the_agent_said_them() {
    let mut translation = prompted();
    let usage = json!({ "sessionUpdate": "usage_update", "used": 1200, "size": 200000 });
    let step = translation.message(&update(usage.clone()));
    let AgentEvent::Update { session, update } = &step.events[0] else {
        panic!("an update: {:?}", step.events);
    };
    assert_eq!(session, &SessionId::new("s1"));
    assert_eq!(serde_json::to_value(update).unwrap(), usage);
}

#[test]
fn a_cancel_reaches_the_agent_as_session_cancel() {
    let mut translation = prompted();
    let step = translation.command(AgentCommand::Interrupt);
    assert_eq!(
        step.send,
        [json!({ "jsonrpc": "2.0", "method": "session/cancel", "params": { "sessionId": "s1" } })]
    );
}

#[test]
fn a_permission_the_agent_asks_is_asked_and_answered_under_its_request() {
    let mut translation = prompted();
    let step = translation.message(
        &json!({ "jsonrpc": "2.0", "id": 7, "method": "session/request_permission",
        "params": {
            "sessionId": "s1",
            "toolCall": { "toolCallId": "t1", "title": "Run ls" },
            "options": [
                { "optionId": "allow", "name": "Allow", "kind": "allow_once" },
                { "optionId": "always", "name": "Always", "kind": "allow_always" },
            ],
        } }),
    );
    let [AgentEvent::Asked { ask, question }] = &step.events[..] else {
        panic!("asked: {:?}", step.events);
    };
    let Question::Permission { options, rule, .. } = question else {
        panic!("a permission");
    };
    assert_eq!(options.len(), 2);
    assert_eq!(*rule, None, "the agent keeps its own always-allow");
    let step = translation.command(AgentCommand::Answer {
        ask: ask.clone(),
        answer: Answer::Selected {
            option: "always".into(),
        },
    });
    assert_eq!(
        step.send,
        [json!({ "jsonrpc": "2.0", "id": 7,
            "result": { "outcome": { "outcome": "selected", "optionId": "always" } } })]
    );
}

#[test]
fn a_permission_withdrawn_is_answered_cancelled() {
    let mut translation = prompted();
    let step = translation.message(
        &json!({ "jsonrpc": "2.0", "id": "q", "method": "session/request_permission",
        "params": { "sessionId": "s1", "toolCall": { "toolCallId": "t1" }, "options": [] } }),
    );
    let [AgentEvent::Asked { ask, .. }] = &step.events[..] else {
        panic!("asked");
    };
    let step = translation.command(AgentCommand::Answer {
        ask: ask.clone(),
        answer: Answer::Cancelled,
    });
    assert_eq!(step.send[0]["id"], "q");
    assert_eq!(step.send[0]["result"]["outcome"]["outcome"], "cancelled");
}

#[test]
fn a_permission_the_agent_cancels_is_withdrawn_and_answered_cancelled() {
    let mut translation = prompted();
    let step = translation.message(
        &json!({ "jsonrpc": "2.0", "id": 9, "method": "session/request_permission",
        "params": { "sessionId": "s1", "toolCall": { "toolCallId": "t1" }, "options": [] } }),
    );
    let [AgentEvent::Asked { ask, .. }] = &step.events[..] else {
        panic!("asked");
    };
    let ask = ask.clone();
    let step = translation.message(
        &json!({ "jsonrpc": "2.0", "method": "$/cancel_request", "params": { "requestId": 9 } }),
    );
    assert_eq!(step.events, [AgentEvent::Withdrawn { ask: ask.clone() }]);
    assert_eq!(
        step.send,
        [json!({ "jsonrpc": "2.0", "id": 9,
            "result": { "outcome": { "outcome": "cancelled" } } })]
    );
    let late = translation.command(AgentCommand::Answer {
        ask,
        answer: Answer::Cancelled,
    });
    assert!(
        late.send.is_empty(),
        "the agent's request was answered once"
    );
}

#[test]
fn a_cancel_for_a_request_nobody_waits_on_is_dropped() {
    let mut translation = prompted();
    let step = translation.message(
        &json!({ "jsonrpc": "2.0", "method": "$/cancel_request", "params": { "requestId": 9 } }),
    );
    assert!(step.events.is_empty());
    assert!(step.send.is_empty());
}

#[test]
fn a_file_request_the_client_offered_is_forwarded_and_its_answer_returned() {
    let mut translation = prompted();
    let params = json!({ "sessionId": "s1", "path": "/work/a.rs" });
    let step = translation.message(
        &json!({ "jsonrpc": "2.0", "id": 9, "method": "fs/read_text_file", "params": params }),
    );
    assert_eq!(
        step.calls,
        [Call {
            id: json!(9),
            method: "fs/read_text_file".into(),
            params
        }]
    );
    assert!(step.send.is_empty());
    let step = translation.replied(json!(9), Ok(json!({ "content": "x" })));
    assert_eq!(
        step.send,
        [json!({ "jsonrpc": "2.0", "id": 9, "result": { "content": "x" } })]
    );
}

#[test]
fn a_request_the_client_did_not_offer_is_refused_as_not_found() {
    let mut translation = prompted();
    let step = translation.message(
        &json!({ "jsonrpc": "2.0", "id": 9, "method": "terminal/create",
        "params": { "sessionId": "s1", "command": "ls" } }),
    );
    assert!(step.calls.is_empty());
    assert_eq!(step.send[0]["id"], 9);
    assert_eq!(
        step.send[0]["error"]["code"],
        json!(crate::acp::Error::method_not_found().code)
    );
}

#[test]
fn an_agent_that_ends_ends_its_session_or_fails_its_opening() {
    let mut translation = prompted();
    assert_eq!(translation.exited().events, [AgentEvent::Exited]);
    let mut opening = Translation::new(Start::default());
    opening.begin();
    assert!(matches!(opening.exited().opened, Some(Err(_))));
}

#[test]
fn the_agent_is_described_from_what_it_advertises() {
    // Gemini CLI 0.47's answer, as it gave it.
    let gemini = json!({
        "protocolVersion": 1,
        "authMethods": [{ "id": "oauth-personal", "name": "Log in with Google" }],
        "agentInfo": { "name": "gemini-cli", "title": "Gemini CLI", "version": "0.47.0" },
        "agentCapabilities": {
            "loadSession": true,
            "promptCapabilities": { "image": true, "audio": true, "embeddedContext": true },
            "mcpCapabilities": { "http": true, "sse": true },
        },
    });
    let info = describe(&gemini, Vec::new()).expect("described");
    assert_eq!(info.title.as_deref(), Some("Gemini CLI (acp-adapter)"));
    assert!(info.load_session && info.image && info.embedded_context);
    assert!(!info.list_sessions && !info.logout && !info.set_title);
    // Goose 1.60's capabilities: sessions listed, no logout.
    let goose = json!({
        "protocolVersion": 1,
        "agentInfo": { "name": "goose", "version": "1.60.2" },
        "agentCapabilities": { "loadSession": true, "sessionCapabilities": { "list": {} }, "auth": {} },
    });
    let info = describe(&goose, Vec::new()).expect("described");
    assert_eq!(info.title.as_deref(), Some("goose (acp-adapter)"));
    assert!(info.list_sessions && !info.logout && !info.image);
}

#[test]
fn the_agent_s_own_sign_in_methods_are_described_before_the_given_logins_and_its_terminal_ones_left_out()
 {
    let agent = json!({
        "protocolVersion": 1,
        "authMethods": [
            { "id": "oauth-personal", "name": "Log in with Google" },
            { "id": "own", "name": "Own terminal", "type": "terminal", "args": ["--login"] },
            { "id": "gemini-api-key", "name": "Gemini API key",
              "_meta": { "api-key": { "provider": "google" } } },
        ],
        "agentCapabilities": {},
    });
    let login = AuthMethodTerminal::new("login", "Log in");
    let info = describe(&agent, vec![login]).expect("described");
    let ids: Vec<&str> = info
        .auth_methods
        .iter()
        .map(|method| method.id().0.as_ref())
        .collect();
    assert_eq!(ids, ["oauth-personal", "gemini-api-key", "login"]);
    assert!(matches!(&info.auth_methods[1], AuthMethod::Agent(method)
        if method.meta.as_ref().is_some_and(|meta| meta.contains_key("api-key"))));
}

#[test]
fn a_terminal_sign_in_described_under_meta_is_not_run_as_the_agent_s_own() {
    // Qwen Code 0.28's, which parses as a method the agent runs itself.
    let qwen = json!({
        "protocolVersion": 1,
        "authMethods": [
            { "id": "openai", "name": "Use OpenAI API key",
              "_meta": { "type": "terminal", "args": ["--auth-type=openai"] } },
        ],
        "agentCapabilities": {},
    });
    let info = describe(&qwen, Vec::new()).expect("described");
    assert!(info.auth_methods.is_empty());
}

#[test]
fn the_terminal_sign_ins_an_agent_advertises_are_read_in_either_shape() {
    let result = json!({
        "protocolVersion": 1,
        "authMethods": [
            // Qwen Code 0.28's, with its type and arguments under `_meta`.
            { "id": "openai", "name": "Use OpenAI API key",
              "description": "Requires setting the `OPENAI_API_KEY` environment variable",
              "_meta": { "type": "terminal", "args": ["--auth-type=openai"] } },
            { "id": "setup", "name": "Set up", "type": "terminal",
              "args": ["setup"], "env": { "MODE": "login" } },
            { "id": "oauth-personal", "name": "Log in with Google" },
        ],
    });
    let logins = terminal_logins(&result);
    assert_eq!(
        logins,
        [
            AuthMethodTerminal::new("openai", "Use OpenAI API key")
                .description(
                    "Requires setting the `OPENAI_API_KEY` environment variable".to_string()
                )
                .args(vec!["--auth-type=openai".to_string()]),
            AuthMethodTerminal::new("setup", "Set up")
                .args(vec!["setup".to_string()])
                .env(HashMap::from([("MODE".to_string(), "login".to_string())])),
        ]
    );
}

#[test]
fn an_agent_s_terminal_sign_ins_are_offered_as_the_program_s_own_login() {
    let result = json!({
        "authMethods": [
            { "id": "openai", "name": "Use OpenAI API key", "description": "Needs a key",
              "_meta": { "type": "terminal", "args": ["--auth-type=openai"] } },
            { "id": "agent-side", "name": "Inside ACP" },
        ],
    });
    let offered = carried_logins(&result, &["serve".to_string()]);
    assert_eq!(
        offered,
        [AuthMethodTerminal::new("openai", "Use OpenAI API key")
            .description("Needs a key".to_string())
            .args(vec!["serve".to_string(), "--login=openai".to_string()])]
    );
}

#[test]
fn an_agent_without_terminal_sign_ins_offers_none() {
    assert!(terminal_logins(&json!({ "protocolVersion": 1 })).is_empty());
    assert!(terminal_logins(&json!({ "authMethods": [{ "id": "x", "name": "X" }] })).is_empty());
}

#[test]
fn an_agent_that_speaks_another_version_is_not_described() {
    assert!(describe(&json!({ "protocolVersion": 2 }), Vec::new()).is_err());
}

/// A translation with session `s1` open, made new on an agent that
/// advertises `capabilities`.
fn open_on(capabilities: Value) -> Translation {
    let mut translation = Translation::new(Start::default());
    translation.begin();
    translation.message(&initialized(capabilities));
    translation.message(&json!({ "jsonrpc": "2.0", "id": 1, "result": { "sessionId": "s1" } }));
    translation
}

#[test]
fn a_session_that_ends_is_closed_on_an_agent_that_closes_sessions() {
    let mut translation = open_on(json!({ "sessionCapabilities": { "close": {} } }));
    let step = translation.close();
    assert_eq!(step.send[0]["method"], "session/close");
    assert_eq!(step.send[0]["params"], json!({ "sessionId": "s1" }));
    assert!(translation.closing(), "the close waits on its answer");
    let id = step.send[0]["id"].clone();
    translation.message(&json!({ "jsonrpc": "2.0", "id": id, "result": {} }));
    assert!(!translation.closing());
}

#[test]
fn an_agent_that_does_not_close_sessions_is_not_asked_to() {
    let mut translation = open_on(json!({}));
    assert!(translation.close().send.is_empty());
    assert!(!translation.closing());
}

#[test]
fn a_session_that_never_opened_is_not_closed() {
    let mut translation = Translation::new(Start::default());
    translation.begin();
    translation.message(&initialized(
        json!({ "sessionCapabilities": { "close": {} } }),
    ));
    assert!(translation.close().send.is_empty());
    assert!(!translation.closing());
}

/// The request a session `s1` to continue is opened with, on an agent that
/// advertises `capabilities`, when the client wants its history or not.
fn continued(capabilities: Value, replay: bool) -> (Translation, Step) {
    let mut translation = Translation::new(Start {
        cwd: "/work".into(),
        load: Some(SessionId::new("s1")),
        replay,
        ..Start::default()
    });
    translation.begin();
    let step = translation.message(&initialized(capabilities));
    (translation, step)
}

#[test]
fn a_session_continued_without_its_history_is_resumed_on_an_agent_that_resumes() {
    let capabilities = json!({ "loadSession": true, "sessionCapabilities": { "resume": {} } });
    let (mut translation, step) = continued(capabilities, false);
    assert_eq!(step.send[0]["method"], "session/resume");
    assert_eq!(
        step.send[0]["params"],
        json!({ "sessionId": "s1", "cwd": "/work", "mcpServers": [] })
    );
    let step = translation.message(&json!({ "jsonrpc": "2.0", "id": 1,
        "result": { "configOptions": [model("small")] } }));
    let opened = step.opened.expect("opened").expect("open");
    assert_eq!(opened.id, SessionId::new("s1"));
    assert!(opened.history.is_empty());
    assert_eq!(opened.config_options.len(), 1);
}

#[test]
fn a_session_continued_with_its_history_is_loaded_on_an_agent_that_also_resumes() {
    let capabilities = json!({ "loadSession": true, "sessionCapabilities": { "resume": {} } });
    let (_, step) = continued(capabilities, true);
    assert_eq!(step.send[0]["method"], "session/load");
}

#[test]
fn a_session_continued_on_an_agent_that_only_resumes_is_resumed_without_history() {
    let capabilities = json!({ "sessionCapabilities": { "resume": {} } });
    let (_, step) = continued(capabilities, true);
    assert_eq!(step.send[0]["method"], "session/resume");
}

/// A fork of session `s1` on an agent that advertises `capabilities`, once
/// the agent was initialized.
fn forked(capabilities: Value) -> (Translation, Step) {
    let mut translation = Translation::with_ids(
        Start {
            cwd: "/work".into(),
            fork: Some(SessionId::new("s1")),
            replay: true,
            ..Start::default()
        },
        "m",
    );
    translation.begin();
    let step = translation.message(&initialized(capabilities));
    (translation, step)
}

#[test]
fn a_fork_is_asked_of_the_agent_and_its_copy_loaded_for_its_history() {
    let capabilities = json!({ "loadSession": true, "sessionCapabilities": { "fork": {} } });
    let (mut translation, step) = forked(capabilities);
    assert_eq!(step.send[0]["method"], "session/fork");
    assert_eq!(
        step.send[0]["params"],
        json!({ "sessionId": "s1", "cwd": "/work", "mcpServers": [] })
    );
    let step = translation.message(&json!({ "jsonrpc": "2.0", "id": 1,
        "result": { "sessionId": "s2" } }));
    assert!(step.opened.is_none());
    assert_eq!(step.send[0]["method"], "session/load");
    assert_eq!(step.send[0]["params"]["sessionId"], "s2");
    translation.message(&json!({ "jsonrpc": "2.0", "method": "session/update",
        "params": { "sessionId": "s2", "update": {
            "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "Done" } } } }));
    let step = translation.message(&json!({ "jsonrpc": "2.0", "id": 2,
        "result": { "configOptions": [model("small")] } }));
    let opened = step.opened.expect("opened").expect("open");
    assert_eq!(opened.id, SessionId::new("s2"));
    assert_eq!(opened.history.len(), 1);
    assert_eq!(opened.history[0].0, SessionId::new("s2"));
    assert_eq!(opened.config_options.len(), 1);
}

#[test]
fn a_fork_on_an_agent_that_does_not_load_opens_the_copy_without_history() {
    let (mut translation, _) = forked(json!({ "sessionCapabilities": { "fork": {} } }));
    let step = translation.message(&json!({ "jsonrpc": "2.0", "id": 1,
        "result": { "sessionId": "s2", "configOptions": [model("small")] } }));
    assert!(step.send.is_empty());
    let opened = step.opened.expect("opened").expect("open");
    assert_eq!(opened.id, SessionId::new("s2"));
    assert!(opened.history.is_empty());
    assert_eq!(opened.config_options.len(), 1);
}

#[test]
fn a_fork_the_agent_does_not_advertise_is_refused_without_asking_it() {
    let (_, step) = forked(json!({ "loadSession": true }));
    assert!(step.send.is_empty());
    let error = step.opened.expect("answered").expect_err("refused");
    assert_eq!(error.code, crate::acp::Error::method_not_found().code);
}

#[test]
fn an_agent_that_forks_is_described_as_forking() {
    let result = |capabilities: Value| {
        json!({ "protocolVersion": 1, "agentInfo": { "name": "fake", "version": "1" },
            "agentCapabilities": capabilities })
    };
    let forks = describe(
        &result(json!({ "sessionCapabilities": { "fork": {} } })),
        Vec::new(),
    );
    assert!(forks.expect("described").fork_session);
    let does_not = describe(&result(json!({ "loadSession": true })), Vec::new());
    assert!(!does_not.expect("described").fork_session);
}

#[test]
fn a_native_form_is_carried_with_its_schema_and_answered_under_its_request_id() {
    let mut t = open();
    let step = t.message(&json!({ "id": "form-1", "method": "elicitation/create", "params": {
        "sessionId": "s1", "mode": "form", "message": "Connection settings",
        "requestedSchema": { "type": "object", "properties": { "port": { "type": "integer", "minimum": 1 } }, "required": ["port"] }
    } }));
    let [
        AgentEvent::Asked {
            ask,
            question: Question::Form { request, .. },
        },
    ] = &step.events[..]
    else {
        panic!("{:?}", step);
    };
    assert!(
        serde_json::to_value(request).unwrap()["requestedSchema"]["properties"]["port"]["minimum"]
            == 1
    );
    let response =
        serde_json::from_value(json!({ "action": "accept", "content": { "port": 443 } })).unwrap();
    let step = t.command(AgentCommand::Answer {
        ask: ask.clone(),
        answer: Answer::Form { response },
    });
    assert_eq!(step.send[0]["id"], "form-1");
    assert_eq!(step.send[0]["result"]["content"]["port"], 443);
}

#[test]
fn a_prompt_s_context_is_not_sent_as_the_agent_would_replay_it_as_the_user_s() {
    let mut translation = open();
    let step = translation.command(AgentCommand::Prompt {
        id: PromptId("p1".into()),
        prompt: vec![ContentBlock::from("hi".to_string())],
        context: vec!["Plan first.".into()],
    });
    assert_eq!(
        step.send[0]["params"]["prompt"],
        json!([{ "type": "text", "text": "hi" }])
    );
}
