use super::*;
use pretty_assertions::assert_eq;

fn claude() -> Claude {
    Claude::new(SessionId::new("s"), PathBuf::from("/work"))
}

fn prompt(claude: &mut Claude, id: &str, text: &str) -> Vec<ToClaude> {
    claude.command(AgentCommand::Prompt {
        id: PromptId(id.into()),
        prompt: vec![ContentBlock::from(text.to_string())],
    })
}

fn updates(events: &[AgentEvent]) -> Vec<(String, SessionUpdate)> {
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::Update { session, update } => Some((session.0.to_string(), update.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn a_prompt_is_written_as_a_user_message_under_its_id() {
    let mut claude = claude();
    assert_eq!(
        prompt(&mut claude, "p1", "fix it"),
        [ToClaude::Write(json!({
            "type": "user",
            "message": { "role": "user", "content": [{ "type": "text", "text": "fix it" }] },
            "parent_tool_use_id": null,
            "uuid": "p1",
        }))]
    );
}

#[test]
fn an_image_in_a_prompt_goes_as_a_base64_image_block() {
    let mut claude = claude();
    let written = claude.command(AgentCommand::Prompt {
        id: PromptId("p1".into()),
        prompt: vec![ContentBlock::Image(
            crate::acp::v1::schema::ImageContent::new("iVBOR", "image/png"),
        )],
    });
    let ToClaude::Write(message) = &written[0] else {
        panic!("written")
    };
    assert_eq!(
        message["message"]["content"][0],
        json!({ "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "iVBOR" } })
    );
}

#[test]
fn claude_code_starting_the_prompt_is_the_prompt_taken() {
    let mut claude = claude();
    prompt(&mut claude, "p1", "hi");
    let events = claude.message(&json!({
        "type": "command_lifecycle", "command_uuid": "p1", "state": "started",
    }));
    assert_eq!(
        events,
        [AgentEvent::Taken {
            id: PromptId("p1".into())
        }]
    );
    let replay = claude.message(&json!({
        "type": "user", "isReplay": true, "uuid": "p1",
        "message": { "role": "user", "content": [{ "type": "text", "text": "hi" }] },
    }));
    assert!(replay.is_empty(), "a prompt is taken once");
}

#[test]
fn the_replayed_user_message_is_the_prompt_taken_when_it_comes_first() {
    let mut claude = claude();
    prompt(&mut claude, "p1", "hi");
    let events = claude.message(&json!({
        "type": "user", "isReplay": true, "uuid": "p1",
        "message": { "role": "user", "content": [{ "type": "text", "text": "hi" }] },
    }));
    assert_eq!(
        events,
        [AgentEvent::Taken {
            id: PromptId("p1".into())
        }]
    );
}

#[test]
fn streamed_text_is_not_repeated_by_the_whole_message() {
    let mut claude = claude();
    let mut events = Vec::new();
    for message in [
        json!({ "type": "stream_event", "api_message_id": "m1", "parent_tool_use_id": null,
                "event": { "type": "message_start", "message": { "id": "m1", "usage": {} } } }),
        json!({ "type": "stream_event", "api_message_id": "m1", "parent_tool_use_id": null,
                "event": { "type": "content_block_delta", "delta": { "type": "text_delta", "text": "pong" } } }),
        json!({ "type": "assistant", "parent_tool_use_id": null,
                "message": { "id": "m1", "content": [{ "type": "text", "text": "pong" }] } }),
    ] {
        events.extend(claude.message(&message));
    }
    assert_eq!(
        updates(&events),
        [("s".into(), message_chunk("m1", "pong"))]
    );
}

#[test]
fn without_stream_events_the_whole_message_says_the_text() {
    let mut claude = claude();
    let events = claude.message(&json!({ "type": "assistant", "parent_tool_use_id": null,
        "message": { "id": "m1", "content": [
            { "type": "thinking", "thinking": "hmm" },
            { "type": "text", "text": "pong" },
        ] } }));
    assert_eq!(
        updates(&events),
        [
            ("s".into(), thought_chunk("m1", "hmm")),
            ("s".into(), message_chunk("m1", "pong")),
        ]
    );
}

#[test]
fn a_thinking_tally_without_text_is_no_thought_and_goes_with_the_turn_s_usage() {
    let mut claude = claude();
    claude.message(&json!({ "type": "stream_event", "api_message_id": "m1",
        "event": { "type": "message_start", "message": { "id": "m1", "usage": {} } } }));
    claude.message(&json!({ "type": "stream_event", "api_message_id": "m1",
        "event": { "type": "content_block_delta", "delta": { "type": "thinking_delta", "thinking": "" } } }));
    let tallied = claude.message(&json!({ "type": "stream_event", "api_message_id": "m1",
        "event": { "type": "message_delta", "usage": { "output_tokens": 30,
            "output_tokens_details": { "thinking_tokens": 12 } } } }));
    assert!(
        tallied.is_empty(),
        "a thought carries only what the agent wrote: {tallied:?}"
    );
    let ended = claude.message(&json!({
        "type": "result", "subtype": "success", "is_error": false, "stop_reason": "end_turn",
        "modelUsage": { "claude-opus-5-5": { "contextWindow": 1000000 } },
    }));
    let [(_, SessionUpdate::UsageUpdate(usage))] = &updates(&ended)[..] else {
        panic!("the turn's usage: {ended:?}")
    };
    assert_eq!(
        usage.meta.as_ref().unwrap()["acpAdapter"]["thinkingTokens"],
        12
    );
}

#[test]
fn a_turn_s_thinking_tokens_are_what_its_result_counts_when_it_counts_them() {
    let mut claude = claude();
    claude.message(&json!({ "type": "stream_event", "api_message_id": "m1",
        "event": { "type": "message_delta", "usage": { "output_tokens_details": { "thinking_tokens": 3 } } } }));
    let ended = claude.message(&json!({
        "type": "result", "subtype": "success", "is_error": false,
        "usage": { "output_tokens_details": { "thinking_tokens": 40 } },
        "modelUsage": { "claude-opus-5-5": { "contextWindow": 1000000 } },
    }));
    let [(_, SessionUpdate::UsageUpdate(usage))] = &updates(&ended)[..] else {
        panic!("the turn's usage: {ended:?}")
    };
    assert_eq!(
        usage.meta.as_ref().unwrap()["acpAdapter"]["thinkingTokens"],
        40
    );
}

#[test]
fn thinking_text_is_still_a_thought() {
    let mut claude = claude();
    claude.message(&json!({ "type": "stream_event", "api_message_id": "m1",
        "event": { "type": "message_start", "message": { "id": "m1", "usage": {} } } }));
    let thought = claude.message(&json!({ "type": "stream_event", "api_message_id": "m1",
        "event": { "type": "content_block_delta", "delta": { "type": "thinking_delta", "thinking": "Check the loop." } } }));
    assert_eq!(
        updates(&thought),
        [("s".into(), thought_chunk("m1", "Check the loop."))]
    );
}

#[test]
fn a_tool_use_is_a_tool_call_and_its_result_completes_it() {
    let mut claude = claude();
    let called = claude.message(&json!({ "type": "assistant", "parent_tool_use_id": null,
        "message": { "id": "m1", "content": [
            { "type": "tool_use", "id": "t1", "name": "Bash", "input": { "command": "ls" } },
        ] } }));
    let [(_, SessionUpdate::ToolCall(call))] = &updates(&called)[..] else {
        panic!("a tool call: {called:?}")
    };
    assert_eq!(call.tool_call_id.0.as_ref(), "t1");
    assert_eq!(call.kind, crate::acp::v1::schema::ToolKind::Execute);
    assert_eq!(call.status, ToolCallStatus::InProgress);

    let finished = claude.message(&json!({ "type": "user", "message": { "content": [
        { "type": "tool_result", "tool_use_id": "t1", "content": "a.rs", "is_error": false },
    ] } }));
    let [(_, SessionUpdate::ToolCallUpdate(update))] = &updates(&finished)[..] else {
        panic!("an update: {finished:?}")
    };
    assert_eq!(update.fields.status, Some(ToolCallStatus::Completed));
    assert_eq!(
        update.fields.content,
        Some(vec![
            ContentBlock::from("```console\na.rs\n```".to_string()).into()
        ]),
        "a command's output is shown as code"
    );
}

#[test]
fn a_failed_tool_result_fails_the_call() {
    let mut claude = claude();
    claude.message(
        &json!({ "type": "assistant", "message": { "id": "m1", "content": [
        { "type": "tool_use", "id": "t1", "name": "Read", "input": { "file_path": "/x" } },
    ] } }),
    );
    let finished = claude.message(&json!({ "type": "user", "message": { "content": [
        { "type": "tool_result", "tool_use_id": "t1", "content": "no such file", "is_error": true },
    ] } }));
    let [(_, SessionUpdate::ToolCallUpdate(update))] = &updates(&finished)[..] else {
        panic!("an update")
    };
    assert_eq!(update.fields.status, Some(ToolCallStatus::Failed));
}

#[test]
fn a_todo_list_is_a_plan() {
    let mut claude = claude();
    let events = claude.message(
        &json!({ "type": "assistant", "message": { "id": "m1", "content": [
        { "type": "tool_use", "id": "t1", "name": "TodoWrite", "input": { "todos": [
            { "content": "write the test", "status": "in_progress" },
        ] } },
    ] } }),
    );
    assert!(matches!(&updates(&events)[0].1, SessionUpdate::Plan(plan) if plan.entries.len() == 1));
}

#[test]
fn a_subagent_gets_a_child_session_its_messages_go_to() {
    let mut claude = claude();
    let started = claude.message(&json!({ "type": "assistant", "parent_tool_use_id": null,
        "message": { "id": "m1", "content": [
            { "type": "tool_use", "id": "task1", "name": "Task",
              "input": { "description": "Find the bug", "prompt": "look", "subagent_type": "Explore" } },
        ] } }));
    let announced = updates(&started);
    assert!(
        matches!(&announced[1], (parent, SessionUpdate::SubagentUpdate(update))
        if parent == "s" && update.session_id.0.as_ref() == "s/task1")
    );

    let inside = claude.message(&json!({ "type": "assistant", "parent_tool_use_id": "task1",
        "message": { "id": "m2", "content": [
            { "type": "tool_use", "id": "t2", "name": "Grep", "input": { "pattern": "bug" } },
        ] } }));
    assert_eq!(updates(&inside)[0].0, "s/task1");

    let ended = claude.message(&json!({ "type": "user", "message": { "content": [
        { "type": "tool_result", "tool_use_id": "task1", "content": "found it" },
    ] } }));
    assert!(updates(&ended).iter().any(|(session, update)| session == "s"
        && matches!(update, SessionUpdate::SubagentUpdate(update) if update.session_id.0.as_ref() == "s/task1")));
}

#[test]
fn a_permission_call_is_a_question_with_allow_always_and_reject() {
    let mut claude = claude();
    let events = claude.asked(
        AskId("ask-1".into()),
        PermissionCall {
            tool_name: "Bash".into(),
            input: json!({ "command": "rm -rf target" }),
            tool_use_id: Some("t1".into()),
        },
    );
    let [
        AgentEvent::Asked {
            question:
                Question::Permission {
                    options,
                    rule,
                    tool_call,
                    ..
                },
            ..
        },
    ] = &events[..]
    else {
        panic!("a permission question: {events:?}")
    };
    assert_eq!(tool_call.tool_call_id.0.as_ref(), "t1");
    assert_eq!(rule.as_deref(), Some("Bash(rm -rf target)"));
    let kinds: Vec<PermissionOptionKind> = options.iter().map(|option| option.kind).collect();
    assert_eq!(
        kinds,
        [
            PermissionOptionKind::AllowOnce,
            PermissionOptionKind::AllowAlways,
            PermissionOptionKind::RejectOnce
        ]
    );
}

#[test]
fn an_allow_lets_the_tool_run_with_its_input_and_a_reject_denies_it() {
    let mut claude = claude();
    let call = PermissionCall {
        tool_name: "Bash".into(),
        input: json!({ "command": "ls" }),
        tool_use_id: Some("t1".into()),
    };
    claude.asked(AskId("a".into()), call.clone());
    claude.asked(AskId("b".into()), call);
    assert_eq!(
        claude.command(AgentCommand::Answer {
            ask: AskId("a".into()),
            answer: Answer::Selected {
                option: "allow".into()
            },
        }),
        [ToClaude::Reply {
            ask: AskId("a".into()),
            reply: json!({ "behavior": "allow", "updatedInput": { "command": "ls" } }),
        }]
    );
    let rejected = claude.command(AgentCommand::Answer {
        ask: AskId("b".into()),
        answer: Answer::Selected {
            option: "reject".into(),
        },
    });
    assert!(
        matches!(&rejected[..], [ToClaude::Reply { reply, .. }] if reply["behavior"] == "deny")
    );
}

#[test]
fn a_question_with_options_is_a_choice_and_the_answers_go_back_in_its_input() {
    let mut claude = claude();
    let input = json!({ "questions": [{
        "question": "Which database?", "header": "Database", "multiSelect": false,
        "options": [{ "label": "Postgres", "description": "relational" }, { "label": "Redis" }],
    }] });
    let events = claude.asked(
        AskId("a".into()),
        PermissionCall {
            tool_name: "AskUserQuestion".into(),
            input: input.clone(),
            tool_use_id: Some("t1".into()),
        },
    );
    let [
        AgentEvent::Asked {
            question: Question::Choice { questions, .. },
            ..
        },
    ] = &events[..]
    else {
        panic!("a choice: {events:?}")
    };
    assert_eq!(questions[0].options[0].label, "Postgres");
    let replied = claude.command(AgentCommand::Answer {
        ask: AskId("a".into()),
        answer: Answer::Chosen {
            answers: vec![vec!["Redis".into()]],
        },
    });
    let [ToClaude::Reply { reply, .. }] = &replied[..] else {
        panic!("a reply")
    };
    assert_eq!(reply["behavior"], "allow");
    assert_eq!(
        reply["updatedInput"]["answers"],
        json!({ "Which database?": "Redis" })
    );
}

#[test]
fn a_result_ends_the_turn_with_its_stop_reason_and_tells_the_usage() {
    let mut claude = claude();
    claude.message(&json!({ "type": "stream_event", "api_message_id": "m1",
        "event": { "type": "message_start", "message": { "id": "m1", "usage": {
            "input_tokens": 2, "cache_creation_input_tokens": 100, "cache_read_input_tokens": 50, "output_tokens": 4 } } } }));
    let events = claude.message(&json!({
        "type": "result", "subtype": "success", "is_error": false, "stop_reason": "end_turn",
        "total_cost_usd": 0.25,
        "modelUsage": { "claude-opus-5-5": { "contextWindow": 1000000 } },
    }));
    assert_eq!(
        events,
        [
            AgentEvent::Update {
                session: SessionId::new("s"),
                update: SessionUpdate::UsageUpdate(
                    UsageUpdate::new(156, 1_000_000).cost(Cost::new(0.25, "USD"))
                ),
            },
            AgentEvent::TurnEnded {
                stop: StopReason::EndTurn
            },
        ]
    );
}

#[test]
fn an_error_result_fails_the_turn_with_what_went_wrong() {
    let mut claude = claude();
    let events = claude.message(&json!({
        "type": "result", "subtype": "error_during_execution", "is_error": true,
        "errors": ["API Error: overloaded"],
    }));
    assert_eq!(
        events,
        [AgentEvent::TurnFailed {
            error: "API Error: overloaded".into()
        }]
    );
}

#[test]
fn running_out_of_turns_is_the_max_turn_requests_stop_reason() {
    let mut claude = claude();
    let events = claude
        .message(&json!({ "type": "result", "subtype": "error_max_turns", "is_error": true }));
    assert_eq!(
        events,
        [AgentEvent::TurnEnded {
            stop: StopReason::MaxTurnRequests
        }]
    );
}

#[test]
fn the_slash_commands_claude_code_offers_are_the_available_commands() {
    let mut claude = claude();
    let events = claude.message(&json!({
        "type": "system", "subtype": "init", "slash_commands": ["review", "compact"],
    }));
    let [(_, SessionUpdate::AvailableCommandsUpdate(update))] = &updates(&events)[..] else {
        panic!("commands")
    };
    let names: Vec<&str> = update
        .available_commands
        .iter()
        .map(|command| command.name.as_str())
        .collect();
    assert_eq!(names, ["review", "compact"]);
}

#[test]
fn notices_and_status_messages_are_not_shown() {
    let mut claude = claude();
    for message in [
        json!({ "type": "system", "subtype": "status", "status": "requesting" }),
        json!({ "type": "system", "subtype": "hook_started", "hook_name": "SessionStart" }),
        json!({ "type": "rate_limit_event", "rate_limit_info": { "status": "allowed" } }),
        json!({ "type": "command_lifecycle", "command_uuid": "x", "state": "queued" }),
        json!({ "type": "keep_alive" }),
    ] {
        assert!(claude.message(&message).is_empty(), "{message}");
    }
}

#[test]
fn a_prompt_claude_code_never_took_is_written_again_to_the_next_claude_code() {
    let mut claude = claude();
    let written = prompt(&mut claude, "p1", "hi");
    assert!(claude.untaken());
    assert_eq!(claude.restarted(), written);
    claude
        .message(&json!({ "type": "command_lifecycle", "command_uuid": "p1", "state": "started" }));
    assert!(!claude.untaken());
    assert!(claude.restarted().is_empty());
}

#[test]
fn a_process_that_ends_between_turns_ends_nothing_the_session_waits_on() {
    let mut claude = claude();
    prompt(&mut claude, "p1", "hi");
    claude
        .message(&json!({ "type": "command_lifecycle", "command_uuid": "p1", "state": "started" }));
    claude.message(&json!({ "type": "result", "subtype": "success", "is_error": false }));
    assert!(claude.exited().is_empty());
}

#[test]
fn a_process_that_ends_during_a_turn_ends_the_turn() {
    let mut claude = claude();
    prompt(&mut claude, "p1", "hi");
    claude
        .message(&json!({ "type": "command_lifecycle", "command_uuid": "p1", "state": "started" }));
    assert_eq!(claude.exited(), [AgentEvent::Exited]);
}

#[test]
fn an_exit_forgets_what_was_pending_and_says_the_agent_is_gone() {
    let mut claude = claude();
    prompt(&mut claude, "p1", "hi");
    claude.asked(
        AskId("a".into()),
        PermissionCall {
            tool_name: "Bash".into(),
            input: json!({}),
            tool_use_id: None,
        },
    );
    assert_eq!(claude.exited(), [AgentEvent::Exited]);
    assert!(
        claude
            .command(AgentCommand::Answer {
                ask: AskId("a".into()),
                answer: Answer::Cancelled
            })
            .is_empty()
    );
    assert!(
        claude
            .message(
                &json!({ "type": "command_lifecycle", "command_uuid": "p1", "state": "started" })
            )
            .is_empty()
    );
}

// The signed-out shapes below are assumed; see `claude::auth`.

#[test]
fn a_turn_claude_code_could_not_run_signed_out_ends_needing_a_sign_in() {
    let mut claude = claude();
    prompt(&mut claude, "p1", "hi");
    claude
        .message(&json!({ "type": "command_lifecycle", "command_uuid": "p1", "state": "started" }));
    let advice = claude.message(&json!({ "type": "assistant", "parent_tool_use_id": null,
        "message": { "id": "m1", "model": "<synthetic>", "role": "assistant",
            "content": [{ "type": "text", "text": "Not logged in · Please run /login" }] } }));
    assert!(advice.is_empty(), "the terminal advice is not shown");
    let ended = claude.message(
        &json!({ "type": "result", "subtype": "success", "is_error": true,
        "result": "Not logged in · Please run /login", "errors": [] }),
    );
    assert_eq!(
        ended,
        [AgentEvent::SignInRequired {
            error: "Not logged in · Please run /login".into()
        }]
    );
}

#[test]
fn an_unauthorized_result_ends_the_turn_needing_a_sign_in() {
    let mut claude = claude();
    let ended = claude.message(
        &json!({ "type": "result", "subtype": "error_during_execution",
        "is_error": true, "api_error_status": 401, "errors": ["OAuth token has expired"] }),
    );
    assert_eq!(
        ended,
        [AgentEvent::SignInRequired {
            error: "OAuth token has expired".into()
        }]
    );
}

#[test]
fn every_chunk_names_its_message_and_thinking_is_a_message_of_its_own() {
    let mut claude = claude();
    let mut events = Vec::new();
    for message in [
        json!({ "type": "stream_event", "api_message_id": "m1",
                "event": { "type": "message_start", "message": { "id": "m1", "usage": {} } } }),
        json!({ "type": "stream_event", "api_message_id": "m1",
                "event": { "type": "content_block_delta", "delta": { "type": "thinking_delta", "thinking": "hmm" } } }),
        json!({ "type": "stream_event", "api_message_id": "m1",
                "event": { "type": "content_block_delta", "delta": { "type": "text_delta", "text": "pong" } } }),
        json!({ "type": "assistant", "message": { "id": "m2", "content": [{ "type": "text", "text": "whole" }] } }),
    ] {
        events.extend(claude.message(&message));
    }
    let ids: Vec<Option<String>> = updates(&events)
        .into_iter()
        .map(|(_, update)| match update {
            SessionUpdate::AgentMessageChunk(chunk) | SessionUpdate::AgentThoughtChunk(chunk) => {
                chunk.message_id.map(|id| id.0.to_string())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        ids,
        [
            Some("m1/thinking".to_string()),
            Some("m1".to_string()),
            Some("m2".to_string())
        ]
    );
}

#[test]
fn the_commands_claude_code_describes_are_offered_with_their_descriptions_and_input() {
    let mut claude = claude();
    let events = claude.message(&json!({
        "type": "system", "subtype": "commands_changed", "commands": [
            { "name": "compact", "description": "Free up context", "argumentHint": "<instructions>", "builtin": true },
            { "name": "ai-memory", "description": "Read and write the notebook", "argumentHint": "", "descriptionEnding": " (user)" },
            { "name": "pdf-viewer:open", "description": "Open a PDF", "plugin": "pdf-viewer" },
        ],
    }));
    let [(_, SessionUpdate::AvailableCommandsUpdate(update))] = &updates(&events)[..] else {
        panic!("commands: {events:?}")
    };
    let commands = serde_json::to_value(&update.available_commands).unwrap();
    assert_eq!(commands[0]["name"], "compact");
    assert_eq!(commands[0]["description"], "Free up context");
    assert_eq!(commands[0]["input"]["hint"], "<instructions>");
    assert_eq!(commands[1]["name"], "ai-memory");
    assert!(
        commands[1].get("input").is_none_or(Value::is_null),
        "no hint, no input"
    );
    assert_eq!(commands[2]["name"], "pdf-viewer:open");
}

fn written_text(written: &[ToClaude]) -> Vec<Value> {
    let ToClaude::Write(message) = &written[0] else {
        panic!("written")
    };
    message["message"]["content"].as_array().unwrap().clone()
}

#[test]
fn a_linked_file_is_mentioned_the_way_claude_code_mentions_files() {
    let mut claude = claude();
    let written = claude.command(AgentCommand::Prompt {
        id: PromptId("p1".into()),
        prompt: vec![
            ContentBlock::from("look at".to_string()),
            ContentBlock::ResourceLink(crate::acp::v1::schema::ResourceLink::new(
                "main.rs",
                "file:///work/src/main.rs",
            )),
            ContentBlock::ResourceLink(crate::acp::v1::schema::ResourceLink::new(
                "notes",
                "file:///work/my%20notes.md",
            )),
        ],
    });
    let content = written_text(&written);
    assert_eq!(
        content[1],
        json!({ "type": "text", "text": "@/work/src/main.rs" })
    );
    assert_eq!(
        content[2],
        json!({ "type": "text", "text": "@\"/work/my notes.md\"" }),
        "a path with a space is quoted, as Claude Code's own mentions are"
    );
}

#[test]
fn a_link_that_is_not_a_file_is_written_as_a_link() {
    let mut claude = claude();
    let written = claude.command(AgentCommand::Prompt {
        id: PromptId("p1".into()),
        prompt: vec![ContentBlock::ResourceLink(
            crate::acp::v1::schema::ResourceLink::new("spec", "https://example.com/spec"),
        )],
    });
    assert_eq!(
        written_text(&written)[0],
        json!({ "type": "text", "text": "[spec](https://example.com/spec)" })
    );
}

#[test]
fn an_embedded_file_goes_as_its_text_under_its_path() {
    let mut claude = claude();
    let written = claude.command(AgentCommand::Prompt {
        id: PromptId("p1".into()),
        prompt: vec![ContentBlock::Resource(
            crate::acp::v1::schema::EmbeddedResource::new(
                EmbeddedResourceResource::TextResourceContents(
                    crate::acp::v1::schema::TextResourceContents::new(
                        "fn main() {}",
                        "file:///work/src/main.rs",
                    ),
                ),
            ),
        )],
    });
    assert_eq!(
        written_text(&written)[0],
        json!({ "type": "text", "text": "<context ref=\"/work/src/main.rs\">\nfn main() {}\n</context>" })
    );
}

#[test]
fn a_question_s_tool_call_is_titled_by_the_question() {
    let mut claude = claude();
    let events = claude.message(
        &json!({ "type": "assistant", "message": { "id": "m1", "content": [
        { "type": "tool_use", "id": "t1", "name": "AskUserQuestion", "input": { "questions": [
            { "question": "Which database?", "header": "Database", "multiSelect": false,
              "options": [{ "label": "Postgres" }, { "label": "Redis" }] },
        ] } },
    ] } }),
    );
    let [(_, SessionUpdate::ToolCall(call))] = &updates(&events)[..] else {
        panic!("a tool call: {events:?}")
    };
    assert_eq!(call.title, "Which database?");
    assert_eq!(
        call.raw_input.as_ref().unwrap()["questions"][0]["question"],
        "Which database?"
    );
}

#[test]
fn the_answer_to_a_question_is_its_result_in_a_structured_form() {
    let mut claude = claude();
    let input = json!({ "questions": [
        { "question": "Which database?", "multiSelect": false,
          "options": [{ "label": "Postgres" }, { "label": "Redis" }] },
        { "question": "Anything else?", "multiSelect": false, "options": [{ "label": "No" }] },
    ] });
    claude.message(
        &json!({ "type": "assistant", "message": { "id": "m1", "content": [
        { "type": "tool_use", "id": "t1", "name": "AskUserQuestion", "input": input },
    ] } }),
    );
    claude.asked(
        AskId("a".into()),
        PermissionCall {
            tool_name: "AskUserQuestion".into(),
            input,
            tool_use_id: Some("t1".into()),
        },
    );
    claude.command(AgentCommand::Answer {
        ask: AskId("a".into()),
        answer: Answer::Chosen {
            answers: vec![vec!["Redis".into()], vec!["Use SQLite for tests".into()]],
        },
    });
    let finished = claude.message(&json!({ "type": "user", "message": { "content": [
        { "type": "tool_result", "tool_use_id": "t1",
          "content": "User has answered your questions: \"Which database?\"=\"Redis\"" },
    ] } }));
    let [(_, SessionUpdate::ToolCallUpdate(update))] = &updates(&finished)[..] else {
        panic!("an update: {finished:?}")
    };
    assert_eq!(
        update.fields.raw_output,
        Some(json!({ "answers": [
            { "question": "Which database?", "chosen": ["Redis"] },
            { "question": "Anything else?", "chosen": [], "text": "Use SQLite for tests" },
        ] }))
    );
    assert_eq!(
        update.fields.content,
        Some(vec![
            ContentBlock::from(
                "Which database? → Redis\nAnything else? → Use SQLite for tests".to_string()
            )
            .into()
        ])
    );
}

#[test]
fn a_tool_call_says_when_it_started_and_ended_from_claude_code_s_timestamps() {
    let mut claude = claude();
    let called = claude.message(
        &json!({ "type": "assistant", "timestamp": "2026-12-05T16:53:49.033Z",
        "message": { "id": "m1", "content": [
            { "type": "tool_use", "id": "t1", "name": "Bash", "input": { "command": "ls" } },
        ] } }),
    );
    let [(_, SessionUpdate::ToolCall(call))] = &updates(&called)[..] else {
        panic!("a tool call")
    };
    assert_eq!(
        call.meta.as_ref().unwrap()["acpAdapter"],
        json!({ "startedAt": 1_796_489_629_033_u64 })
    );
    let finished = claude.message(
        &json!({ "type": "user", "timestamp": "2026-12-05T16:53:51.500Z",
        "message": { "content": [
            { "type": "tool_result", "tool_use_id": "t1", "content": "a.rs" },
        ] } }),
    );
    let [(_, SessionUpdate::ToolCallUpdate(update))] = &updates(&finished)[..] else {
        panic!("an update")
    };
    assert_eq!(
        update.meta.as_ref().unwrap()["acpAdapter"],
        json!({ "startedAt": 1_796_489_629_033_u64, "endedAt": 1_796_489_631_500_u64 })
    );
}

#[test]
fn without_a_timestamp_a_tool_call_is_timed_by_the_clock() {
    let mut claude = Claude::with_clock(SessionId::new("s"), PathBuf::from("/work"), || 42);
    let called = claude.message(
        &json!({ "type": "assistant", "message": { "id": "m1", "content": [
        { "type": "tool_use", "id": "t1", "name": "Bash", "input": { "command": "ls" } },
    ] } }),
    );
    let [(_, SessionUpdate::ToolCall(call))] = &updates(&called)[..] else {
        panic!("a tool call")
    };
    assert_eq!(call.meta.as_ref().unwrap()["acpAdapter"]["startedAt"], 42);
}

#[test]
fn a_timestamp_is_read_as_milliseconds_since_the_epoch() {
    assert_eq!(millis("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(millis("2000-03-01T00:00:01.5Z"), Some(951_868_801_500));
    assert_eq!(millis("2026-12-05T16:53:49.033Z"), Some(1_796_489_629_033));
    assert_eq!(millis("not a time"), None);
}

#[test]
fn a_command_init_lists_bare_keeps_the_description_known_before_claude_code_ran() {
    let mut claude = claude();
    claude.knows(vec![
        AvailableCommand::new("compact", "Free up context").input(Some(
            AvailableCommandInput::Unstructured(UnstructuredCommandInput::new("<instructions>")),
        )),
    ]);
    let events = claude.message(&json!({
        "type": "system", "subtype": "init", "slash_commands": ["compact", "deploy"],
    }));
    let [(_, SessionUpdate::AvailableCommandsUpdate(update))] = &updates(&events)[..] else {
        panic!("{events:?}");
    };
    assert_eq!(update.available_commands[0].description, "Free up context");
    assert!(update.available_commands[0].input.is_some());
    assert_eq!(update.available_commands[1].name, "deploy");
    assert_eq!(update.available_commands[1].description, "");
}
