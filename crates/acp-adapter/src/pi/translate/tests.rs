use super::*;
use pretty_assertions::assert_eq;

fn pi() -> Pi {
    Pi::with_clock(SessionId::new("s1"), PathBuf::from("/work"), || 1_000)
}

fn ok(id: &Value, data: Value) -> Value {
    json!({ "id": id, "type": "response", "success": true, "data": data })
}

fn refused(id: &Value, error: &str) -> Value {
    json!({ "id": id, "type": "response", "success": false, "error": error })
}

/// A translation whose session opened, with two models and the levels of
/// the first.
fn opened() -> Pi {
    let mut pi = pi();
    let begun = pi.begin();
    let ids: Vec<Value> = begun
        .send
        .iter()
        .map(|command| command["id"].clone())
        .collect();
    pi.message(&ok(
        &ids[0],
        json!({
            "sessionId": "s1",
            "thinkingLevel": "medium",
            "model": { "provider": "p", "id": "one", "name": "One" },
        }),
    ));
    pi.message(&ok(
        &ids[1],
        json!({ "models": [
            { "provider": "p", "id": "one", "name": "One" },
            { "provider": "p", "id": "two", "name": "Two" },
        ] }),
    ));
    pi.message(&ok(&ids[2], json!({ "levels": ["off", "medium", "high"] })));
    let ready = pi.message(&ok(&ids[3], json!({ "commands": [] })));
    assert!(matches!(ready.opened, Some(Ok(_))));
    pi
}

fn prompt(text: &str) -> AgentCommand {
    AgentCommand::Prompt {
        id: PromptId("p1".into()),
        prompt: vec![ContentBlock::from(text.to_string())],
        context: Vec::new(),
    }
}

fn option_values(options: &[SessionConfigOption]) -> Vec<(String, String)> {
    options
        .iter()
        .map(|option| {
            let value = serde_json::to_value(option).unwrap();
            (
                option.id.0.to_string(),
                value["currentValue"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

#[test]
fn the_session_opens_once_pi_said_its_state_models_levels_and_commands() {
    let mut pi = pi();
    let begun = pi.begin();
    let kinds: Vec<&str> = begun
        .send
        .iter()
        .map(|command| command["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "get_state",
            "get_available_models",
            "get_available_thinking_levels",
            "get_commands"
        ]
    );
    let ids: Vec<Value> = begun
        .send
        .iter()
        .map(|command| command["id"].clone())
        .collect();
    pi.message(&ok(&ids[1], json!({ "models": [] })));
    pi.message(&ok(&ids[2], json!({ "levels": ["off"] })));
    pi.message(&ok(&ids[3], json!({ "commands": [] })));
    let step = pi.message(&ok(
        &ids[0],
        json!({ "sessionId": "s1", "sessionName": "Named" }),
    ));
    let Some(Ok(ready)) = step.opened.clone() else {
        panic!("not open: {step:?}");
    };
    assert_eq!(ready.id, "s1");
    assert!(
        ready.config_options.is_empty(),
        "no model to pick, and one level is no choice"
    );
    assert_eq!(
        step.events[0],
        AgentEvent::Titled {
            title: "Named".into(),
            by_user: true
        },
        "Pi's session name is one the user gave"
    );
}

#[test]
fn a_session_pi_cannot_say_does_not_open() {
    let mut pi = pi();
    let begun = pi.begin();
    let step = pi.message(&refused(&begun.send[0]["id"], "broken"));
    assert!(matches!(step.opened, Some(Err(_))));
}

#[test]
fn the_model_and_the_thinking_level_are_offered_as_config_options() {
    let pi = opened();
    assert_eq!(
        option_values(&pi.config_options()),
        [
            ("model".to_string(), "p/one".to_string()),
            ("thought_level".to_string(), "medium".to_string()),
        ]
    );
}

#[test]
fn a_prompt_is_taken_when_pi_accepts_it_and_ends_after_its_usage_is_read() {
    let mut pi = opened();
    let sent = pi.command(prompt("hi"));
    assert_eq!(sent.send[0]["type"], "prompt");
    assert_eq!(sent.send[0]["message"], "hi");
    let accepted = pi.message(&ok(
        &sent.send[0]["id"],
        json!({ "disposition": "started" }),
    ));
    assert_eq!(
        accepted.events,
        [AgentEvent::Taken {
            id: PromptId("p1".into())
        }]
    );
    let settled = pi.message(&json!({ "type": "agent_settled", "aborted": false }));
    assert!(settled.events.is_empty(), "the usage comes first");
    assert_eq!(settled.send[0]["type"], "get_session_stats");
    let stats = pi.message(&ok(
        &settled.send[0]["id"],
        json!({ "cost": 0.5, "contextUsage": { "tokens": 10, "contextWindow": 100 } }),
    ));
    assert_eq!(
        stats.events,
        [
            update(
                SessionId::new("s1"),
                SessionUpdate::UsageUpdate(UsageUpdate::new(10, 100).cost(Cost::new(0.5, "USD")))
            ),
            AgentEvent::TurnEnded {
                stop: StopReason::EndTurn
            },
        ]
    );
}

#[test]
fn a_prompt_an_extension_handles_ends_its_turn_at_once() {
    let mut pi = opened();
    let sent = pi.command(prompt("/mine"));
    let handled = pi.message(&ok(
        &sent.send[0]["id"],
        json!({ "disposition": "handled" }),
    ));
    assert_eq!(
        handled.events[1],
        AgentEvent::TurnEnded {
            stop: StopReason::EndTurn
        }
    );
}

#[test]
fn a_prompt_pi_rejects_fails_its_turn() {
    let mut pi = opened();
    let sent = pi.command(prompt("hi"));
    let rejected = pi.message(&refused(&sent.send[0]["id"], "No model selected"));
    assert_eq!(
        rejected.events,
        [AgentEvent::TurnFailed {
            error: "No model selected".into()
        }]
    );
}

#[test]
fn a_turn_whose_last_message_failed_fails_with_its_error() {
    let mut pi = opened();
    let sent = pi.command(prompt("hi"));
    pi.message(&ok(
        &sent.send[0]["id"],
        json!({ "disposition": "started" }),
    ));
    pi.message(&json!({ "type": "message_end", "message": {
        "role": "assistant", "content": [], "stopReason": "error", "errorMessage": "429 rate limited",
    } }));
    let settled = pi.message(&json!({ "type": "agent_settled", "aborted": false }));
    let ended = pi.message(&refused(&settled.send[0]["id"], "no stats"));
    assert_eq!(
        ended.events,
        [AgentEvent::TurnFailed {
            error: "429 rate limited".into()
        }]
    );
}

#[test]
fn an_interrupt_aborts_the_turn_and_it_ends_cancelled() {
    let mut pi = opened();
    let sent = pi.command(prompt("hi"));
    pi.message(&ok(
        &sent.send[0]["id"],
        json!({ "disposition": "started" }),
    ));
    let interrupted = pi.command(AgentCommand::Interrupt);
    assert_eq!(interrupted.send[0]["type"], "abort");
    let settled = pi.message(&json!({ "type": "agent_settled", "aborted": true }));
    let ended = pi.message(&ok(&settled.send[0]["id"], json!({})));
    assert_eq!(
        ended.events,
        [AgentEvent::TurnEnded {
            stop: StopReason::Cancelled
        }]
    );
}

#[test]
fn nothing_is_aborted_between_turns() {
    let mut pi = opened();
    assert!(pi.command(AgentCommand::Interrupt).send.is_empty());
}

#[test]
fn compact_runs_pi_s_compaction_with_the_instructions_given() {
    let mut pi = opened();
    let sent = pi.command(prompt("/compact keep the plan"));
    assert_eq!(
        sent.send[0],
        json!({ "id": sent.send[0]["id"], "type": "compact", "customInstructions": "keep the plan" })
    );
    let failed = pi.message(&refused(&sent.send[0]["id"], "Nothing to compact"));
    assert_eq!(
        failed.events,
        [
            AgentEvent::Taken {
                id: PromptId("p1".into())
            },
            AgentEvent::TurnFailed {
                error: "Nothing to compact".into()
            }
        ]
    );
}

#[test]
fn a_word_that_only_starts_with_compact_is_a_prompt() {
    let mut pi = opened();
    let sent = pi.command(prompt("/compactness"));
    assert_eq!(sent.send[0]["type"], "prompt");
}

#[test]
fn compaction_is_offered_beside_pi_s_own_commands() {
    let names: Vec<String> = available(&[json!({ "name": "skill:explain", "description": "x" })])
        .into_iter()
        .map(|command| command.name)
        .collect();
    assert_eq!(names, ["compact", "skill:explain"]);
}

#[test]
fn a_linked_file_is_named_by_its_path_and_an_image_goes_as_an_image() {
    let prompt = vec![
        ContentBlock::from("look at".to_string()),
        ContentBlock::ResourceLink(crate::acp::v1::schema::ResourceLink::new(
            "a.rs",
            "file:///work/a.rs",
        )),
        ContentBlock::Image(crate::acp::v1::schema::ImageContent::new(
            "AAAA",
            "image/png",
        )),
    ];
    assert_eq!(message(&prompt), "look at\n/work/a.rs");
    assert_eq!(
        images(&prompt),
        [json!({ "type": "image", "data": "AAAA", "mimeType": "image/png" })]
    );
}

#[test]
fn the_permission_gate_asks_the_user_with_an_always_rule_and_relays_the_answer() {
    let mut pi = opened();
    let call = json!({ "toolCallId": "c1", "toolName": "bash", "input": { "command": "ls" } });
    let asked = pi.message(&json!({
        "type": "extension_ui_request", "id": "u1", "method": "confirm",
        "title": GATE_TITLE, "message": call.to_string(),
    }));
    let [AgentEvent::Asked { ask, question }] = asked.events.as_slice() else {
        panic!("one question: {asked:?}");
    };
    let Question::Permission {
        tool_call, rule, ..
    } = question
    else {
        panic!("a permission");
    };
    assert_eq!(tool_call.tool_call_id.0.as_ref(), "c1");
    assert_eq!(rule.as_deref(), Some("bash(ls)"));
    let answered = pi.command(AgentCommand::Answer {
        ask: ask.clone(),
        answer: Answer::Selected {
            option: "allow-always".into(),
        },
    });
    assert_eq!(
        answered.send,
        [json!({ "type": "extension_ui_response", "id": "u1", "confirmed": true })]
    );
}

#[test]
fn a_rejected_or_withdrawn_gate_does_not_let_the_call_run() {
    let mut pi = opened();
    for (id, answer, reply) in [
        (
            "u1",
            Answer::Selected {
                option: "reject".into(),
            },
            json!({ "type": "extension_ui_response", "id": "u1", "confirmed": false }),
        ),
        (
            "u2",
            Answer::Cancelled,
            json!({ "type": "extension_ui_response", "id": "u2", "cancelled": true }),
        ),
    ] {
        pi.message(&json!({
            "type": "extension_ui_request", "id": id, "method": "confirm",
            "title": GATE_TITLE, "message": "{}",
        }));
        let answered = pi.command(AgentCommand::Answer {
            ask: AskId(format!("ui-{id}")),
            answer,
        });
        assert_eq!(answered.send, [reply]);
    }
}

#[test]
fn an_extension_s_select_and_text_input_are_answered_by_the_user() {
    let mut pi = opened();
    let asked = pi.message(&json!({
        "type": "extension_ui_request", "id": "u1", "method": "select",
        "title": "Pick", "options": ["A", "B"],
    }));
    assert!(matches!(
        asked.events.as_slice(),
        [AgentEvent::Asked {
            question: Question::Choice { .. },
            ..
        }]
    ));
    let answered = pi.command(AgentCommand::Answer {
        ask: AskId("ui-u1".into()),
        answer: Answer::Chosen {
            answers: vec![vec!["B".into()]],
        },
    });
    assert_eq!(
        answered.send,
        [json!({ "type": "extension_ui_response", "id": "u1", "value": "B" })]
    );
    let input = pi.message(&json!({
        "type": "extension_ui_request", "id": "u2", "method": "input", "title": "Name?",
    }));
    assert!(input.send.is_empty());
    assert_eq!(input.events.len(), 1);
    let answered = pi.command(AgentCommand::Answer {
        ask: AskId("ui-u2".into()),
        answer: Answer::Chosen {
            answers: vec![vec!["Alice".into()]],
        },
    });
    assert_eq!(
        answered.send,
        [json!({ "type": "extension_ui_response", "id": "u2", "value": "Alice" })]
    );
}

#[test]
fn a_new_model_is_answered_with_the_thinking_levels_it_takes() {
    let mut pi = opened();
    let set = pi.command(AgentCommand::SetConfigOption {
        change: ChangeId(7),
        config: MODEL.into(),
        value: "p/two".into(),
    });
    assert_eq!(
        set.send[0],
        json!({ "id": set.send[0]["id"], "type": "set_model", "provider": "p", "modelId": "two" })
    );
    let quiet = pi.message(&json!({ "type": "thinking_level_changed", "level": "off" }));
    assert!(quiet.events.is_empty(), "told in the change's answer");
    let model = pi.message(&ok(
        &set.send[0]["id"],
        json!({ "provider": "p", "id": "two", "name": "Two" }),
    ));
    assert_eq!(model.send[0]["type"], "get_available_thinking_levels");
    let levels = pi.message(&ok(&model.send[0]["id"], json!({ "levels": ["off"] })));
    let [AgentEvent::ConfigOptions { options, change }] = levels.events.as_slice() else {
        panic!("the options: {levels:?}");
    };
    assert_eq!(*change, Some(ChangeId(7)));
    assert_eq!(
        option_values(options),
        [("model".to_string(), "p/two".to_string())],
        "a model that does not think offers no thinking level"
    );
}

#[test]
fn a_thinking_level_pi_refuses_is_refused() {
    let mut pi = opened();
    let set = pi.command(AgentCommand::SetConfigOption {
        change: ChangeId(1),
        config: THOUGHT_LEVEL.into(),
        value: "high".into(),
    });
    let answer = pi.message(&refused(&set.send[0]["id"], "nope"));
    assert_eq!(
        answer.events,
        [AgentEvent::ConfigRefused {
            change: ChangeId(1),
            error: "nope".into()
        }]
    );
}

#[test]
fn a_thinking_level_pi_changes_on_its_own_is_told() {
    let mut pi = opened();
    let changed = pi.message(&json!({ "type": "thinking_level_changed", "level": "high" }));
    let [
        AgentEvent::ConfigOptions {
            options,
            change: None,
        },
    ] = changed.events.as_slice()
    else {
        panic!("told: {changed:?}");
    };
    assert_eq!(option_values(options)[1].1, "high");
}

#[test]
fn pi_ending_during_a_turn_ends_it() {
    let mut pi = opened();
    let sent = pi.command(prompt("hi"));
    pi.message(&ok(
        &sent.send[0]["id"],
        json!({ "disposition": "started" }),
    ));
    assert_eq!(pi.exited().events, [AgentEvent::Exited]);
    let after = pi.command(prompt("again"));
    assert!(matches!(
        after.events.as_slice(),
        [AgentEvent::TurnFailed { .. }]
    ));
}

fn shown(fields: &ToolCallUpdateFields) -> Option<String> {
    let content = serde_json::to_value(fields).unwrap()["content"].clone();
    content[0]["content"]["text"].as_str().map(str::to_string)
}

#[test]
fn a_failed_command_shows_its_output_and_another_failed_tool_its_reason() {
    let result = |text: &str| json!({ "content": [{ "type": "text", "text": text }] });
    let command = ended("bash", &json!({}), &result("boom"), true);
    assert_eq!(shown(&command).as_deref(), Some("```console\nboom\n```"));
    let edit = ended("edit", &json!({}), &result("No match"), true);
    assert_eq!(shown(&edit).as_deref(), Some("No match"));
}

#[test]
fn a_change_to_a_file_that_went_through_keeps_its_diff() {
    let result = json!({ "content": [{ "type": "text", "text": "Successfully replaced" }] });
    assert_eq!(shown(&ended("edit", &json!({}), &result, false)), None);
}

#[test]
fn a_free_text_dialog_is_a_question_instead_of_being_cancelled() {
    let mut pi = Pi::new(SessionId::new("s"), "/work".into());
    let step = pi.message(&json!({ "type": "extension_ui_request", "id": "name", "method": "input", "title": "Name?" }));
    assert!(step.send.is_empty());
    assert!(
        matches!(&step.events[..], [AgentEvent::Asked { question: Question::Choice { questions, .. }, .. }] if questions[0].options.is_empty())
    );
}

#[test]
fn a_prompt_s_context_is_not_sent_as_pi_would_replay_it_as_the_user_s() {
    let mut pi = opened();
    let sent = pi.command(AgentCommand::Prompt {
        id: PromptId("p1".into()),
        prompt: vec![ContentBlock::from("hi".to_string())],
        context: vec!["Plan first.".into()],
    });
    assert_eq!(sent.send[0]["message"], "hi");
}
