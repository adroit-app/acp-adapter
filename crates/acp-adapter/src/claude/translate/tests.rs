use super::*;
use crate::mcp::{McpAnswer, McpAsk, McpChange};
use pretty_assertions::assert_eq;

fn claude() -> Claude {
    Claude::new(SessionId::new("s"), PathBuf::from("/work"))
}

fn prompt(claude: &mut Claude, id: &str, text: &str) -> Vec<ToClaude> {
    claude.command(AgentCommand::Prompt {
        id: PromptId(id.into()),
        prompt: vec![ContentBlock::from(text.to_string())],
        context: Vec::new(),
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
fn a_prompt_s_context_follows_its_content_as_system_reminders_in_the_same_message() {
    let mut claude = claude();
    let written = claude.command(AgentCommand::Prompt {
        id: PromptId("p1".into()),
        prompt: vec![ContentBlock::from("fix it".to_string())],
        context: vec!["The timeline is empty.".into(), "Name: work".into()],
    });
    assert_eq!(
        written_text(&written),
        [
            json!({ "type": "text", "text": "fix it" }),
            json!({ "type": "text", "text": "<system-reminder>\nThe timeline is empty.\n</system-reminder>" }),
            json!({ "type": "text", "text": "<system-reminder>\nName: work\n</system-reminder>" }),
        ]
    );
}

#[test]
fn a_prompt_delivered_during_a_turn_takes_its_context_too() {
    let mut claude = claude();
    let written = claude.command(AgentCommand::Deliver {
        id: PromptId("p2".into()),
        prompt: vec![ContentBlock::from("also".to_string())],
        delivery: Delivery::Next,
        context: vec!["Plan first.".into()],
    });
    assert_eq!(
        written_text(&written)[1],
        json!({ "type": "text", "text": "<system-reminder>\nPlan first.\n</system-reminder>" })
    );
}

#[test]
fn a_prompt_s_context_is_not_replayed_as_the_user_s_words() {
    let mut claude = claude();
    let written = claude.command(AgentCommand::Prompt {
        id: PromptId("u1".into()),
        prompt: vec![ContentBlock::from("fix it".to_string())],
        context: vec!["The timeline is empty.".into()],
    });
    let ToClaude::Write(message) = &written[0] else {
        panic!("written")
    };
    let history = crate::claude::transcript::read(
        &SessionId::new("s"),
        std::path::Path::new("/work"),
        &message.to_string(),
    );
    let said: Vec<_> = history
        .updates()
        .filter_map(|(_, update)| match update {
            SessionUpdate::UserMessageChunk(chunk) => Some(chunk.content.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(said, [ContentBlock::from("fix it".to_string())]);
}

#[test]
fn an_image_in_a_prompt_goes_as_a_base64_image_block() {
    let mut claude = claude();
    let written = claude.command(AgentCommand::Prompt {
        id: PromptId("p1".into()),
        prompt: vec![ContentBlock::Image(
            crate::acp::v1::schema::ImageContent::new("iVBOR", "image/png"),
        )],
        context: Vec::new(),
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

/// The Agent tool use `id`, which runs its subagent in the background when
/// `background` is set.
fn agent_use(id: &str, background: bool) -> Value {
    let mut input = json!({ "description": "Wait and say hello", "prompt": "sleep 10; echo HELLO",
        "subagent_type": "general-purpose" });
    if background {
        input["run_in_background"] = json!(true);
    }
    json!({ "type": "assistant", "parent_tool_use_id": null,
        "message": { "id": "m1", "content": [
            { "type": "tool_use", "id": id, "name": "Agent", "input": input },
        ] } })
}

fn tool_result(id: &str) -> Value {
    json!({
        "type": "user",
        "parent_tool_use_id": null,
        "message": { "role": "user", "content": [
            { "type": "tool_result", "tool_use_id": id, "content": "ok" },
        ] },
    })
}

/// The result Claude Code gives the moment it launched the background
/// subagent of `id` as task `task`.
fn launched(id: &str, task: &str) -> Value {
    json!({ "type": "user", "parent_tool_use_id": null,
        "message": { "role": "user", "content": [
            { "type": "tool_result", "tool_use_id": id,
              "content": [{ "type": "text", "text": "Async agent launched successfully." }] },
        ] },
        "tool_use_result": { "isAsync": true, "status": "async_launched", "agentId": task } })
}

fn task_started(task: &str, id: &str, backgrounded: bool) -> Value {
    json!({ "type": "system", "subtype": "task_started", "task_id": task, "tool_use_id": id,
        "is_backgrounded": backgrounded, "task_type": "local_agent" })
}

fn task_notification(task: &str, id: Option<&str>, status: &str) -> Value {
    let mut notification = json!({ "type": "system", "subtype": "task_notification", "task_id": task, "status": status });
    if let Some(id) = id {
        notification["tool_use_id"] = json!(id);
    }
    notification
}

/// The task frame `frame`, told of the task's run `run`.
fn of_run(mut frame: Value, run: &str) -> Value {
    frame["run_id"] = json!(run);
    frame
}

/// The `task_updated` that tells the task `task` ended with `status`.
fn task_ended(task: &str, status: &str) -> Value {
    json!({ "type": "system", "subtype": "task_updated", "task_id": task,
        "patch": { "status": status, "end_time": 1 } })
}

/// The state each subagent update tells, with the session it is told in and
/// the subagent's own session.
fn subagent_states(events: &[AgentEvent]) -> Vec<(String, String, Value)> {
    updates(events)
        .into_iter()
        .filter_map(|(session, update)| match update {
            SessionUpdate::SubagentUpdate(update) => Some((
                session,
                update.session_id.0.to_string(),
                serde_json::to_value(&update).unwrap()["state"].clone(),
            )),
            _ => None,
        })
        .collect()
}

#[test]
fn a_subagent_launched_in_the_background_stays_running_after_its_launch_result() {
    let mut claude = claude();
    claude.message(&agent_use("a1", true));
    claude.message(&task_started("t1", "a1", true));
    let result = claude.message(&launched("a1", "t1"));
    assert!(
        matches!(&updates(&result)[..], [(_, SessionUpdate::ToolCallUpdate(update))]
            if update.fields.status == Some(ToolCallStatus::Completed)),
        "the tool call completes: {result:?}"
    );
    assert_eq!(subagent_states(&result), []);
}

#[test]
fn a_subagent_whose_launch_result_alone_says_it_went_to_the_background_stays_running() {
    let mut claude = claude();
    claude.message(&agent_use("a1", true));
    assert_eq!(subagent_states(&claude.message(&launched("a1", "t1"))), []);
    assert_eq!(
        subagent_states(&claude.message(&task_notification("t1", None, "completed"))),
        [(
            "s".into(),
            "s/a1".into(),
            json!({ "state": "idle", "stopReason": "end_turn" })
        )],
        "its task id names it when the notification has no tool use"
    );
}

#[test]
fn a_background_subagent_ends_when_its_task_notification_comes() {
    for (status, state) in [
        (
            "completed",
            json!({ "state": "idle", "stopReason": "end_turn" }),
        ),
        (
            "stopped",
            json!({ "state": "idle", "stopReason": "cancelled" }),
        ),
        (
            "killed",
            json!({ "state": "idle", "stopReason": "cancelled" }),
        ),
        ("failed", json!({ "state": "idle" })),
    ] {
        let mut claude = claude();
        claude.message(&agent_use("a1", true));
        claude.message(&task_started("t1", "a1", true));
        claude.message(&launched("a1", "t1"));
        let ended = claude.message(&task_notification("t1", Some("a1"), status));
        assert_eq!(
            subagent_states(&ended),
            [("s".into(), "s/a1".into(), state)],
            "{status}"
        );
        assert_eq!(
            subagent_states(&claude.message(&task_notification("t1", Some("a1"), status))),
            [],
            "{status}: an ended subagent ends once"
        );
    }
}

#[test]
fn a_background_subagent_ends_when_claude_code_wrote_its_task_ended() {
    let mut claude = claude();
    claude.message(&agent_use("a1", true));
    claude.message(&task_started("t1", "a1", true));
    claude.message(&launched("a1", "t1"));
    let mut notification = task_notification("t1", Some("a1"), "completed");
    notification["written_at"] = json!("2026-12-12T09:59:56.876Z");
    let ended = claude.message(&notification);
    let [(_, SessionUpdate::SubagentUpdate(update))] = &updates(&ended)[..] else {
        panic!("the subagent's end: {ended:?}")
    };
    assert_eq!(
        serde_json::to_value(update).unwrap()["_meta"]["acpAdapter"]["endedAt"],
        1_797_069_596_876_u64
    );
}

#[test]
fn a_background_subagent_that_starts_again_runs_until_its_next_notification() {
    let mut claude = claude();
    claude.message(&agent_use("a1", true));
    claude.message(&task_started("t1", "a1", true));
    claude.message(&launched("a1", "t1"));
    claude.message(&task_notification("t1", Some("a1"), "completed"));
    assert_eq!(
        subagent_states(&claude.message(&task_started("t1", "a1", true))),
        [("s".into(), "s/a1".into(), json!({ "state": "running" }))]
    );
    assert_eq!(
        subagent_states(&claude.message(&task_notification("t1", None, "completed"))),
        [(
            "s".into(),
            "s/a1".into(),
            json!({ "state": "idle", "stopReason": "end_turn" })
        )]
    );
}

#[test]
fn a_background_subagent_ends_when_its_task_update_says_the_task_ended() {
    for (status, state) in [
        (
            "completed",
            json!({ "state": "idle", "stopReason": "end_turn" }),
        ),
        (
            "killed",
            json!({ "state": "idle", "stopReason": "cancelled" }),
        ),
        ("failed", json!({ "state": "idle" })),
    ] {
        let mut claude = claude();
        claude.message(&agent_use("a1", true));
        claude.message(&of_run(task_started("t1", "a1", true), "r1"));
        claude.message(&launched("a1", "t1"));
        assert_eq!(
            subagent_states(&claude.message(&of_run(task_ended("t1", status), "r1"))),
            [("s".into(), "s/a1".into(), state)],
            "{status}"
        );
        assert_eq!(
            subagent_states(
                &claude.message(&of_run(task_notification("t1", Some("a1"), status), "r1"))
            ),
            [],
            "{status}: the notification that follows ends nothing more"
        );
    }
}

#[test]
fn a_task_started_again_for_a_run_that_ended_does_not_revive_the_subagent() {
    let mut claude = claude();
    claude.message(&agent_use("a1", true));
    claude.message(&of_run(task_started("t1", "a1", true), "r1"));
    claude.message(&launched("a1", "t1"));
    claude.message(&of_run(
        task_notification("t1", Some("a1"), "completed"),
        "r1",
    ));
    assert_eq!(
        subagent_states(&claude.message(&of_run(task_started("t1", "a1", true), "r1"))),
        []
    );
}

#[test]
fn late_frames_of_an_earlier_run_leave_the_run_that_follows_running() {
    let mut claude = claude();
    claude.message(&agent_use("a1", true));
    claude.message(&of_run(task_started("t1", "a1", true), "r1"));
    claude.message(&launched("a1", "t1"));
    claude.message(&of_run(task_ended("t1", "completed"), "r1"));
    assert_eq!(
        subagent_states(&claude.message(&of_run(task_started("t1", "a1", true), "r2"))),
        [("s".into(), "s/a1".into(), json!({ "state": "running" }))],
        "a resumed task opens a new run"
    );
    for late in [
        task_started("t1", "a1", true),
        task_ended("t1", "completed"),
        task_notification("t1", Some("a1"), "completed"),
    ] {
        assert_eq!(
            subagent_states(&claude.message(&of_run(late.clone(), "r1"))),
            [],
            "{late}"
        );
    }
    assert_eq!(
        subagent_states(&claude.message(&of_run(
            task_notification("t1", Some("a1"), "completed"),
            "r2"
        ))),
        [(
            "s".into(),
            "s/a1".into(),
            json!({ "state": "idle", "stopReason": "end_turn" })
        )]
    );
}

#[test]
fn a_foreground_subagent_moved_to_the_background_stays_running() {
    let mut claude = claude();
    claude.message(&agent_use("a1", false));
    claude.message(&task_started("t1", "a1", false));
    claude.message(
        &json!({ "type": "system", "subtype": "task_updated", "task_id": "t1",
        "patch": { "is_backgrounded": true } }),
    );
    let result = claude.message(&tool_result("a1"));
    assert_eq!(subagent_states(&result), []);
    assert_eq!(
        subagent_states(&claude.message(&task_notification("t1", Some("a1"), "completed"))),
        [(
            "s".into(),
            "s/a1".into(),
            json!({ "state": "idle", "stopReason": "end_turn" })
        )]
    );
}

#[test]
fn a_foreground_subagent_still_ends_with_its_result() {
    let mut claude = claude();
    claude.message(&agent_use("a1", false));
    claude.message(&task_started("t1", "a1", false));
    assert_eq!(
        subagent_states(&claude.message(&tool_result("a1"))),
        [(
            "s".into(),
            "s/a1".into(),
            json!({ "state": "idle", "stopReason": "end_turn" })
        )]
    );
    assert_eq!(
        subagent_states(&claude.message(&task_notification("t1", Some("a1"), "completed"))),
        [],
        "its task's notification ends nothing more"
    );
}

#[test]
fn a_background_subagent_still_running_when_claude_code_ends_is_cancelled() {
    let mut claude = claude();
    claude.message(&agent_use("a1", true));
    claude.message(&launched("a1", "t1"));
    assert_eq!(
        subagent_states(&claude.ended()),
        [(
            "s".into(),
            "s/a1".into(),
            json!({ "state": "idle", "stopReason": "cancelled" })
        )]
    );
    assert_eq!(subagent_states(&claude.ended()), []);
}

#[test]
fn a_task_notification_of_other_work_ends_no_subagent() {
    let mut claude = claude();
    claude.message(&agent_use("a1", true));
    claude.message(&launched("a1", "t1"));
    let shell = claude.message(&task_notification("b1", Some("bash1"), "completed"));
    assert_eq!(subagent_states(&shell), []);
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
    assert!(claude.between_turns_untaken());
    assert_eq!(claude.restarted(), written);
    claude
        .message(&json!({ "type": "command_lifecycle", "command_uuid": "p1", "state": "started" }));
    assert!(!claude.between_turns_untaken());
    assert!(claude.restarted().is_empty());
}

/// The control request asking Claude Code to give back `id`, written for a
/// withdrawal.
fn recall(claude: &mut Claude, id: &str) -> Value {
    let written = claude.command(AgentCommand::Withdraw {
        ids: vec![PromptId(id.into())],
    });
    let [ToClaude::Write(request)] = written.as_slice() else {
        panic!("one request: {written:?}")
    };
    assert_eq!(
        request["request"],
        json!({ "subtype": "cancel_async_message", "message_uuid": id })
    );
    request.clone()
}

fn recall_answer(request: &Value, answer: Value) -> Value {
    json!({ "type": "control_response", "response": {
        "subtype": "success", "request_id": request["request_id"], "response": answer,
    } })
}

fn read_context(claude: &mut Claude, read: u64) -> Value {
    let written = claude.command(AgentCommand::ReadContext { read: ReadId(read) });
    let [ToClaude::Write(request)] = written.as_slice() else {
        panic!("one request: {written:?}")
    };
    assert_eq!(
        request["request"],
        json!({ "subtype": "get_context_usage", "detail": "summary" })
    );
    request.clone()
}

#[test]
fn what_fills_the_context_window_answers_the_reading_that_asked() {
    let mut claude = claude();
    prompt(&mut claude, "p1", "hi");
    let first = read_context(&mut claude, 1);
    let second = read_context(&mut claude, 2);
    let answer = |used: u64| {
        json!({
            "categories": [{ "id": "messages", "name": "Messages", "tokens": used, "kind": "used" }],
            "totalTokens": used, "rawMaxTokens": 1000, "model": "claude-opus-5-5",
        })
    };
    for (request, read, used) in [(second, 2, 20), (first, 1, 10)] {
        let told = claude.message(&recall_answer(&request, answer(used)));
        let [
            AgentEvent::ContextRead {
                read: of,
                result: Ok(breakdown),
            },
        ] = told.as_slice()
        else {
            panic!("one reading: {told:?}")
        };
        assert_eq!(
            (*of, breakdown.used, breakdown.size),
            (ReadId(read), used, 1000)
        );
    }
}

#[test]
fn a_reading_claude_code_refuses_or_never_answers_fails() {
    let mut claude = claude();
    let refused = read_context(&mut claude, 1);
    let error = json!({ "type": "control_response", "response": {
        "subtype": "error", "request_id": refused["request_id"], "error": "unknown request",
    } });
    assert_eq!(
        claude.message(&error),
        [AgentEvent::ContextRead {
            read: ReadId(1),
            result: Err("unknown request".into()),
        }]
    );
    let garbled = read_context(&mut claude, 2);
    assert!(matches!(
        claude
            .message(&recall_answer(&garbled, json!({})))
            .as_slice(),
        [AgentEvent::ContextRead {
            read: ReadId(2),
            result: Err(_)
        }]
    ));
    read_context(&mut claude, 3);
    assert!(matches!(
        claude.ended().as_slice(),
        [AgentEvent::ContextRead {
            read: ReadId(3),
            result: Err(_)
        }]
    ));
}

#[test]
fn readings_taken_back_are_not_failed_by_the_process_that_ended() {
    let mut claude = claude();
    read_context(&mut claude, 2);
    read_context(&mut claude, 1);
    claude.command(AgentCommand::Mcp {
        read: ReadId(3),
        ask: McpAsk::List,
    });
    assert_eq!(
        claude.take_unread(),
        [
            AgentCommand::ReadContext { read: ReadId(1) },
            AgentCommand::ReadContext { read: ReadId(2) },
            AgentCommand::Mcp {
                read: ReadId(3),
                ask: McpAsk::List
            },
        ]
    );
    assert_eq!(claude.ended(), []);
}

fn change_mcp(server: &str, change: McpChange) -> AgentCommand {
    AgentCommand::Mcp {
        read: ReadId(1),
        ask: McpAsk::Change {
            server: server.into(),
            change,
        },
    }
}

#[test]
fn a_change_to_an_mcp_server_is_answered_once_claude_code_made_or_refused_it() {
    for (subtype, expected) in [
        ("success", Ok(McpAnswer::Changed { sign_in_url: None })),
        ("error", Err("ENOENT".to_string())),
    ] {
        let mut claude = claude();
        let written = claude.command(change_mcp("docs", McpChange::Reconnect));
        let [ToClaude::Write(request)] = written.as_slice() else {
            panic!("one request: {written:?}")
        };
        let answer = json!({ "type": "control_response", "response": {
            "subtype": subtype, "request_id": request["request_id"], "error": "ENOENT",
        } });
        assert_eq!(
            claude.message(&answer),
            [AgentEvent::McpAnswered {
                read: ReadId(1),
                result: expected,
            }]
        );
    }
}

#[test]
fn a_change_to_an_mcp_server_cut_off_fails_and_is_not_made_twice() {
    let mut claude = claude();
    claude.command(change_mcp("docs", McpChange::SignIn));
    assert_eq!(claude.take_unread(), []);
    assert!(matches!(
        claude.ended().as_slice(),
        [AgentEvent::McpAnswered {
            read: ReadId(1),
            result: Err(_)
        }]
    ));
}

#[test]
fn an_address_handed_over_is_answered_once_its_server_was_connected_with_it() {
    let mut claude = claude();
    claude.to_write();
    let written = claude.command(change_mcp(
        "docs",
        McpChange::FinishSignIn {
            callback_url: "http://localhost:1/callback?code=c".into(),
        },
    ));
    let [ToClaude::Write(handed)] = written.as_slice() else {
        panic!("one request: {written:?}")
    };
    assert_eq!(
        claude.message(&recall_answer(handed, Value::Null)),
        [],
        "the server is not connected yet"
    );
    let asked = claude.to_write();
    let [reconnect] = asked.as_slice() else {
        panic!("one request: {asked:?}")
    };
    assert_eq!(
        reconnect["request"],
        json!({ "subtype": "mcp_reconnect", "serverName": "docs" })
    );
    assert_eq!(
        claude.message(&recall_answer(reconnect, Value::Null)),
        [AgentEvent::McpAnswered {
            read: ReadId(1),
            result: Ok(McpAnswer::Changed { sign_in_url: None }),
        }]
    );
}

#[test]
fn the_permission_server_is_refused_without_asking_claude_code() {
    let mut claude = claude();
    let told = claude.command(change_mcp(
        crate::claude::permission::SERVER,
        McpChange::Disable,
    ));
    let [ToClaude::Told(event)] = told.as_slice() else {
        panic!("told at once: {told:?}")
    };
    assert!(matches!(
        **event,
        AgentEvent::McpAnswered {
            read: ReadId(1),
            result: Err(_)
        }
    ));
}

#[test]
fn a_prompt_delivered_during_a_turn_is_written_with_its_priority() {
    let mut claude = claude();
    for (delivery, priority) in [(Delivery::Now, "now"), (Delivery::Next, "next")] {
        let written = claude.command(AgentCommand::Deliver {
            id: PromptId(priority.into()),
            prompt: vec![ContentBlock::from("also".to_string())],
            delivery,
            context: Vec::new(),
        });
        let [ToClaude::Write(message)] = written.as_slice() else {
            panic!("written")
        };
        assert_eq!(message["priority"], priority);
        assert_eq!(message["uuid"], priority);
    }
}

#[test]
fn a_withdrawn_prompt_claude_code_gives_back_is_not_written_to_the_next_claude_code() {
    let mut claude = claude();
    prompt(&mut claude, "p1", "hi");
    claude
        .message(&json!({ "type": "command_lifecycle", "command_uuid": "p1", "state": "started" }));
    prompt(&mut claude, "p2", "also");
    let written = prompt(&mut claude, "p3", "and");
    let request = recall(&mut claude, "p2");
    assert_eq!(
        claude.message(&recall_answer(&request, json!({ "cancelled": true }))),
        [AgentEvent::Recalled {
            id: PromptId("p2".into()),
            recalled: true,
        }]
    );
    assert_eq!(claude.restarted(), written);
}

#[test]
fn a_withdrawn_prompt_claude_code_keeps_or_refuses_is_not_given_back() {
    let mut claude = claude();
    prompt(&mut claude, "p1", "hi");
    let kept = recall(&mut claude, "p1");
    let refused = recall(&mut claude, "p1");
    assert_eq!(
        claude.message(&recall_answer(&kept, json!({ "cancelled": false }))),
        [AgentEvent::Recalled {
            id: PromptId("p1".into()),
            recalled: false,
        }]
    );
    let error = json!({ "type": "control_response", "response": {
        "subtype": "error", "request_id": refused["request_id"], "error": "busy",
    } });
    assert_eq!(
        claude.message(&error),
        [AgentEvent::Recalled {
            id: PromptId("p1".into()),
            recalled: false,
        }]
    );
    assert!(claude.between_turns_untaken(), "still Claude Code's");
}

#[test]
fn a_withdrawn_prompt_claude_code_already_took_is_not_given_back_without_asking() {
    let mut claude = claude();
    prompt(&mut claude, "p1", "hi");
    claude
        .message(&json!({ "type": "command_lifecycle", "command_uuid": "p1", "state": "started" }));
    assert_eq!(
        claude.command(AgentCommand::Withdraw {
            ids: vec![PromptId("p1".into())]
        }),
        [ToClaude::Recalled {
            id: PromptId("p1".into()),
            recalled: false,
        }]
    );
}

#[test]
fn a_process_that_ends_during_a_turn_with_a_prompt_written_into_it_ends_the_turn() {
    let mut claude = claude();
    prompt(&mut claude, "p1", "hi");
    claude
        .message(&json!({ "type": "command_lifecycle", "command_uuid": "p1", "state": "started" }));
    prompt(&mut claude, "p2", "also");
    assert!(
        !claude.between_turns_untaken(),
        "not written again: the session sends it anew"
    );
    assert_eq!(claude.exited(), [AgentEvent::Exited]);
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
        context: Vec::new(),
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
        context: Vec::new(),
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
        context: Vec::new(),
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

/// Each select option as `(id, current value, [values offered])`.
fn selects(options: &[SessionConfigOption]) -> Vec<(String, String, Vec<String>)> {
    options
        .iter()
        .map(|option| {
            let value = serde_json::to_value(option).unwrap();
            let offered = value["options"]
                .as_array()
                .unwrap()
                .iter()
                .map(|choice| choice["value"].as_str().unwrap().to_string())
                .collect();
            (
                value["id"].as_str().unwrap().to_string(),
                value["currentValue"].as_str().unwrap().to_string(),
                offered,
            )
        })
        .collect()
}

/// The select option `id` as `(id, current value, [values offered])`.
fn select(options: &[SessionConfigOption], id: &str) -> (String, String, Vec<String>) {
    selects(options)
        .into_iter()
        .find(|(option, _, _)| option == id)
        .unwrap_or_else(|| panic!("no option {id} in {options:?}"))
}

/// The name of the choice `value` of the select option `id`.
fn choice_name(options: &[SessionConfigOption], id: &str, value: &str) -> String {
    let options = serde_json::to_value(options).unwrap();
    let option = options
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["id"] == id)
        .unwrap();
    option["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|choice| choice["value"] == value)
        .unwrap()["name"]
        .as_str()
        .unwrap()
        .to_string()
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

/// What Claude Code answers the control request `request`.
fn answer(request: &Value, response: Value) -> Value {
    json!({
        "type": "control_response",
        "response": { "subtype": "success", "request_id": request["request_id"], "response": response },
    })
}

fn refusal(request: &Value, error: &str) -> Value {
    json!({
        "type": "control_response",
        "response": { "subtype": "error", "request_id": request["request_id"], "error": error },
    })
}

/// The models a Claude Code 2.1 lists in its `initialize` answer: its
/// aliases, then full ids; one the organization excludes.
fn models() -> Value {
    let efforts = json!(["low", "medium", "high", "xhigh", "max"]);
    json!({ "models": [
        { "value": "default", "resolvedModel": "claude-opus-5-5", "displayName": "Default (recommended)",
          "description": "Opus 5.5 for most work", "supportsEffort": true, "supportedEffortLevels": efforts },
        { "value": "opus", "resolvedModel": "claude-opus-5-5", "displayName": "Opus 5.5",
          "description": "For complex work", "supportsEffort": true, "supportedEffortLevels": efforts },
        { "value": "fable", "resolvedModel": "claude-fable-5", "displayName": "Fable",
          "description": "Excluded by your organization", "disabled": true },
        { "value": "sonnet", "resolvedModel": "claude-sonnet-5", "displayName": "Sonnet 5",
          "description": "For everyday work", "supportsEffort": true, "supportedEffortLevels": ["low", "medium", "high"] },
        { "value": "haiku", "resolvedModel": "claude-haiku-5", "displayName": "Haiku 5",
          "description": "For quick answers", "supportsEffort": false },
        { "value": "claude-opus-5-5", "displayName": "Opus 5.5", "description": "claude-opus-5-5",
          "supportsEffort": true, "supportedEffortLevels": efforts },
    ] })
}

fn set(claude: &mut Claude, change: u64, config: &str, value: &str) -> Value {
    let written = claude.command(AgentCommand::SetConfigOption {
        change: ChangeId(change),
        config: config.to_string().into(),
        value: SessionConfigOptionValue::value_id(value.to_string()),
    });
    let [ToClaude::Write(request)] = &written[..] else {
        panic!("{written:?}");
    };
    request.clone()
}

#[test]
fn a_session_offers_the_model_and_mode_it_starts_with_before_claude_code_says_them() {
    let mut claude = claude();
    claude.configure(Some("sonnet".into()), None);

    assert_eq!(
        selects(&claude.config_options()),
        [
            (
                "model".into(),
                "sonnet".into(),
                strings(&["default", "opus", "sonnet", "haiku"])
            ),
            (
                "mode".into(),
                "default".into(),
                strings(&["default", "acceptEdits", "plan", "dontAsk", "auto"])
            ),
        ]
    );
    assert_eq!(claude.model().as_deref(), Some("sonnet"));
}

#[test]
fn each_start_asks_claude_code_for_the_models_it_offers_and_the_settings_it_applies() {
    let mut claude = claude();
    let written = claude.started();
    let subtypes: Vec<&str> = written
        .iter()
        .map(|request| {
            assert_eq!(request["type"], "control_request");
            request["request"]["subtype"].as_str().unwrap()
        })
        .collect();
    assert_eq!(subtypes, ["initialize", "get_settings"]);
    assert_ne!(written[0]["request_id"], written[1]["request_id"]);
}

#[test]
fn the_models_claude_code_offers_and_the_one_it_runs_are_told_as_the_model_option() {
    let mut claude = claude();
    let [initialize, settings] = &claude.started()[..] else {
        panic!("two requests");
    };

    let listed = claude.message(&answer(initialize, models()));
    let applied = claude.message(&answer(
        settings,
        json!({ "applied": { "model": "claude-opus-5-5", "effort": "medium" }, "effective": {} }),
    ));

    #[cfg(feature = "v2")]
    let applied: Vec<_> = applied
        .into_iter()
        .filter(|event| !matches!(event, AgentEvent::ConfigurationReady { .. }))
        .collect();
    let [AgentEvent::ConfigOptions { change: None, .. }] = &listed[..] else {
        panic!("{listed:?}");
    };
    let [
        AgentEvent::ConfigOptions {
            options,
            change: None,
        },
    ] = &applied[..]
    else {
        panic!("{applied:?}");
    };
    // The alias that stands for the model names it, rather than `default`;
    // a model the user may not pick is not offered.
    assert_eq!(
        select(options, "model"),
        (
            "model".into(),
            "opus".into(),
            strings(&["default", "opus", "sonnet", "haiku", "claude-opus-5-5"])
        )
    );
    assert_eq!(choice_name(options, "model", "opus"), "Opus 5.5");
    assert_eq!(
        select(options, "thought_level"),
        (
            "thought_level".into(),
            "medium".into(),
            strings(&["low", "medium", "high", "xhigh", "max"])
        )
    );
}

#[test]
fn the_default_model_is_named_after_the_model_it_stands_for() {
    let mut claude = claude();
    let [initialize, _] = &claude.started()[..] else {
        panic!("two requests");
    };
    let events = claude.message(&answer(initialize, models()));
    let [AgentEvent::ConfigOptions { options, .. }] = &events[..] else {
        panic!("{events:?}");
    };
    assert_eq!(
        choice_name(options, "model", "default"),
        "Default (Opus 5.5)"
    );
}

#[test]
fn a_model_that_takes_no_effort_offers_none() {
    let mut claude = claude();
    claude.configure(Some("haiku".into()), None);
    let [initialize, settings] = &claude.started()[..] else {
        panic!("two requests");
    };
    claude.message(&answer(initialize, models()));
    claude.message(&answer(
        settings,
        json!({ "applied": { "model": "claude-haiku-5", "effort": null } }),
    ));
    let ids: Vec<String> = selects(&claude.config_options())
        .into_iter()
        .map(|(id, _, _)| id)
        .collect();
    assert_eq!(ids, ["model", "mode"]);
}

#[test]
fn an_effort_the_client_picks_is_set_in_claude_code_s_flag_settings_and_kept_for_a_restart() {
    let mut claude = claude();
    let [initialize, settings] = &claude.started()[..] else {
        panic!("two requests");
    };
    claude.message(&answer(initialize, models()));
    claude.message(&answer(
        settings,
        json!({ "applied": { "model": "claude-opus-5-5", "effort": "medium" } }),
    ));

    let request = set(&mut claude, 8, "thought_level", "xhigh");
    assert_eq!(
        request["request"],
        json!({ "subtype": "apply_flag_settings", "settings": { "effortLevel": "xhigh" } })
    );
    let events = claude.message(&answer(&request, json!({})));
    let [
        AgentEvent::ConfigOptions {
            options,
            change: Some(ChangeId(8)),
        },
    ] = &events[..]
    else {
        panic!("{events:?}");
    };
    assert_eq!(select(options, "thought_level").1, "xhigh");
    assert_eq!(claude.effort().as_deref(), Some("xhigh"));
}

#[test]
fn an_effort_claude_code_refuses_is_refused_with_its_reason() {
    let mut claude = claude();
    let request = set(&mut claude, 9, "thought_level", "max");
    let events = claude.message(&refusal(&request, "max is above maxEffortLevel"));
    assert_eq!(
        events,
        [AgentEvent::ConfigRefused {
            change: ChangeId(9),
            error: "max is above maxEffortLevel".into(),
        }]
    );
    assert_eq!(claude.effort(), None);
}

#[test]
fn a_model_claude_code_runs_that_it_does_not_list_is_offered_under_its_own_id() {
    let mut claude = claude();
    let events = claude.message(&json!({
        "type": "system", "subtype": "init", "model": "claude-opus-5-5", "permissionMode": "plan",
    }));
    let [
        AgentEvent::ConfigOptions {
            options,
            change: None,
        },
    ] = &events[..]
    else {
        panic!("{events:?}");
    };
    let (model, mode) = (select(options, "model"), select(options, "mode"));
    assert_eq!(model.1, "claude-opus-5-5");
    assert!(model.2.contains(&"claude-opus-5-5".to_string()));
    assert_eq!(mode.1, "plan");
}

#[test]
fn a_turn_s_init_naming_what_the_session_already_offers_tells_nothing_new() {
    let mut claude = claude();
    let init = json!({
        "type": "system", "subtype": "init", "model": "claude-opus-5-5", "permissionMode": "default",
    });
    claude.message(&init);
    assert_eq!(claude.message(&init), []);
}

#[test]
fn the_permission_mode_claude_code_switched_to_is_the_one_it_restarts_in() {
    let mut claude = claude();
    claude.configure(None, Some("plan".into()));
    claude.message(&json!({
        "type": "system", "subtype": "init", "model": "claude-opus-5-5", "permissionMode": "acceptEdits",
    }));
    assert_eq!(claude.permission_mode().as_deref(), Some("acceptEdits"));
}

#[test]
fn the_permission_mode_the_user_s_settings_give_is_shown_when_none_was_chosen() {
    let mut claude = claude();
    let [_, settings] = &claude.started()[..] else {
        panic!("two requests");
    };
    let events = claude.message(&answer(
        settings,
        json!({ "applied": { "model": "claude-opus-5-5" }, "effective": { "permissions": { "defaultMode": "acceptEdits" } } }),
    ));
    let [AgentEvent::ConfigOptions { options, .. }] = &events[..] else {
        panic!("{events:?}");
    };
    assert_eq!(select(options, "mode").1, "acceptEdits");
}

#[test]
fn a_model_the_client_picks_is_set_through_claude_code_and_answered_with_every_option() {
    let mut claude = claude();
    let [initialize, _] = &claude.started()[..] else {
        panic!("two requests");
    };
    claude.message(&answer(initialize, models()));

    let request = set(&mut claude, 7, "model", "sonnet");
    assert_eq!(
        request["request"],
        json!({ "subtype": "set_model", "model": "sonnet" })
    );
    let events = claude.message(&answer(&request, json!({ "model": "claude-sonnet-5" })));

    let [
        AgentEvent::ConfigOptions {
            options,
            change: Some(ChangeId(7)),
        },
    ] = &events[..]
    else {
        panic!("{events:?}");
    };
    assert_eq!(select(options, "model").1, "sonnet");
    assert_eq!(claude.model().as_deref(), Some("sonnet"));
}

#[test]
fn once_a_model_or_effort_change_took_claude_code_is_asked_what_it_now_runs_at() {
    let mut claude = claude();
    let [initialize, settings] = &claude.started()[..] else {
        panic!("two requests");
    };
    claude.message(&answer(initialize, models()));
    claude.message(&answer(
        settings,
        json!({ "applied": { "model": "claude-opus-5-5", "effort": "xhigh" } }),
    ));
    let effort = set(&mut claude, 1, "thought_level", "max");
    let model = set(&mut claude, 2, "model", "sonnet");
    assert!(
        claude.to_write().is_empty(),
        "nothing asked before a change took"
    );

    claude.message(&answer(&effort, json!({})));
    let [asked] = &claude.to_write()[..] else {
        panic!("get_settings after the effort");
    };
    assert_eq!(asked["request"]["subtype"], "get_settings");
    claude.message(&answer(&model, json!({ "model": "claude-sonnet-5" })));
    let [asked_again] = &claude.to_write()[..] else {
        panic!("get_settings after the model");
    };

    // The earlier answer, about the effort before the model changed, comes
    // first; the later one says where the model change moved it.
    claude.message(&answer(
        asked,
        json!({ "applied": { "model": "claude-opus-5-5", "effort": "max" } }),
    ));
    let events = claude.message(&answer(
        asked_again,
        json!({ "applied": { "model": "claude-sonnet-5", "effort": "high" } }),
    ));
    let [
        AgentEvent::ConfigOptions {
            options,
            change: None,
        },
    ] = &events[..]
    else {
        panic!("{events:?}");
    };
    assert_eq!(select(options, "model").1, "sonnet");
    assert_eq!(
        select(options, "thought_level"),
        (
            "thought_level".into(),
            "high".into(),
            strings(&["low", "medium", "high"])
        )
    );
    assert_eq!(claude.effort().as_deref(), Some("high"), "restarts at it");
}

#[test]
fn picking_the_default_model_restarts_claude_code_with_none() {
    let mut claude = claude();
    claude.configure(Some("opus".into()), None);
    let request = set(&mut claude, 1, "model", "default");
    claude.message(&answer(&request, json!({ "model": "claude-opus-5-5" })));
    assert_eq!(claude.model(), None);
}

#[test]
fn a_permission_mode_the_client_picks_is_set_through_claude_code() {
    let mut claude = claude();
    let request = set(&mut claude, 2, "mode", "plan");
    assert_eq!(
        request["request"],
        json!({ "subtype": "set_permission_mode", "mode": "plan" })
    );
    let events = claude.message(&answer(&request, json!({ "mode": "plan" })));
    let [
        AgentEvent::ConfigOptions {
            options,
            change: Some(ChangeId(2)),
        },
    ] = &events[..]
    else {
        panic!("{events:?}");
    };
    assert_eq!(select(options, "mode").1, "plan");
    assert_eq!(claude.permission_mode().as_deref(), Some("plan"));
}

#[test]
fn a_change_claude_code_refuses_is_refused_with_its_reason_and_changes_nothing() {
    let mut claude = claude();
    let before = claude.config_options();
    let request = set(&mut claude, 3, "mode", "auto");
    let events = claude.message(&refusal(&request, "Auto mode is unavailable for your plan"));
    assert_eq!(
        events,
        [AgentEvent::ConfigRefused {
            change: ChangeId(3),
            error: "Auto mode is unavailable for your plan".into(),
        }]
    );
    assert_eq!(claude.config_options(), before);
}

#[test]
fn a_change_claude_code_ended_before_answering_is_refused() {
    let mut claude = claude();
    claude.started();
    set(&mut claude, 4, "model", "opus");
    assert_eq!(
        claude.ended(),
        [AgentEvent::ConfigRefused {
            change: ChangeId(4),
            error: "Claude Code ended before it made the change".into(),
        }]
    );
    assert_eq!(claude.ended(), [], "refused once");
}

#[test]
fn claude_code_that_cannot_start_fails_the_prompt_and_refuses_the_change() {
    let mut claude = claude();
    prompt(&mut claude, "p1", "hi");
    set(&mut claude, 5, "mode", "plan");
    assert_eq!(
        claude.unstarted("could not start claude".into()),
        [
            AgentEvent::ConfigRefused {
                change: ChangeId(5),
                error: "could not start claude".into(),
            },
            AgentEvent::TurnFailed {
                error: "could not start claude".into(),
            },
        ]
    );
}

#[test]
fn claude_code_that_cannot_say_its_models_keeps_what_the_session_offered() {
    let mut claude = claude();
    let before = claude.config_options();
    let [initialize, settings] = &claude.started()[..] else {
        panic!("two requests");
    };
    assert_eq!(claude.message(&refusal(initialize, "unknown subtype")), []);
    let events = claude.message(&refusal(settings, "unknown subtype"));
    #[cfg(feature = "v2")]
    assert_eq!(events, [AgentEvent::ConfigurationReady { ready: true }]);
    #[cfg(not(feature = "v2"))]
    assert!(events.is_empty());
    assert_eq!(claude.config_options(), before);
}

fn rate_limit_event() -> Value {
    json!({
        "type": "rate_limit_event",
        "rate_limit_info": { "status": "allowed_warning", "rateLimitType": "five_hour", "utilization": 0.9 },
        "session_id": "s",
    })
}

fn usage_answer(percent: u64) -> Value {
    json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": crate::claude::usage::REQUEST_ID,
            "response": { "rate_limits": { "limits": [
                { "kind": "session", "percent": percent, "severity": "normal", "resets_at": null },
            ] } },
        },
    })
}

#[test]
fn a_rate_limit_event_asks_claude_code_for_every_limit_once_at_a_time() {
    let mut claude = claude();
    assert!(claude.message(&rate_limit_event()).is_empty());
    assert_eq!(claude.to_write(), [crate::claude::usage::request()]);
    assert!(claude.message(&rate_limit_event()).is_empty());
    assert!(claude.to_write().is_empty());
    claude.message(&usage_answer(3));
    claude.message(&rate_limit_event());
    assert_eq!(claude.to_write(), [crate::claude::usage::request()]);
}

#[test]
fn claude_code_s_answer_is_the_account_s_usage_limits() {
    let mut claude = claude();
    claude.set_account(Some("/home/me/.claude".into()));
    claude.message(&rate_limit_event());
    let events = claude.message(&usage_answer(42));
    assert_eq!(
        events,
        [AgentEvent::UsageLimits(crate::usage::AccountUsage {
            agent: "claude".into(),
            account: Some("/home/me/.claude".into()),
            limits: vec![crate::usage::UsageLimit {
                label: "5h".into(),
                window: crate::usage::Window::Rolling { minutes: 300 },
                percent: 42.0,
                amount: None,
                resets_at: None,
                severity: crate::usage::Severity::Normal,
            }],
        })]
    );
}

#[test]
fn a_refused_usage_request_tells_nothing_and_a_process_that_ended_is_asked_again() {
    let mut claude = claude();
    claude.message(&rate_limit_event());
    claude.to_write();
    let refused = json!({
        "type": "control_response",
        "response": {
            "subtype": "error",
            "request_id": crate::claude::usage::REQUEST_ID,
            "error": "Unknown subtype",
        },
    });
    assert!(claude.message(&refused).is_empty());
    claude.message(&rate_limit_event());
    claude.to_write();
    // The process ended before it answered.
    claude.exited();
    claude.message(&rate_limit_event());
    assert_eq!(claude.to_write(), [crate::claude::usage::request()]);
}

fn compaction(id: &str, status: CompactionStatus) -> (String, SessionUpdate) {
    (
        "s".into(),
        SessionUpdate::CompactionUpdate(CompactionUpdate::new(id.to_string(), status)),
    )
}

fn status(status: Value) -> Value {
    json!({ "type": "system", "subtype": "status", "status": status, "uuid": "st1", "session_id": "s" })
}

fn boundary(uuid: &str) -> Value {
    json!({
        "type": "system", "subtype": "compact_boundary", "uuid": uuid, "session_id": "s",
        "compact_metadata": { "trigger": "auto", "pre_tokens": 180_000 },
    })
}

fn compact_summary(uuid: &str, content: Value) -> Value {
    json!({
        "type": "user", "uuid": uuid, "isCompactSummary": true, "isVisibleInTranscriptOnly": true,
        "message": { "role": "user", "content": content },
    })
}

#[test]
fn compacting_is_a_compaction_in_progress_and_its_boundary_the_same_compaction_completed() {
    let mut claude = claude();
    let started = claude.message(&status(json!("compacting")));
    assert_eq!(
        untimed(&started),
        [compaction("st1", CompactionStatus::InProgress)]
    );
    // Claude Code repeats the status while it compacts.
    let mut again = status(json!("compacting"));
    again["uuid"] = json!("st2");
    assert!(claude.message(&again).is_empty());
    let finished = claude.message(&boundary("b1"));
    assert_eq!(
        untimed(&finished),
        [compaction("st1", CompactionStatus::Completed)]
    );
}

#[test]
fn a_boundary_without_a_compaction_in_progress_is_a_compaction_completed() {
    let mut claude = claude();
    let events = claude.message(&boundary("b1"));
    assert_eq!(
        untimed(&events),
        [compaction("b1", CompactionStatus::Completed)]
    );
}

#[test]
fn a_compaction_claude_code_says_succeeded_is_completed_once_whatever_its_boundary() {
    let mut claude = claude();
    claude.message(&status(json!("compacting")));
    let mut succeeded = status(Value::Null);
    succeeded["compact_result"] = json!("success");
    assert_eq!(
        untimed(&claude.message(&succeeded)),
        [compaction("st1", CompactionStatus::Completed)]
    );
    assert!(claude.message(&boundary("b1")).is_empty());
    let summary = claude.message(&compact_summary("u1", json!("The summary")));
    assert_eq!(
        untimed(&summary),
        [(
            "s".into(),
            SessionUpdate::CompactionUpdate(
                CompactionUpdate::new("st1", CompactionStatus::Completed)
                    .summary(vec![ContentBlock::from("The summary".to_string())])
            )
        )]
    );
}

#[test]
fn a_compaction_claude_code_says_failed_fails_with_its_error() {
    let mut claude = claude();
    claude.message(&status(json!("compacting")));
    let mut failed = status(Value::Null);
    failed["compact_result"] = json!("failed");
    failed["compact_error"] = json!("Not enough messages to compact");
    assert_eq!(
        untimed(&claude.message(&failed)),
        [(
            "s".into(),
            SessionUpdate::CompactionUpdate(
                CompactionUpdate::new("st1", CompactionStatus::Failed)
                    .error("Not enough messages to compact".to_string())
            )
        )]
    );
}

#[test]
fn a_compaction_aborted_is_cancelled() {
    let mut claude = claude();
    claude.message(&status(json!("compacting")));
    let mut aborted = status(Value::Null);
    aborted["compact_result"] = json!("failed");
    aborted["compact_error"] = json!("aborted");
    assert_eq!(
        untimed(&claude.message(&aborted)),
        [compaction("st1", CompactionStatus::Cancelled)]
    );
}

#[test]
fn a_status_that_does_not_say_how_compacting_ended_leaves_it_in_progress() {
    let mut claude = claude();
    claude.message(&status(json!("compacting")));
    let mut mode = status(Value::Null);
    mode["permissionMode"] = json!("default");
    assert!(claude.message(&mode).is_empty());
    assert_eq!(
        untimed(&claude.message(&boundary("b1"))),
        [compaction("st1", CompactionStatus::Completed)]
    );
}

#[test]
fn a_compaction_still_in_progress_when_the_turn_ends_is_cancelled() {
    let mut claude = claude();
    prompt(&mut claude, "p1", "/compact");
    claude.message(&status(json!("compacting")));
    let ended = claude.message(&json!({
        "type": "result", "subtype": "success", "is_error": false, "stop_reason": "end_turn",
    }));
    assert_eq!(
        untimed(&ended),
        [compaction("st1", CompactionStatus::Cancelled)]
    );
    // The next compaction is a new one.
    let mut next = status(json!("compacting"));
    next["uuid"] = json!("st2");
    assert_eq!(
        untimed(&claude.message(&next)),
        [compaction("st2", CompactionStatus::InProgress)]
    );
}

#[test]
fn the_summary_after_a_boundary_is_that_compaction_s_summary_not_the_user_s_words() {
    let mut claude = claude();
    claude.message(&boundary("b1"));
    let summary = claude.message(&compact_summary(
        "u1",
        json!([{ "type": "text", "text": "This session is being continued" }]),
    ));
    assert_eq!(
        untimed(&summary),
        [(
            "s".into(),
            SessionUpdate::CompactionUpdate(
                CompactionUpdate::new("b1", CompactionStatus::Completed).summary(vec![
                    ContentBlock::from("This session is being continued".to_string())
                ])
            ),
        )]
    );
    assert_eq!(summary.len(), 1);
}

#[test]
fn a_summary_replayed_back_is_not_a_prompt_taken() {
    let mut claude = claude();
    prompt(&mut claude, "p1", "hi");
    let mut summary = compact_summary("p1", json!("The summary"));
    summary["isReplay"] = json!(true);
    let events = claude.message(&summary);
    assert!(
        events
            .iter()
            .all(|event| !matches!(event, AgentEvent::Taken { .. })),
        "{events:?}"
    );
    assert_eq!(
        updates(&events),
        [(
            "s".into(),
            SessionUpdate::CompactionUpdate(
                CompactionUpdate::new("p1", CompactionStatus::Completed)
                    .summary(vec![ContentBlock::from("The summary".to_string())])
            )
        )]
    );
}

#[test]
fn a_compaction_in_progress_when_claude_code_ends_is_cancelled() {
    let mut claude = claude();
    prompt(&mut claude, "p1", "/compact");
    claude
        .message(&json!({ "type": "command_lifecycle", "command_uuid": "p1", "state": "started" }));
    claude.message(&status(json!("compacting")));
    let ended = claude.exited();
    assert_eq!(
        untimed(&ended),
        [compaction("st1", CompactionStatus::Cancelled)]
    );
    assert_eq!(ended.last(), Some(&AgentEvent::Exited));
}

#[cfg(feature = "v2")]
fn backgrounds(events: &[AgentEvent]) -> Option<serde_json::Value> {
    events.iter().rev().find_map(|event| match event {
        AgentEvent::Background { work } => Some(serde_json::to_value(work).unwrap()),
        _ => None,
    })
}

#[cfg(feature = "v2")]
#[test]
fn a_background_task_stays_live_after_a_turn_and_either_terminal_frame_clears_it() {
    let mut claude = claude();
    assert_eq!(
        backgrounds(
            &claude.message(
                &json!({"type":"system","subtype":"init","claude_code_version":"2.1.203"})
            )
        ),
        Some(json!([]))
    );
    let started = json!({"type":"system","subtype":"task_started","task_id":"job","run_id":"one","task_type":"local_bash","is_backgrounded":true});
    let work = backgrounds(&claude.message(&started)).unwrap();
    assert_eq!(work.as_array().unwrap().len(), 1);
    assert_eq!(work[0]["taskId"], "job");
    assert!(backgrounds(&claude.message(&json!({"type":"result","subtype":"success"}))).is_none());
    assert_eq!(backgrounds(&claude.message(&json!({"type":"system","subtype":"task_updated","task_id":"job","run_id":"one","patch":{"status":"killed"}}))),Some(json!([])));
    let mut resumed = started.clone();
    resumed["run_id"] = json!("two");
    claude.message(&resumed);
    assert_eq!(backgrounds(&claude.message(&json!({"type":"system","subtype":"task_notification","task_id":"job","run_id":"two","status":"completed"}))),Some(json!([])));
}

#[cfg(feature = "v2")]
#[test]
fn an_old_run_cannot_remove_a_resumed_background_task() {
    let mut claude = claude();
    for run in ["one", "two"] {
        claude.message(&json!({"type":"system","subtype":"task_started","task_id":"job","run_id":run,"is_backgrounded":true}));
    }
    assert!(backgrounds(&claude.message(&json!({"type":"system","subtype":"task_notification","task_id":"job","run_id":"one","status":"completed"}))).is_none());
    assert_eq!(backgrounds(&claude.message(&json!({"type":"system","subtype":"task_notification","task_id":"job","run_id":"two","status":"completed"}))),Some(serde_json::Value::Null));
}

#[cfg(feature = "v2")]
#[test]
fn a_background_inventory_does_not_discard_a_foreground_task_that_may_outlive_its_turn() {
    let mut claude = claude();
    let work = backgrounds(&claude.message(&json!({"type":"system","subtype":"task_started","task_id":"agent","is_backgrounded":false}))).unwrap();
    assert_eq!(work.as_array().unwrap().len(), 1);
    assert_eq!(work[0]["taskId"], "agent");
    assert!(
        backgrounds(
            &claude
                .message(&json!({"type":"system","subtype":"background_tasks_changed","tasks":[]}))
        )
        .is_none()
    );
    assert_eq!(backgrounds(&claude.message(&json!({"type":"system","subtype":"task_updated","task_id":"agent","patch":{"status":"completed"}}))),Some(json!([])));
}

#[cfg(feature = "v2")]
#[test]
fn a_claude_without_known_background_reporting_does_not_claim_an_empty_inventory() {
    let mut claude = claude();
    assert!(
        backgrounds(
            &claude.message(
                &json!({"type":"system","subtype":"init","claude_code_version":"2.1.202"})
            )
        )
        .is_none()
    );
}

#[cfg(feature = "v2")]
#[test]
fn progress_and_late_updates_do_not_erase_the_current_background_run() {
    let mut claude = claude();
    claude.message(&json!({"type":"system","subtype":"init","claude_code_version":"2.1.203"}));
    claude.message(&json!({"type":"system","subtype":"task_started","task_id":"job","run_id":"r2","task_type":"local_bash"}));
    claude.message(&json!({"type":"system","subtype":"task_progress","task_id":"job"}));
    claude.message(&json!({"type":"system","subtype":"task_updated","task_id":"job","run_id":"r1","patch":{"status":"running"}}));
    assert_eq!(backgrounds(&claude.message(&json!({"type":"system","subtype":"task_notification","task_id":"job","run_id":"r2","status":"completed"}))),Some(json!([])));
}

#[cfg(feature = "v2")]
#[test]
fn a_native_task_tells_when_claude_code_says_it_started() {
    let mut claude = claude();
    claude.message(&json!({"type":"system","subtype":"init","claude_code_version":"2.1.203"}));
    claude.message(&json!({"type":"system","subtype":"task_started","task_id":"job","run_id":"r1","task_type":"monitor","written_at":"2026-12-12T09:59:44.500Z"}));

    let work = backgrounds(&claude.message(&json!({"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"job","run_id":"r1","task_type":"monitor","description":"Watch the logs","start_time":1797069584438_u64}]}))).unwrap();

    assert_eq!(
        work[0]["_meta"],
        json!({"acpAdapter": {"startedAt": 1797069584438_u64}})
    );
}

#[cfg(feature = "v2")]
#[test]
fn a_native_task_seen_only_starting_is_dated_by_its_start_frame() {
    let mut claude = claude();
    claude.message(&json!({"type":"system","subtype":"init","claude_code_version":"2.1.203"}));

    let work = backgrounds(&claude.message(&json!({"type":"system","subtype":"task_started","task_id":"job","run_id":"r1","task_type":"monitor","is_backgrounded":true,"written_at":"2026-12-12T09:59:44.438Z"}))).unwrap();

    assert_eq!(
        work[0]["_meta"],
        json!({"acpAdapter": {"startedAt": 1797069584438_u64}})
    );
}

#[cfg(feature = "v2")]
#[test]
fn a_native_task_whose_start_was_not_seen_tells_no_start() {
    let mut claude = claude();
    claude.message(&json!({"type":"system","subtype":"init","claude_code_version":"2.1.203"}));

    let work = backgrounds(&claude.message(&json!({"type":"system","subtype":"task_progress","task_id":"job","description":"Watch the logs","usage":{"total_tokens":0,"tool_uses":0,"duration_ms":0},"written_at":"2026-12-12T09:59:45.000Z"}))).unwrap();

    assert!(work[0].get("_meta").is_none(), "{work}");
}

#[cfg(feature = "v2")]
#[test]
fn a_native_task_tells_its_latest_progress_and_keeps_it_through_other_frames() {
    let mut claude = claude();
    claude.message(&json!({"type":"system","subtype":"init","claude_code_version":"2.1.203"}));
    claude.message(&json!({"type":"system","subtype":"task_started","task_id":"job","run_id":"r1","task_type":"mcp_task","is_backgrounded":true}));

    claude.message(&json!({"type":"system","subtype":"task_progress","task_id":"job","run_id":"r1","description":"Index the docs","usage":{"total_tokens":10587,"tool_uses":1,"duration_ms":976},"last_tool_name":"Bash","summary":"Indexed 3 of 9 files"}));
    let work = backgrounds(&claude.message(&json!({"type":"system","subtype":"task_updated","task_id":"job","run_id":"r1","patch":{"description":"Index the docs again"}}))).unwrap();

    assert_eq!(
        work[0]["progress"],
        json!({
            "summary": "Indexed 3 of 9 files",
            "lastTool": "Bash",
            "usage": {"totalTokens": 10587, "toolUses": 1, "durationMs": 976},
        })
    );
}

#[cfg(feature = "v2")]
#[test]
fn a_native_tasks_new_progress_replaces_what_the_last_one_said() {
    let mut claude = claude();
    claude.message(&json!({"type":"system","subtype":"init","claude_code_version":"2.1.203"}));
    claude.message(&json!({"type":"system","subtype":"task_progress","task_id":"job","description":"Index the docs","usage":{"total_tokens":1,"tool_uses":1,"duration_ms":1},"last_tool_name":"Bash","summary":"Indexing"}));

    let work = backgrounds(&claude.message(&json!({"type":"system","subtype":"task_progress","task_id":"job","description":"Index the docs","usage":{"total_tokens":2,"tool_uses":2,"duration_ms":2}}))).unwrap();

    assert_eq!(
        work[0]["progress"],
        json!({"usage": {"totalTokens": 2, "toolUses": 2, "durationMs": 2}})
    );
}

#[cfg(feature = "v2")]
#[test]
fn unreported_work_says_when_claude_code_reports_running_without_a_task() {
    let mut claude = claude();
    claude.message(&json!({"type":"system","subtype":"init","claude_code_version":"2.1.203"}));

    let work = backgrounds(
        &claude
            .message(&json!({"type":"system","subtype":"session_state_changed","state":"running"})),
    )
    .unwrap();

    assert_eq!(
        work,
        json!([{"type": "_acp-adapter/unreported-work", "reason": "native_running"}])
    );
}

#[cfg(feature = "v2")]
#[test]
fn unreported_work_says_claude_code_runs_a_turn_before_that_the_adapter_lost_track() {
    let mut claude = claude();
    claude.message(&json!({"type":"system","subtype":"init","claude_code_version":"2.1.203"}));
    claude.message(&json!({"type":"system","subtype":"session_state_changed","state":"running"}));

    let scheduled = claude.message(&json!({"type":"assistant","uuid":"schedule","message":{"id":"m","content":[{"type":"tool_use","id":"cron","name":"CronCreate","input":{"cron":"0 0 * * *","prompt":"work"}}]}}));
    assert_eq!(
        backgrounds(&scheduled),
        None,
        "the turn it runs is told already"
    );

    assert_eq!(
        background_after(&mut claude, &[native_state("idle")]).unwrap(),
        json!([{"type": "_acp-adapter/unreported-work", "reason": "uncertain"}])
    );
}

#[cfg(feature = "v2")]
#[test]
fn native_work_without_a_user_prompt_blocks_idleness_until_the_native_idle_frame() {
    let mut claude = claude();
    claude.message(&json!({"type":"system","subtype":"init","claude_code_version":"2.1.203"}));
    let work = backgrounds(
        &claude
            .message(&json!({"type":"system","subtype":"session_state_changed","state":"running"})),
    )
    .unwrap();
    assert!(!work.as_array().unwrap().is_empty());
    assert_eq!(
        backgrounds(
            &claude.message(
                &json!({"type":"system","subtype":"session_state_changed","state":"idle"})
            )
        ),
        Some(json!([]))
    );
}

#[cfg(feature = "v2")]
#[test]
fn a_scheduled_wakeup_is_not_assumed_absent_from_the_native_task_inventory() {
    let mut claude = claude();
    claude.message(&json!({"type":"system","subtype":"init","claude_code_version":"2.1.203"}));
    let work = backgrounds(&claude.message(&json!({"type":"assistant","uuid":"schedule","message":{"id":"m","content":[{"type":"tool_use","id":"cron","name":"CronCreate","input":{"cron":"0 0 * * *","prompt":"work"}}]}}))).expect("scheduled work needs a conservative guard");
    assert!(!work.as_array().unwrap().is_empty());
    assert!(
        backgrounds(
            &claude
                .message(&json!({"type":"system","subtype":"background_tasks_changed","tasks":[]}))
        )
        .is_none()
    );
}

#[cfg(feature = "v2")]
#[test]
fn detached_work_is_reported_before_the_foreground_turn_ends() {
    let mut claude = claude();
    claude.message(&json!({"type":"system","subtype":"init","claude_code_version":"2.1.203"}));
    prompt(&mut claude, "p", "work");
    claude.message(&json!({"type":"user","isReplay":true,"uuid":"p","message":{"role":"user","content":[{"type":"text","text":"work"}]}}));
    claude.message(&json!({"type":"system","subtype":"task_started","task_id":"worker","is_backgrounded":false}));
    let events = claude.message(&json!({"type":"result","subtype":"success","is_error":false}));
    let background = events
        .iter()
        .position(
            |event| matches!(event,AgentEvent::Background{work:Some(work)} if !work.is_empty()),
        )
        .unwrap();
    let ended = events
        .iter()
        .position(|event| matches!(event, AgentEvent::TurnEnded { .. }))
        .unwrap();
    assert!(
        background < ended,
        "the idle snapshot must already include detached work: {events:?}"
    );
}

#[cfg(feature = "v2")]
#[test]
fn inventory_absence_keeps_work_live_until_a_terminal_frame() {
    let mut claude = claude();
    claude.message(&json!({"type":"system","subtype":"task_started","task_id":"background","is_backgrounded":true}));
    assert_ne!(
        backgrounds(
            &claude
                .message(&json!({"type":"system","subtype":"background_tasks_changed","tasks":[]}))
        ),
        Some(json!([]))
    );
}

#[cfg(feature = "v2")]
#[test]
fn metadata_after_completion_does_not_resurrect_a_finished_background_task() {
    let mut claude = claude();
    claude.message(&json!({"type":"system","subtype":"init","claude_code_version":"2.1.203"}));
    claude.message(&json!({"type":"system","subtype":"task_started","task_id":"background","is_backgrounded":true}));
    claude.message(&json!({"type":"system","subtype":"task_notification","task_id":"background","status":"completed"}));
    assert!(backgrounds(&claude.message(&json!({"type":"system","subtype":"task_updated","task_id":"background","patch":{"review_warning":true}}))).is_none());
}

#[cfg(feature = "v2")]
#[test]
fn a_foreground_task_once_listed_as_background_survives_inventory_absence() {
    for (started, listed) in [
        (None, None),
        (Some("run"), None),
        (None, Some("run")),
        (Some("run"), Some("run")),
    ] {
        let mut claude = claude();
        claude.message(&json!({"type":"system","subtype":"task_started","task_id":"worker","run_id":started,"is_backgrounded":false}));
        claude.message(&json!({"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"worker","run_id":listed,"task_type":"local_agent"}]}));
        assert_ne!(
            backgrounds(&claude.message(
                &json!({"type":"system","subtype":"background_tasks_changed","tasks":[]})
            )),
            Some(json!([])),
            "started={started:?}, listed={listed:?}"
        );
    }
}

#[cfg(feature = "v2")]
#[test]
fn a_start_frame_after_its_inventory_keeps_the_known_background_membership() {
    for (started, listed) in [
        (None, None),
        (Some("run"), None),
        (None, Some("run")),
        (Some("run"), Some("run")),
    ] {
        let mut claude = claude();
        claude.message(&json!({"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"worker","run_id":listed,"task_type":"local_agent"}]}));
        claude.message(
            &json!({"type":"system","subtype":"task_started","task_id":"worker","run_id":started}),
        );
        assert_ne!(
            backgrounds(&claude.message(
                &json!({"type":"system","subtype":"background_tasks_changed","tasks":[]})
            )),
            Some(json!([])),
            "started={started:?}, listed={listed:?}"
        );
    }
}

#[cfg(feature = "v2")]
#[test]
fn late_starts_and_updates_cannot_replace_a_newer_background_run() {
    let mut claude = claude();
    claude.message(&json!({"type":"system","subtype":"init","claude_code_version":"2.1.203"}));
    claude.message(&json!({"type":"system","subtype":"task_started","task_id":"worker","run_id":"r2","is_backgrounded":true}));
    assert!(backgrounds(&claude.message(&json!({"type":"system","subtype":"task_started","task_id":"worker","run_id":"r1","is_backgrounded":true}))).is_none());
    assert!(backgrounds(&claude.message(&json!({"type":"system","subtype":"task_notification","task_id":"worker","run_id":"r1","status":"completed"}))).is_none());
    assert_eq!(backgrounds(&claude.message(&json!({"type":"system","subtype":"task_notification","task_id":"worker","run_id":"r2","status":"completed"}))),Some(json!([])));
}

#[cfg(feature = "v2")]
#[test]
fn a_task_terminal_without_a_run_id_falls_back_to_its_task_id() {
    let mut claude = claude();
    claude.message(&json!({"type":"system","subtype":"init","claude_code_version":"2.1.203"}));
    claude.message(&json!({"type":"system","subtype":"task_started","task_id":"worker","run_id":"r1","is_backgrounded":true}));
    assert_eq!(backgrounds(&claude.message(&json!({"type":"system","subtype":"task_notification","task_id":"worker","status":"completed"}))),Some(json!([])));
}

#[cfg(feature = "v2")]
#[test]
fn a_duplicate_start_after_a_known_run_finished_does_not_resurrect_it() {
    let mut claude = claude();
    claude.message(&json!({"type":"system","subtype":"init","claude_code_version":"2.1.203"}));
    let start = json!({"type":"system","subtype":"task_started","task_id":"worker","run_id":"r1","is_backgrounded":true});
    claude.message(&start);
    claude.message(&json!({"type":"system","subtype":"task_notification","task_id":"worker","run_id":"r1","status":"completed"}));
    assert!(backgrounds(&claude.message(&start)).is_none());
}

#[cfg(feature = "v2")]
#[test]
fn late_progress_without_a_run_id_keeps_finished_tasks_finished() {
    for run in [None, Some("r1")] {
        let mut claude = claude();
        claude.message(&json!({"type":"system","subtype":"init","claude_code_version":"2.1.203"}));
        claude.message(&json!({"type":"system","subtype":"task_started","task_id":"worker","run_id":run,"is_backgrounded":true}));
        claude.message(&json!({"type":"system","subtype":"task_notification","task_id":"worker","run_id":run,"status":"completed"}));
        assert!(
            backgrounds(
                &claude.message(
                    &json!({"type":"system","subtype":"task_progress","task_id":"worker"})
                )
            )
            .is_none(),
            "run={run:?}"
        );
    }
}

#[cfg(feature = "v2")]
#[test]
fn inventory_absence_does_not_let_late_start_frames_change_the_run() {
    let mut claude = claude();
    let start = json!({"type":"system","subtype":"task_started","task_id":"worker","run_id":"r1","is_backgrounded":true});
    claude.message(&start);
    claude.message(&json!({"type":"system","subtype":"background_tasks_changed","tasks":[]}));
    assert!(backgrounds(&claude.message(&start)).is_none());
}

#[cfg(feature = "v2")]
#[test]
fn a_paused_task_is_preserved_and_can_resume_the_same_run_after_leaving_the_native_inventory() {
    for pause_first in [true, false] {
        let mut claude = claude();
        claude.message(&json!({"type":"system","subtype":"init","claude_code_version":"2.1.203"}));
        let mut current = backgrounds(&claude.message(&json!({"type":"system","subtype":"task_started","task_id":"worker","run_id":"r1","is_backgrounded":true}))).unwrap();
        let paused = json!({"type":"system","subtype":"task_updated","task_id":"worker","run_id":"r1","patch":{"status":"paused"}});
        let empty = json!({"type":"system","subtype":"background_tasks_changed","tasks":[]});
        for message in if pause_first {
            [&paused, &empty]
        } else {
            [&empty, &paused]
        } {
            if let Some(work) = backgrounds(&claude.message(message)) {
                current = work;
            }
            assert!(
                !current.as_array().unwrap().is_empty(),
                "each intermediate state must preserve work: pause_first={pause_first}, message={message}"
            );
        }
        assert!(
            !current.as_array().unwrap().is_empty(),
            "paused work remains live: pause_first={pause_first}"
        );
        let running = json!({"type":"system","subtype":"task_updated","task_id":"worker","run_id":"r1","patch":{"status":"running"}});
        claude.message(&running);
        claude.message(&json!({"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"worker","run_id":"r1","task_type":"local_agent"}]}));
        assert_eq!(backgrounds(&claude.message(&json!({"type":"system","subtype":"task_notification","task_id":"worker","run_id":"r1","status":"completed"}))),Some(json!([])),"pause_first={pause_first}");
    }
}

#[cfg(feature = "v2")]
#[test]
fn an_inventory_with_an_old_run_cannot_remove_other_work_started_after_that_snapshot() {
    let mut claude = claude();
    for (task, run) in [("first", "r2"), ("second", "r1")] {
        claude.message(&json!({"type":"system","subtype":"task_started","task_id":task,"run_id":run,"is_backgrounded":true}));
    }
    claude.message(&json!({"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"first","run_id":"r1","task_type":"local_agent"}]}));
    let work = backgrounds(&claude.message(&json!({"type":"system","subtype":"task_notification","task_id":"first","run_id":"r2","status":"completed"}))).unwrap();
    assert_eq!(work.as_array().unwrap().len(), 1);
    assert_eq!(work[0]["taskId"], "second");
}

#[cfg(feature = "v2")]
#[test]
fn an_unrecognized_task_state_does_not_turn_into_an_empty_background_report() {
    for subtype in ["task_updated", "task_notification"] {
        let mut claude = claude();
        claude.message(&json!({"type":"system","subtype":"init","claude_code_version":"2.1.203"}));
        claude.message(&json!({"type":"system","subtype":"task_started","task_id":"worker","run_id":"r1","is_backgrounded":true}));
        let mut state = json!({"type":"system","subtype":subtype,"task_id":"worker","run_id":"r1"});
        if subtype == "task_updated" {
            state["patch"] = json!({"status":"future-paused"});
        } else {
            state["status"] = json!("future-paused");
        }
        let before = backgrounds(&claude.message(&state)).unwrap();
        let work = backgrounds(
            &claude
                .message(&json!({"type":"system","subtype":"background_tasks_changed","tasks":[]})),
        )
        .unwrap_or(before);
        assert!(!work.as_array().unwrap().is_empty(), "subtype={subtype}");
    }
}
#[cfg(feature = "v2")]
#[test]
fn once_listed_background_work_stays_visible_during_a_foreground_turn_too() {
    let mut claude = claude();
    prompt(&mut claude, "p", "work");
    claude.message(&json!({"type":"user","isReplay":true,"uuid":"p","message":{"role":"user","content":[{"type":"text","text":"work"}]}}));
    claude.message(&json!({"type":"system","subtype":"task_started","task_id":"worker","run_id":"r1","is_backgrounded":false}));
    let current = backgrounds(&claude.message(&json!({"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"worker","run_id":"r1"}]}))).unwrap();
    let work = backgrounds(
        &claude.message(&json!({"type":"system","subtype":"background_tasks_changed","tasks":[]})),
    )
    .unwrap_or(current);
    assert!(!work.as_array().unwrap().is_empty());
}

#[cfg(feature = "v2")]
#[test]
fn a_finished_run_cannot_be_revived_by_runless_inventory_or_running_updates() {
    for message in [
        json!({"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"worker"}]}),
        json!({"type":"system","subtype":"task_updated","task_id":"worker","patch":{"status":"running"}}),
    ] {
        let mut claude = claude();
        claude.message(&json!({"type":"system","subtype":"init","claude_code_version":"2.1.203"}));
        claude.message(&json!({"type":"system","subtype":"task_started","task_id":"worker","run_id":"r1","is_backgrounded":true}));
        claude.message(&json!({"type":"system","subtype":"task_notification","task_id":"worker","run_id":"r1","status":"completed"}));
        assert!(
            backgrounds(&claude.message(&message)).is_none(),
            "{message}"
        );
    }
}

#[cfg(feature = "v2")]
#[test]
fn restarting_the_native_process_does_not_forget_unresolved_background_work() {
    for crash in [false, true] {
        let mut claude = claude();
        let init = json!({"type":"system","subtype":"init","claude_code_version":"2.1.203"});
        claude.message(&init);
        claude.message(&json!({"type":"system","subtype":"task_started","task_id":"worker","run_id":"r1","is_backgrounded":true}));
        if crash {
            claude.exited();
        } else {
            claude.restarted();
        }
        let work = backgrounds(&claude.message(&init)).unwrap();
        assert!(!work.as_array().unwrap().is_empty(), "crash={crash}");
    }
}

#[cfg(feature = "v2")]
#[test]
fn unknown_delayed_updates_do_not_make_finished_runs_uncertain() {
    for subtype in ["task_updated", "task_notification"] {
        let mut claude = claude();
        claude.message(&json!({"type":"system","subtype":"init","claude_code_version":"2.1.203"}));
        claude.message(&json!({"type":"system","subtype":"task_started","task_id":"worker","run_id":"r1","is_backgrounded":true}));
        claude.message(&json!({"type":"system","subtype":"task_notification","task_id":"worker","run_id":"r1","status":"completed"}));
        let mut message = json!({"type":"system","subtype":subtype,"task_id":"worker"});
        if subtype == "task_updated" {
            message["patch"] = json!({"status":"future-status"});
        } else {
            message["status"] = json!("future-status");
        }
        assert!(
            backgrounds(&claude.message(&message)).is_none(),
            "{message}"
        );
    }
}

/// The background list after each of `messages`, as the session last
/// heard it: `None` until a snapshot is told.
#[cfg(feature = "v2")]
fn background_after(claude: &mut Claude, messages: &[Value]) -> Option<Value> {
    let mut current = None;
    for message in messages {
        if let Some(work) = backgrounds(&claude.message(message)) {
            current = Some(work);
        }
    }
    current
}

#[cfg(feature = "v2")]
fn native_state(state: &str) -> Value {
    json!({"type":"system","subtype":"session_state_changed","state":state})
}

#[cfg(feature = "v2")]
fn inventory(tasks: Value) -> Value {
    json!({"type":"system","subtype":"background_tasks_changed","tasks":tasks})
}

#[cfg(feature = "v2")]
fn init() -> Value {
    json!({"type":"system","subtype":"init","claude_code_version":"2.1.203"})
}

#[cfg(feature = "v2")]
fn unreported() -> Value {
    json!({"type":"_acp-adapter/unreported-work","reason":"uncertain"})
}

#[cfg(feature = "v2")]
#[test]
fn coverage_lost_to_a_frame_naming_no_task_returns_once_claude_code_is_next_idle() {
    for unplaced in [
        json!({"type":"system","subtype":"task_progress"}),
        json!({"type":"system","subtype":"task_started","is_backgrounded":true}),
        json!({"type":"system","subtype":"task_notification","task_id":"","status":"completed"}),
        native_state("future-state"),
    ] {
        let mut claude = claude();
        claude.message(&init());
        assert_eq!(
            background_after(&mut claude, std::slice::from_ref(&unplaced)),
            Some(json!([unreported()])),
            "{unplaced}"
        );
        assert_eq!(
            background_after(
                &mut claude,
                &[native_state("running"), native_state("idle")]
            ),
            Some(json!([])),
            "{unplaced}"
        );
        assert_eq!(
            background_after(
                &mut claude,
                &[
                    native_state("running"),
                    unplaced.clone(),
                    native_state("idle")
                ]
            ),
            Some(json!([])),
            "{unplaced} while Claude Code runs"
        );
    }
}

#[cfg(feature = "v2")]
#[test]
fn work_lost_track_of_during_a_turn_of_claude_code_s_own_is_uncertain_once_the_turn_ends() {
    let mut claude = claude();
    let turn = [
        native_state("running"),
        init(),
        json!({"type":"system","subtype":"task_started","is_backgrounded":true}),
    ];
    assert_eq!(
        background_after(&mut claude, &turn),
        Some(json!([{"type":"_acp-adapter/unreported-work","reason":"native_running"}]))
    );
    assert_eq!(
        background_after(
            &mut claude,
            &[json!({"type":"result","subtype":"success","is_error":false})]
        ),
        Some(json!([unreported()]))
    );
}

#[cfg(feature = "v2")]
#[test]
fn coverage_lost_to_an_unreadable_inventory_returns_only_with_a_readable_one() {
    for unreadable in [json!(null), json!("tasks"), json!(vec![json!({}); 1025])] {
        let mut claude = claude();
        claude.message(&init());
        claude.message(&inventory(unreadable.clone()));
        assert_eq!(
            background_after(
                &mut claude,
                &[native_state("running"), native_state("idle")]
            ),
            Some(json!([unreported()])),
            "idle alone cannot vouch for an inventory it could not read"
        );
        assert_eq!(
            background_after(&mut claude, &[inventory(json!([]))]),
            Some(json!([]))
        );
    }
}

#[cfg(feature = "v2")]
#[test]
fn an_idle_told_before_coverage_was_lost_does_not_bring_it_back() {
    let mut claude = claude();
    claude.message(&init());
    claude.message(&native_state("idle"));
    claude.message(&json!({"type":"system","subtype":"task_progress"}));
    assert_eq!(
        background_after(&mut claude, &[inventory(json!([]))]),
        None,
        "nothing changed: the unknown work stays listed"
    );
    assert_eq!(
        background_after(&mut claude, &[native_state("running")]),
        Some(json!([{"type":"_acp-adapter/unreported-work","reason":"native_running"}]))
    );
    assert_eq!(
        background_after(&mut claude, &[native_state("idle")]),
        Some(json!([]))
    );
}

#[cfg(feature = "v2")]
#[test]
fn coverage_does_not_return_while_the_inventory_lists_work_the_tracker_cannot_place() {
    let mut claude = claude();
    claude.message(&init());
    claude.message(&json!({"type":"system","subtype":"task_started","task_id":"worker","run_id":"r1","is_backgrounded":true}));
    claude.message(&json!({"type":"system","subtype":"task_notification","task_id":"worker","run_id":"r1","status":"completed"}));
    claude.message(&json!({"type":"system","subtype":"task_progress"}));
    claude.message(&inventory(json!([{"task_id":"worker"}])));
    assert_eq!(
        background_after(
            &mut claude,
            &[native_state("running"), native_state("idle")]
        ),
        Some(json!([unreported()]))
    );
    assert_eq!(
        background_after(&mut claude, &[inventory(json!([]))]),
        Some(json!([]))
    );
}

#[cfg(feature = "v2")]
#[test]
fn coverage_does_not_return_while_the_inventory_lists_a_run_of_a_tracked_task_it_cannot_read() {
    let mut claude = claude();
    claude.message(&init());
    claude.message(&json!({"type":"system","subtype":"task_started","task_id":"worker","run_id":"r1","is_backgrounded":true}));
    claude.message(&inventory(json!([{"task_id":"worker","run_id":42}])));
    background_after(
        &mut claude,
        &[native_state("running"), native_state("idle")],
    );
    let after = background_after(
        &mut claude,
        &[
            json!({"type":"system","subtype":"task_notification","task_id":"worker","run_id":"r1","status":"completed"}),
        ],
    );
    assert!(
        after.is_none_or(|work| work.as_array().unwrap().contains(&unreported())),
        "the unreadable run may still be running"
    );
}

#[cfg(feature = "v2")]
#[test]
fn a_later_run_in_an_unknown_state_stays_guarded_past_the_earlier_run_s_end() {
    let mut claude = claude();
    claude.message(&init());
    claude.message(&json!({"type":"system","subtype":"task_started","task_id":"worker","run_id":"r1","is_backgrounded":true}));
    claude.message(&json!({"type":"system","subtype":"task_notification","task_id":"worker","run_id":"r2","status":"future-paused"}));
    let after = background_after(
        &mut claude,
        &[
            json!({"type":"system","subtype":"task_notification","task_id":"worker","run_id":"r1","status":"completed"}),
        ],
    );
    assert!(
        after.is_none_or(|work| work.as_array().unwrap().contains(&unreported())),
        "run r2 has not ended"
    );
    assert_eq!(
        background_after(
            &mut claude,
            &[
                json!({"type":"system","subtype":"task_notification","task_id":"worker","run_id":"r2","status":"completed"})
            ]
        ),
        Some(json!([]))
    );
}

#[cfg(feature = "v2")]
#[test]
fn a_terminal_frame_naming_no_run_ends_the_doubt_on_the_task_s_run() {
    let mut claude = claude();
    claude.message(&init());
    claude.message(&json!({"type":"system","subtype":"task_started","task_id":"worker","run_id":"r1","is_backgrounded":true}));
    claude.message(&json!({"type":"system","subtype":"task_notification","task_id":"worker","run_id":"r1","status":"future-paused"}));
    assert_eq!(
        background_after(
            &mut claude,
            &[
                json!({"type":"system","subtype":"task_notification","task_id":"worker","status":"completed"})
            ]
        ),
        Some(json!([]))
    );
}

#[cfg(feature = "v2")]
#[test]
fn a_task_in_a_state_the_tracker_does_not_know_stays_guarded_until_its_terminal_frame() {
    for (started, subtype) in [
        (true, "task_updated"),
        (true, "task_notification"),
        (false, "task_updated"),
        (false, "task_notification"),
    ] {
        let mut claude = claude();
        claude.message(&init());
        if started {
            claude.message(&json!({"type":"system","subtype":"task_started","task_id":"worker","run_id":"r1","is_backgrounded":true}));
        }
        let mut state = json!({"type":"system","subtype":subtype,"task_id":"worker","run_id":"r1"});
        if subtype == "task_updated" {
            state["patch"] = json!({"status":"future-paused"});
        } else {
            state["status"] = json!("future-paused");
        }
        claude.message(&state);
        let guarded = background_after(
            &mut claude,
            &[
                native_state("running"),
                native_state("idle"),
                inventory(json!([])),
            ],
        );
        assert!(
            guarded.is_none_or(|work| work.as_array().unwrap().contains(&unreported())),
            "started={started}, subtype={subtype}"
        );
        assert_eq!(
            background_after(
                &mut claude,
                &[
                    json!({"type":"system","subtype":"task_notification","task_id":"worker","run_id":"r1","status":"completed"})
                ]
            ),
            Some(json!([])),
            "started={started}, subtype={subtype}"
        );
    }
}

#[cfg(feature = "v2")]
#[test]
fn scheduled_work_stays_guarded_after_claude_code_is_idle() {
    let mut claude = claude();
    claude.message(&init());
    claude.message(&json!({"type":"assistant","uuid":"schedule","message":{"id":"m","content":[{"type":"tool_use","id":"cron","name":"CronCreate","input":{"cron":"0 0 * * *","prompt":"work"}}]}}));
    assert_eq!(
        background_after(
            &mut claude,
            &[
                native_state("running"),
                native_state("idle"),
                inventory(json!([]))
            ]
        ),
        Some(json!([unreported()]))
    );
}

#[cfg(feature = "v2")]
#[test]
fn a_process_that_ends_with_nothing_running_leaves_the_background_list_empty() {
    let mut claude = claude();
    claude.message(&init());
    claude.message(&native_state("running"));
    claude.message(&native_state("idle"));
    assert!(
        claude.exited().is_empty(),
        "the empty list told last still stands"
    );
    assert_eq!(
        background_after(&mut claude, &[init(), native_state("idle")]),
        None,
        "the next process has nothing new to tell"
    );
}

#[cfg(feature = "v2")]
#[test]
fn a_process_that_ends_while_work_may_run_leaves_the_work_unaccounted_for_good() {
    for (state, unplaced) in [("running", false), ("idle", true)] {
        let mut claude = claude();
        claude.message(&init());
        claude.message(&native_state(state));
        if unplaced {
            claude.message(&json!({"type":"system","subtype":"task_progress"}));
        }
        assert_eq!(claude.exited(), [AgentEvent::Background { work: None }]);
        let work = background_after(
            &mut claude,
            &[
                init(),
                native_state("running"),
                native_state("idle"),
                inventory(json!([])),
            ],
        );
        assert_eq!(work, Some(json!([unreported()])), "state={state}");
    }
}

#[cfg(feature = "v2")]
#[test]
fn configuration_is_ready_only_after_both_startup_control_replies_and_resets_on_exit() {
    for reversed in [false, true] {
        let mut claude = claude();
        let calls = claude.started();
        let replies = [
            json!({"type":"control_response","response":{"subtype":"success","request_id":calls[0]["request_id"],"response":{"models":[]}}}),
            json!({"type":"control_response","response":{"subtype":"success","request_id":calls[1]["request_id"],"response":{"applied":{"model":"opus","effort":"medium"}}}}),
        ];
        let first = if reversed { 1 } else { 0 };
        assert!(
            !claude
                .message(&replies[first])
                .iter()
                .any(|event| matches!(event, AgentEvent::ConfigurationReady { ready: true }))
        );
        let events = claude.message(&replies[1 - first]);
        assert!(matches!(
            events.last(),
            Some(AgentEvent::ConfigurationReady { ready: true })
        ));
        assert!(
            claude
                .message(&json!({"type":"ignored"}))
                .iter()
                .all(|event| !matches!(event, AgentEvent::ConfigurationReady { .. }))
        );
        assert!(
            claude
                .exited()
                .iter()
                .any(|event| matches!(event, AgentEvent::ConfigurationReady { ready: false }))
        );
    }
}

#[test]
fn a_prompt_asked_back_from_a_claude_code_restarted_is_given_back_and_not_written_again() {
    let mut claude = claude();
    prompt(&mut claude, "p1", "hi");
    prompt(&mut claude, "p2", "also");
    recall(&mut claude, "p2");
    let restarted = claude.restarted();
    assert_eq!(
        restarted[0],
        ToClaude::Recalled {
            id: PromptId("p2".into()),
            recalled: true,
        }
    );
    let rewritten: Vec<Value> = restarted
        .into_iter()
        .filter_map(|out| match out {
            ToClaude::Write(message) => Some(message["uuid"].clone()),
            _ => None,
        })
        .collect();
    assert_eq!(rewritten, [json!("p1")]);
}

#[test]
fn a_prompt_asked_back_from_a_claude_code_that_exits_is_left_to_the_session_s_exit() {
    let mut claude = claude();
    prompt(&mut claude, "p1", "hi");
    claude
        .message(&json!({ "type": "command_lifecycle", "command_uuid": "p1", "state": "started" }));
    prompt(&mut claude, "p2", "also");
    recall(&mut claude, "p2");
    assert!(claude.ended().is_empty());
    assert_eq!(claude.exited(), [AgentEvent::Exited]);
}

/// The v2-only updates among `events`, as JSON.
#[cfg(feature = "v2")]
fn v2_updates(events: &[AgentEvent]) -> Vec<Value> {
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::V2Update { update, .. } => serde_json::to_value(update).ok(),
            _ => None,
        })
        .collect()
}

#[cfg(feature = "v2")]
#[test]
fn a_thought_says_when_claude_code_started_and_stopped_it() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NOW: AtomicU64 = AtomicU64::new(0);
    let mut claude = Claude::with_clock(SessionId::new("s"), PathBuf::from("/work"), || {
        NOW.load(Ordering::SeqCst)
    });
    let stream = |claude: &mut Claude, now: u64, event: Value| {
        NOW.store(now, Ordering::SeqCst);
        claude.message(&json!({ "type": "stream_event", "api_message_id": "m1", "event": event }))
    };
    stream(
        &mut claude,
        1,
        json!({ "type": "message_start", "message": { "id": "m1", "usage": {} } }),
    );
    let started = stream(
        &mut claude,
        10,
        json!({ "type": "content_block_start", "index": 0,
        "content_block": { "type": "thinking", "thinking": "" } }),
    );
    assert_eq!(v2_updates(&started), Vec::<Value>::new(), "no thought yet");
    let thought = stream(
        &mut claude,
        11,
        json!({ "type": "content_block_delta", "index": 0,
        "delta": { "type": "thinking_delta", "thinking": "hmm" } }),
    );
    assert_eq!(
        v2_updates(&thought),
        [
            json!({ "sessionUpdate": "agent_thought", "messageId": "m1/thinking",
            "_meta": { "acpAdapter": { "startedAt": 10 } } })
        ]
    );
    let more = stream(
        &mut claude,
        12,
        json!({ "type": "content_block_delta", "index": 0,
        "delta": { "type": "thinking_delta", "thinking": " more" } }),
    );
    assert_eq!(v2_updates(&more), Vec::<Value>::new(), "told once");
    let stopped = stream(
        &mut claude,
        20,
        json!({ "type": "content_block_stop", "index": 0 }),
    );
    assert_eq!(
        v2_updates(&stopped),
        [
            json!({ "sessionUpdate": "agent_thought", "messageId": "m1/thinking",
            "_meta": { "acpAdapter": { "startedAt": 10, "endedAt": 20 } } })
        ]
    );
}

#[cfg(feature = "v2")]
#[test]
fn a_thought_without_text_says_no_time() {
    let mut claude = claude();
    let stream = |claude: &mut Claude, event: Value| {
        claude.message(&json!({ "type": "stream_event", "api_message_id": "m1", "event": event }))
    };
    let mut events = stream(
        &mut claude,
        json!({ "type": "message_start", "message": { "id": "m1", "usage": {} } }),
    );
    events.extend(stream(
        &mut claude,
        json!({ "type": "content_block_start", "index": 0,
        "content_block": { "type": "thinking", "thinking": "" } }),
    ));
    events.extend(stream(
        &mut claude,
        json!({ "type": "content_block_stop", "index": 0 }),
    ));
    assert_eq!(v2_updates(&events), Vec::<Value>::new());
}

#[cfg(feature = "v2")]
#[test]
fn a_recorded_thought_says_when_it_ended() {
    let mut claude = claude();
    let events = claude.message(&json!({ "type": "assistant", "timestamp": "2026-12-05T16:54:02.014Z",
        "message": { "id": "m1", "role": "assistant", "content": [{ "type": "thinking", "thinking": "Off-by-one." }] } }));
    assert_eq!(
        v2_updates(&events),
        [
            json!({ "sessionUpdate": "agent_thought", "messageId": "m1/thinking",
            "_meta": { "acpAdapter": { "endedAt": millis("2026-12-05T16:54:02.014Z") } } })
        ]
    );
}

/// The updates among `events`, without the times compactions and subagents
/// say they ran.
fn untimed(events: &[AgentEvent]) -> Vec<(String, SessionUpdate)> {
    updates(events)
        .into_iter()
        .map(|(session, mut update)| {
            match &mut update {
                SessionUpdate::CompactionUpdate(update) => {
                    update.meta = crate::acp::schema::MaybeUndefined::Undefined
                }
                SessionUpdate::SubagentUpdate(update) => {
                    update.meta = crate::acp::schema::MaybeUndefined::Undefined
                }
                _ => {}
            }
            (session, update)
        })
        .collect()
}

/// The times an update says it ran.
fn times(events: &[AgentEvent]) -> Vec<Value> {
    updates(events)
        .into_iter()
        .filter(|(_, update)| {
            matches!(
                update,
                SessionUpdate::CompactionUpdate(_) | SessionUpdate::SubagentUpdate(_)
            )
        })
        .map(|(_, update)| serde_json::to_value(update).unwrap()["_meta"]["acpAdapter"].clone())
        .collect()
}

#[test]
fn a_compaction_says_when_it_ran() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NOW: AtomicU64 = AtomicU64::new(0);
    let mut claude = Claude::with_clock(SessionId::new("s"), PathBuf::from("/work"), || {
        NOW.load(Ordering::SeqCst)
    });
    NOW.store(100, Ordering::SeqCst);
    let started = claude.message(&status(json!("compacting")));
    assert_eq!(times(&started), [json!({ "startedAt": 100 })]);
    NOW.store(150, Ordering::SeqCst);
    let mut succeeded = status(Value::Null);
    succeeded["compact_result"] = json!("success");
    let ended = claude.message(&succeeded);
    assert_eq!(times(&ended), [json!({ "startedAt": 100, "endedAt": 150 })]);
    NOW.store(160, Ordering::SeqCst);
    claude.message(&boundary("b1"));
    let summary = claude.message(&compact_summary("u1", json!("Summary")));
    assert_eq!(
        times(&summary),
        [json!({ "startedAt": 100, "endedAt": 150 })],
        "the summary repeats when it ran"
    );
}

#[test]
fn a_replayed_compaction_starts_its_recorded_duration_before_its_boundary() {
    let mut claude = claude();
    let recorded = json!({
        "type": "system", "subtype": "compact_boundary", "uuid": "b1",
        "timestamp": "2026-12-05T16:54:07.500Z",
        "compactMetadata": { "trigger": "auto", "preTokens": 180_000, "durationMs": 50_188 },
    });
    let end = millis("2026-12-05T16:54:07.500Z").unwrap();
    assert_eq!(
        times(&claude.message(&recorded)),
        [json!({ "startedAt": end - 50_188, "endedAt": end })]
    );
    let mut unknown = recorded.clone();
    unknown["uuid"] = json!("b2");
    unknown["compactMetadata"] = json!({ "trigger": "manual", "preTokens": 24_000 });
    assert_eq!(
        times(&claude.message(&unknown)),
        [json!({ "endedAt": end })],
        "without its duration, when it started is unknown"
    );
}

#[test]
fn a_subagent_says_when_it_ran() {
    let stamped = |mut message: Value, time: &str| {
        message["timestamp"] = json!(time);
        message
    };
    let at = |time: &str| millis(time).unwrap();
    let mut claude = claude();
    let started = claude.message(&stamped(agent_use("a1", false), "2026-12-05T16:54:00.000Z"));
    assert_eq!(
        times(&started),
        [json!({ "startedAt": at("2026-12-05T16:54:00.000Z") })]
    );
    let ended = claude.message(&stamped(tool_result("a1"), "2026-12-05T16:54:09.000Z"));
    assert_eq!(
        times(&ended),
        [
            json!({ "startedAt": at("2026-12-05T16:54:00.000Z"), "endedAt": at("2026-12-05T16:54:09.000Z") })
        ]
    );

    let mut claude = Claude::new(SessionId::new("s"), PathBuf::from("/work"));
    claude.message(&stamped(agent_use("b1", true), "2026-12-05T17:00:00.000Z"));
    claude.message(&stamped(launched("b1", "t1"), "2026-12-05T17:00:01.000Z"));
    let ended = claude.message(&stamped(
        task_notification("t1", Some("b1"), "completed"),
        "2026-12-05T17:05:00.000Z",
    ));
    assert_eq!(
        times(&ended),
        [
            json!({ "startedAt": at("2026-12-05T17:00:00.000Z"), "endedAt": at("2026-12-05T17:05:00.000Z") })
        ],
        "a background subagent ends when its task does"
    );
}

#[test]
fn usage_is_told_after_each_model_message_once_the_window_is_known() {
    let mut claude = claude();
    let usage = |events: &[AgentEvent]| -> Vec<(u64, u64, bool)> {
        updates(events)
            .into_iter()
            .filter_map(|(_, update)| match update {
                SessionUpdate::UsageUpdate(usage) => {
                    Some((usage.used, usage.size, usage.cost.is_some()))
                }
                _ => None,
            })
            .collect()
    };
    let message = |claude: &mut Claude, id: &str, input: u64| {
        claude.message(&json!({ "type": "stream_event", "api_message_id": id,
            "event": { "type": "message_start", "message": { "id": id, "usage": { "input_tokens": input } } } }));
        claude.message(&json!({ "type": "stream_event", "api_message_id": id,
            "event": { "type": "message_delta", "usage": { "input_tokens": input, "output_tokens": 10 } } }))
    };
    assert_eq!(
        usage(&message(&mut claude, "m1", 100)),
        [],
        "the window is not known yet"
    );
    claude.message(&json!({
        "type": "result", "subtype": "success", "is_error": false, "total_cost_usd": 0.5,
        "modelUsage": { "claude-opus-5-5": { "contextWindow": 1000000 } },
    }));
    assert_eq!(
        usage(&message(&mut claude, "m2", 200)),
        [(210, 1_000_000, false)],
        "told as it goes, its cost only at the turn's end"
    );
}

#[cfg(feature = "v2")]
#[test]
fn a_background_subagent_is_listed_as_its_child_session() {
    let mut claude = claude();
    claude.message(&agent_use("a1", true));
    let started = claude.message(&task_started("t1", "a1", true));
    assert_eq!(
        backgrounds(&started),
        Some(json!([{ "type": "subagent", "sessionId": "s/a1" }]))
    );
}

#[test]
fn a_background_subagent_s_report_reaches_the_client_after_its_task_update_ended_it() {
    let mut claude = claude();
    claude.message(&agent_use("a1", true));
    claude.message(&task_started("t1", "a1", true));
    claude.message(&launched("a1", "t1"));
    claude.message(
        &json!({ "type": "system", "subtype": "task_updated", "task_id": "t1",
        "patch": { "status": "completed" } }),
    );
    let mut notification = task_notification("t1", Some("a1"), "completed");
    notification["summary"] = json!("Said hello");
    let reported = claude.message(&notification);
    let [(_, SessionUpdate::SubagentUpdate(update))] = &updates(&reported)[..] else {
        panic!("the subagent's report: {reported:?}")
    };
    assert_eq!(
        update.state,
        crate::acp::schema::MaybeUndefined::Undefined,
        "its end was told already"
    );
    assert_eq!(
        serde_json::to_value(update).unwrap()["_meta"]["acpAdapter"]["summary"],
        "Said hello"
    );
    assert_eq!(
        updates(&claude.message(&notification)),
        [],
        "a report is told once"
    );
}

#[test]
fn a_background_subagent_s_end_carries_its_summary_and_usage() {
    let mut claude = claude();
    claude.message(&agent_use("a1", true));
    claude.message(&task_started("t1", "a1", true));
    claude.message(&launched("a1", "t1"));
    let mut notification = task_notification("t1", Some("a1"), "completed");
    notification["summary"] = json!("Said hello");
    notification["usage"] = json!({ "total_tokens": 1200, "tool_uses": 1, "duration_ms": 10000 });
    notification["output_file"] = json!("/tmp/t1.output");
    let ended = claude.message(&notification);
    let [(_, SessionUpdate::SubagentUpdate(update))] = &updates(&ended)[..] else {
        panic!("the subagent's end: {ended:?}")
    };
    let told = &serde_json::to_value(update).unwrap()["_meta"]["acpAdapter"];
    assert_eq!(told["summary"], "Said hello");
    assert_eq!(
        told["usage"],
        json!({ "totalTokens": 1200, "toolUses": 1, "durationMs": 10000 })
    );
    assert_eq!(told.get("outputFile"), None, "a local path stays local");
}

#[cfg(feature = "v2")]
fn background_shell(claude: &mut Claude) -> Vec<AgentEvent> {
    claude.message(&json!({ "type": "assistant", "parent_tool_use_id": null,
        "message": { "id": "m1", "content": [
            { "type": "tool_use", "id": "b1", "name": "Bash",
              "input": { "command": "sleep 4; echo DONE", "run_in_background": true } },
        ] } }));
    claude.message(
        &json!({ "type": "system", "subtype": "task_started", "task_id": "bt1",
        "tool_use_id": "b1", "is_backgrounded": true, "task_type": "local_bash" }),
    )
}

#[cfg(feature = "v2")]
#[test]
fn a_background_shell_is_shown_as_a_terminal_its_tool_call_points_to() {
    let mut claude = claude();
    let started = background_shell(&mut claude);
    assert_eq!(
        v2_updates(&started),
        [
            json!({ "sessionUpdate": "terminal_update", "terminalId": "bt1",
            "command": "sleep 4; echo DONE", "cwd": "/work" })
        ]
    );
    let result = claude.message(&json!({ "type": "user", "parent_tool_use_id": null,
        "message": { "role": "user", "content": [
            { "type": "tool_result", "tool_use_id": "b1", "content": "Command running in background with ID: bt1." },
        ] } }));
    let [pointed] = &v2_updates(&result)[..] else {
        panic!("the tool call points to its terminal: {result:?}")
    };
    assert_eq!(pointed["sessionUpdate"], "tool_call_update");
    assert_eq!(pointed["toolCallId"], "b1");
    assert_eq!(
        pointed["content"].as_array().unwrap().last(),
        Some(&json!({ "type": "terminal", "terminalId": "bt1" }))
    );
}

#[cfg(feature = "v2")]
#[test]
fn a_background_shell_is_listed_as_its_terminal_not_as_a_task() {
    let mut claude = claude();
    let started = background_shell(&mut claude);
    assert_eq!(
        backgrounds(&started),
        Some(json!([{ "type": "terminal", "terminalId": "bt1" }]))
    );
}

#[cfg(feature = "v2")]
#[test]
fn a_background_shell_s_terminal_exits_when_its_task_notification_comes() {
    use base64::Engine as _;
    let mut claude = claude();
    background_shell(&mut claude);
    let updated = claude.message(
        &json!({ "type": "system", "subtype": "task_updated", "task_id": "bt1",
        "patch": { "status": "completed" } }),
    );
    assert_eq!(
        backgrounds(&updated),
        None,
        "listed until its exit is told: {updated:?}"
    );
    let notification = json!({ "type": "system", "subtype": "task_notification", "task_id": "bt1",
        "tool_use_id": "b1", "status": "completed", "output_file": "/tmp/bt1.output",
        "duration_ms": 4115 });
    assert_eq!(
        claude.output_file(&notification),
        Some(PathBuf::from("/tmp/bt1.output"))
    );
    claude.read_output(b"DONE\n\n[exited with code 0]\n".to_vec());
    let ended = claude.message(&notification);
    let exited = ended
        .iter()
        .position(|event| matches!(event, AgentEvent::V2Update { .. }))
        .expect("the terminal exits");
    let listed = ended
        .iter()
        .position(|event| matches!(event, AgentEvent::Background { .. }))
        .expect("and leaves the list");
    assert!(
        exited < listed,
        "its exit is told before it leaves the list"
    );
    assert_eq!(
        v2_updates(&ended),
        [
            json!({ "sessionUpdate": "terminal_update", "terminalId": "bt1",
            "output": { "data": base64::engine::general_purpose::STANDARD.encode("DONE\n") },
            "exitStatus": { "exitCode": 0 },
            "_meta": { "acpAdapter": { "status": "completed", "durationMs": 4115 } } })
        ]
    );
    assert!(
        !backgrounds(&ended).unwrap().to_string().contains("bt1"),
        "and no longer listed"
    );
}

#[cfg(feature = "v2")]
#[test]
fn a_background_shell_a_subagent_runs_exits_in_the_subagent_s_session() {
    let mut claude = claude();
    claude.message(&agent_use("a1", false));
    claude.message(&json!({ "type": "assistant", "parent_tool_use_id": "a1",
        "message": { "id": "m2", "content": [
            { "type": "tool_use", "id": "b1", "name": "Bash",
              "input": { "command": "sleep 4", "run_in_background": true } },
        ] } }));
    let started = claude.message(
        &json!({ "type": "system", "subtype": "task_started", "task_id": "bt1",
        "tool_use_id": "b1", "is_backgrounded": true, "task_type": "local_bash" }),
    );
    let sessions = |events: &[AgentEvent]| -> Vec<String> {
        events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::V2Update { session, .. } => Some(session.0.to_string()),
                _ => None,
            })
            .collect()
    };
    assert_eq!(sessions(&started), ["s/a1"]);
    let ended = claude.message(&json!({ "type": "system", "subtype": "task_notification",
        "task_id": "bt1", "tool_use_id": "b1", "status": "completed" }));
    assert_eq!(sessions(&ended), ["s/a1"]);
}

#[cfg(feature = "turn-usage")]
#[test]
fn a_turn_s_token_usage_is_what_its_result_counts() {
    let mut claude = claude();
    let ended = claude.message(&json!({
        "type": "result", "subtype": "success", "is_error": false, "stop_reason": "end_turn",
        "usage": { "input_tokens": 4, "cache_creation_input_tokens": 45718,
            "cache_read_input_tokens": 62419, "output_tokens": 240,
            "output_tokens_details": { "thinking_tokens": 84 } },
    }));
    let usage = ended
        .iter()
        .position(|event| matches!(event, AgentEvent::TurnUsage { .. }))
        .expect("the turn's usage is told");
    let end = ended
        .iter()
        .position(|event| matches!(event, AgentEvent::TurnEnded { .. }))
        .expect("the turn ends");
    assert!(usage < end, "before the turn ends");
    let AgentEvent::TurnUsage { usage } = &ended[usage] else {
        unreachable!()
    };
    assert_eq!(
        serde_json::to_value(usage).unwrap(),
        json!({ "totalTokens": 108_381, "inputTokens": 108_141, "outputTokens": 240,
            "thoughtTokens": 84, "cachedReadTokens": 62_419, "cachedWriteTokens": 45_718 })
    );
}

/// The result of the Bash call `id` that started the background shell of the
/// task `task`, which names the task.
#[cfg(feature = "v2")]
fn shell_launched(id: &str, task: &str) -> Value {
    json!({ "type": "user", "parent_tool_use_id": null,
        "message": { "role": "user", "content": [
            { "type": "tool_result", "tool_use_id": id,
              "content": format!("Command running in background with ID: {task}.") },
        ] },
        "tool_use_result": { "stdout": "", "stderr": "", "interrupted": false,
            "backgroundTaskId": task } })
}

#[cfg(feature = "v2")]
fn bash_use(id: &str, command: &str) -> Value {
    json!({ "type": "assistant", "parent_tool_use_id": null,
        "message": { "id": "m1", "content": [
            { "type": "tool_use", "id": id, "name": "Bash",
              "input": { "command": command, "run_in_background": true } },
        ] } })
}

#[cfg(feature = "v2")]
fn listed(task: &str, kind: &str) -> Value {
    json!({ "type": "system", "subtype": "background_tasks_changed",
        "tasks": [{ "task_id": task, "task_type": kind, "description": "Wait" }] })
}

#[cfg(feature = "v2")]
#[test]
fn a_background_shell_whose_start_names_no_tool_call_is_the_terminal_its_call_s_result_names() {
    let mut claude = claude();
    claude.message(&bash_use("b1", "sleep 4; echo DONE"));
    claude.message(&listed("bt1", "local_bash"));
    claude.message(
        &json!({ "type": "system", "subtype": "task_started", "task_id": "bt1",
        "is_backgrounded": true, "task_type": "local_bash" }),
    );
    let result = claude.message(&shell_launched("b1", "bt1"));
    let told = v2_updates(&result);
    assert_eq!(
        told.first(),
        Some(
            &json!({ "sessionUpdate": "terminal_update", "terminalId": "bt1",
            "command": "sleep 4; echo DONE", "cwd": "/work" })
        ),
        "{told:?}"
    );
    assert_eq!(
        told.last().unwrap()["content"].as_array().unwrap().last(),
        Some(&json!({ "type": "terminal", "terminalId": "bt1" })),
        "the tool call points to it"
    );
    assert_eq!(
        backgrounds(&result),
        Some(json!([{ "type": "terminal", "terminalId": "bt1" }]))
    );
    let notification = json!({ "type": "system", "subtype": "task_notification",
        "task_id": "bt1", "status": "completed", "output_file": "/tmp/bt1.output" });
    assert_eq!(
        claude.output_file(&notification),
        Some(PathBuf::from("/tmp/bt1.output")),
        "its output is read"
    );
    claude.read_output(b"DONE\n\n[exited with code 0]\n".to_vec());
    let ended = claude.message(&notification);
    assert_eq!(
        v2_updates(&ended)[0]["exitStatus"],
        json!({ "exitCode": 0 }),
        "and it exits"
    );
}

#[cfg(feature = "v2")]
#[test]
fn a_tool_call_s_result_naming_a_shell_that_is_not_running_opens_no_terminal() {
    let mut claude = claude();
    claude.message(&bash_use("b1", "sleep 4; echo DONE"));
    let result = claude.message(&shell_launched("b1", "bt1"));
    assert_eq!(
        v2_updates(&result)
            .iter()
            .filter(|update| update["sessionUpdate"] == "terminal_update")
            .count(),
        0,
        "a replayed result names a shell long gone: {result:?}"
    );
}

#[cfg(feature = "v2")]
#[test]
fn a_shell_no_tool_call_the_adapter_showed_names_stays_a_task() {
    let mut claude = claude();
    for started in [
        json!({ "type": "system", "subtype": "task_started", "task_id": "bt1",
            "is_backgrounded": true, "task_type": "local_bash" }),
        json!({ "type": "system", "subtype": "task_started", "task_id": "bt2",
            "tool_use_id": "unseen", "is_backgrounded": true, "task_type": "local_bash" }),
    ] {
        let told = claude.message(&started);
        assert_eq!(v2_updates(&told), Vec::<Value>::new(), "no command to show");
    }
    let work = backgrounds(&claude.message(&listed("bt3", "local_bash"))).unwrap();
    assert!(
        work.as_array()
            .unwrap()
            .iter()
            .all(|work| work["type"] == "_acp-adapter/task"),
        "{work}"
    );
}

#[cfg(feature = "v2")]
#[test]
fn a_background_subagent_whose_start_names_no_tool_call_is_the_child_session_its_launch_result_names()
 {
    let mut claude = claude();
    claude.message(&agent_use("a1", true));
    claude.message(&listed("t1", "local_agent"));
    assert_eq!(
        backgrounds(&claude.message(&launched("a1", "t1"))),
        Some(json!([{ "type": "subagent", "sessionId": "s/a1" }]))
    );
}

#[test]
fn a_subagent_run_resumed_by_another_tool_call_runs_its_child_session_again() {
    let mut claude = claude();
    claude.message(&agent_use("a1", true));
    claude.message(&of_run(task_started("t1", "a1", true), "r1"));
    claude.message(&launched("a1", "t1"));
    claude.message(&of_run(
        task_notification("t1", Some("a1"), "completed"),
        "r1",
    ));
    claude.message(&json!({ "type": "assistant", "parent_tool_use_id": null,
        "message": { "id": "m2", "content": [
            { "type": "tool_use", "id": "send1", "name": "SendMessage",
              "input": { "to": "t1", "message": "go on" } },
        ] } }));
    assert_eq!(
        subagent_states(&claude.message(&of_run(task_started("t1", "send1", true), "r2"))),
        [("s".into(), "s/a1".into(), json!({ "state": "running" }))],
        "the run's start names the call that resumed it"
    );
    assert_eq!(
        subagent_states(&claude.message(&of_run(
            task_notification("t1", Some("send1"), "completed"),
            "r2"
        ))),
        [(
            "s".into(),
            "s/a1".into(),
            json!({ "state": "idle", "stopReason": "end_turn" })
        )]
    );
}

#[cfg(feature = "v2")]
#[test]
fn an_agent_no_tool_call_the_adapter_showed_names_stays_a_task() {
    let mut claude = claude();
    let started = claude.message(
        &json!({ "type": "system", "subtype": "task_started", "task_id": "w1",
        "is_backgrounded": true, "task_type": "local_agent", "description": "Review" }),
    );
    assert_eq!(subagent_states(&started), []);
    assert_eq!(
        backgrounds(&started).unwrap()[0]["type"],
        "_acp-adapter/task",
        "nothing in the stream carries its steps"
    );
}

#[cfg(feature = "prompt-suggestions")]
#[test]
fn claude_code_is_asked_for_prompt_suggestions_only_for_a_client_that_offers_them() {
    for offered in [false, true] {
        let mut claude = claude();
        claude.suggest_prompts(offered);
        let written = claude.started();
        assert_eq!(written[0]["request"]["subtype"], "initialize");
        assert_eq!(
            written[0]["request"].get("promptSuggestions"),
            offered.then_some(&json!(true)),
            "offered: {offered}"
        );
    }
}

#[cfg(feature = "prompt-suggestions")]
#[test]
fn a_prompt_suggestion_is_the_prompt_suggested_as_its_text() {
    let mut claude = claude();
    let events = claude.message(&json!({
        "type": "prompt_suggestion", "suggestion": "run the tests",
        "uuid": "u1", "session_id": "s",
    }));
    assert_eq!(
        events,
        [AgentEvent::Suggested {
            prompt: vec![ContentBlock::from("run the tests".to_string())],
        }]
    );
}

#[cfg(feature = "prompt-suggestions")]
#[test]
fn a_prompt_suggestion_without_text_suggests_nothing() {
    let mut claude = claude();
    for suggestion in [json!(""), json!(" \n\t"), Value::Null] {
        let events = claude.message(&json!({
            "type": "prompt_suggestion", "suggestion": suggestion,
            "uuid": "u1", "session_id": "s",
        }));
        assert_eq!(events, [], "{suggestion:?}");
    }
}

/// The request an interrupt puts to Claude Code.
fn interrupt(claude: &mut Claude) -> Value {
    match &claude.command(AgentCommand::Interrupt)[..] {
        [ToClaude::Interrupt(request)] => request["request"].clone(),
        other => panic!("one interrupt: {other:?}"),
    }
}

#[test]
fn an_interrupt_takes_what_claude_code_queued_for_itself_too() {
    let mut claude = claude();
    prompt(&mut claude, "p1", "hi");
    claude.message(&json!({"type":"command_lifecycle","command_uuid":"p1","state":"started"}));
    assert_eq!(
        interrupt(&mut claude),
        json!({"subtype":"interrupt","cancel_queued":true}),
        "a finished task it was still to answer would start the next turn at once"
    );
}

#[test]
fn an_interrupt_leaves_a_prompt_not_taken_yet_to_end_as_a_turn() {
    let mut claude = claude();
    prompt(&mut claude, "p1", "hi");
    assert_eq!(
        interrupt(&mut claude),
        json!({"subtype":"interrupt"}),
        "Claude Code tells no result of a prompt cancelled in its queue"
    );
}

#[test]
fn a_prompt_cancelled_behind_a_turn_of_claude_code_s_own_is_stopped_once_it_starts() {
    let started =
        |id: &str| json!({"type":"command_lifecycle","command_uuid":id,"state":"started"});
    let ends = |events: Vec<AgentEvent>| {
        events
            .iter()
            .filter(|event| matches!(event, AgentEvent::TurnFailed { .. }))
            .count()
    };
    let mut claude = claude();
    prompt(&mut claude, "p1", "hi");
    interrupt(&mut claude);
    claude.to_write();

    let other = claude.message(&json!({"type":"result","subtype":"error_during_execution","is_error":true,"terminal_reason":"aborted_tools"}));
    assert_eq!(ends(other), 0, "the prompt has yet to start and stop");
    assert_eq!(claude.to_write(), Vec::<Value>::new());
    claude.message(&started("p1"));
    let requests: Vec<Value> = claude
        .to_write()
        .into_iter()
        .map(|message| message["request"]["subtype"].clone())
        .collect();
    assert_eq!(
        requests,
        ["interrupt"],
        "the interrupt stopped only the turn before it"
    );

    let own = claude.message(&json!({"type":"result","subtype":"error_during_execution","is_error":true,"terminal_reason":"aborted_streaming"}));
    assert_eq!(ends(own), 1);
    prompt(&mut claude, "p2", "again");
    claude.message(&started("p2"));
    assert_eq!(
        claude.to_write(),
        Vec::<Value>::new(),
        "the next prompt runs"
    );
}

#[test]
fn a_turn_of_claude_code_s_own_ends_no_prompt_that_waits_behind_it() {
    let init = json!({"type":"system","subtype":"init"});
    let success = json!({"type":"result","subtype":"success","is_error":false});
    let aborted = json!({"type":"result","subtype":"error_during_execution","is_error":true,"terminal_reason":"aborted_tools"});
    let ends = |events: Vec<AgentEvent>| {
        events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    AgentEvent::TurnEnded { .. } | AgentEvent::TurnFailed { .. }
                )
            })
            .count()
    };
    for own in [&success, &aborted] {
        let mut claude = claude();
        claude.message(&init);
        if *own == aborted {
            interrupt(&mut claude);
        }
        prompt(&mut claude, "p1", "hi");
        assert_eq!(ends(claude.message(own)), 0, "{own}");
        claude.message(&json!({"type":"command_lifecycle","command_uuid":"p1","state":"started"}));
        claude.message(&init);
        assert_eq!(ends(claude.message(&success)), 1, "{own}");
    }

    let mut claude = claude();
    claude.message(&init);
    prompt(&mut claude, "p1", "hi");
    claude.message(&json!({"type":"command_lifecycle","command_uuid":"p1","state":"started"}));
    assert_eq!(
        ends(claude.message(&success)),
        1,
        "a prompt taken into that turn ends with it"
    );
}

#[test]
fn claude_code_is_told_that_an_interrupt_spares_background_subagents() {
    let mut claude = claude();
    assert_eq!(
        claude.started()[0]["request"]["perTaskStopAffordance"],
        json!(true)
    );
}

#[cfg(feature = "v2")]
#[test]
fn an_interrupted_turn_leaves_nothing_unaccounted_for() {
    let mut claude = claude();
    claude.message(&native_state("running"));
    claude.message(&init());
    prompt(&mut claude, "p1", "hi");
    claude.message(&json!({"type":"command_lifecycle","command_uuid":"p1","state":"started"}));
    let work = background_after(
        &mut claude,
        &[
            json!({"type":"system","subtype":"task_started","task_id":"shell","run_id":"r1","is_backgrounded":false,"task_type":"local_bash"}),
            json!({"type":"system","subtype":"task_notification","task_id":"shell","run_id":"r1","status":"stopped"}),
            json!({"type":"result","subtype":"error_during_execution","is_error":true,"terminal_reason":"aborted_tools"}),
            native_state("idle"),
        ],
    );
    assert_eq!(work, Some(json!([])));
}

#[cfg(feature = "v2")]
#[test]
fn claude_code_kept_running_by_a_listed_subagent_alone_is_no_unreported_work() {
    let types = |work: Option<Value>| -> Vec<String> {
        work.unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["type"].as_str().unwrap().to_string())
            .collect()
    };
    let result = json!({"type":"result","subtype":"success","is_error":false});
    let mut claude = claude();
    claude.message(&native_state("running"));
    let turn = [
        init(),
        json!({"type":"system","subtype":"task_started","task_id":"worker","run_id":"r1","is_backgrounded":true,"task_type":"local_agent"}),
    ];
    assert_eq!(
        types(background_after(&mut claude, &turn)),
        ["_acp-adapter/task", "_acp-adapter/unreported-work"],
        "Claude Code's own turn runs beside the subagent"
    );
    assert_eq!(
        types(background_after(&mut claude, std::slice::from_ref(&result))),
        ["_acp-adapter/task"],
        "it says no idle until the subagent ends"
    );
    assert_eq!(
        types(background_after(&mut claude, &[init()])),
        ["_acp-adapter/task", "_acp-adapter/unreported-work"],
        "another turn of its own starts without a new running state"
    );
    claude.message(&result);
    assert_eq!(
        types(background_after(
            &mut claude,
            &[
                json!({"type":"system","subtype":"task_notification","task_id":"worker","run_id":"r1","status":"completed"})
            ]
        )),
        ["_acp-adapter/unreported-work"],
        "running with nothing listed cannot be accounted for"
    );
}

/// A translation whose clock the test sets, fed the events Claude Code
/// streams of the message `m1`.
struct Streaming {
    claude: Claude,
}

thread_local! {
    static STREAM_CLOCK: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

impl Streaming {
    fn new() -> Self {
        Self {
            claude: Claude::with_clock(SessionId::new("s"), PathBuf::from("/work"), || {
                STREAM_CLOCK.get()
            }),
        }
    }

    /// What the agent is told to be at, once Claude Code printed `message`
    /// at `now`.
    fn message(&mut self, now: u64, message: Value) -> Vec<Value> {
        STREAM_CLOCK.set(now);
        doings(&self.claude.message(&message))
    }

    fn event(&mut self, now: u64, event: Value) -> Vec<Value> {
        self.message(
            now,
            json!({ "type": "stream_event", "api_message_id": "m1",
            "parent_tool_use_id": null, "event": event }),
        )
    }

    fn start(&mut self, now: u64, index: u64, block: Value) -> Vec<Value> {
        self.event(
            now,
            json!({ "type": "content_block_start", "index": index, "content_block": block }),
        )
    }

    fn think(&mut self, now: u64, index: u64) -> Vec<Value> {
        self.start(
            now,
            index,
            json!({ "type": "thinking", "thinking": "", "signature": "" }),
        )
    }

    fn call(&mut self, now: u64, index: u64, name: &str) -> Vec<Value> {
        self.start(
            now,
            index,
            json!({ "type": "tool_use", "id": "t1", "name": name, "input": {} }),
        )
    }

    fn delta(&mut self, now: u64, index: u64, delta: Value) -> Vec<Value> {
        self.event(
            now,
            json!({ "type": "content_block_delta", "index": index, "delta": delta }),
        )
    }

    fn input(&mut self, now: u64, fragment: &str) -> Vec<Value> {
        self.delta(
            now,
            0,
            json!({ "type": "input_json_delta", "partial_json": fragment }),
        )
    }

    fn stop(&mut self, now: u64, index: u64) -> Vec<Value> {
        self.event(now, json!({ "type": "content_block_stop", "index": index }))
    }
}

fn doings(events: &[AgentEvent]) -> Vec<Value> {
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::Doing(doing) => Some(serde_json::to_value(doing).unwrap()),
            _ => None,
        })
        .collect()
}

#[test]
fn thinking_is_told_as_it_begins_and_grows_by_what_each_delta_adds_until_it_stops() {
    let mut stream = Streaming::new();
    assert_eq!(
        stream.think(1000, 0),
        [json!({ "type": "thinking", "startedAt": 1000 })]
    );
    let tokens = |tokens: Value| json!({ "type": "thinking_delta", "thinking": "", "estimated_tokens": tokens });
    assert_eq!(
        stream.delta(2100, 0, tokens(json!(50))),
        [json!({ "type": "thinking", "startedAt": 1000, "tokens": 50 })]
    );
    assert_eq!(
        stream.delta(3200, 0, tokens(json!(150))),
        [json!({ "type": "thinking", "startedAt": 1000, "tokens": 200 })]
    );
    assert!(
        stream.delta(4300, 0, tokens(Value::Null)).is_empty(),
        "a delta that estimates nothing changes nothing"
    );
    assert_eq!(stream.stop(4400, 0), [Value::Null]);
    assert!(
        stream
            .event(4500, json!({ "type": "message_stop" }))
            .is_empty()
    );
}

#[test]
fn thinking_whose_text_streams_is_told_as_well() {
    let mut stream = Streaming::new();
    assert_eq!(stream.think(1000, 0).len(), 1);
    assert!(
        stream
            .delta(
                1100,
                0,
                json!({ "type": "thinking_delta", "thinking": "hmm" })
            )
            .is_empty()
    );
    assert_eq!(stream.stop(1200, 0), [Value::Null]);
}

#[test]
fn a_call_being_written_tells_its_tool_then_its_path_then_its_lines() {
    let mut stream = Streaming::new();
    assert_eq!(
        stream.call(1000, 0, "Write"),
        [json!({ "type": "tool_input", "name": "Write", "kind": "edit", "startedAt": 1000 })]
    );
    assert!(stream.input(1010, "").is_empty());
    assert!(stream.input(1070, "{\"file_path\": \"/wo").is_empty());
    assert_eq!(
        stream.input(1130, "rk/mock.html\", \"cont"),
        [
            json!({ "type": "tool_input", "name": "Write", "kind": "edit",
            "path": "/work/mock.html", "startedAt": 1000 })
        ],
        "told as it is known, however soon"
    );
    assert!(
        stream.input(1190, "ent\": \"one\\ntwo").is_empty(),
        "growth waits for the second to pass"
    );
    assert_eq!(
        stream.input(2130, "\\nthree"),
        [
            json!({ "type": "tool_input", "name": "Write", "kind": "edit",
            "path": "/work/mock.html", "lines": 3, "startedAt": 1000 })
        ]
    );
}

#[test]
fn a_call_is_no_longer_being_written_once_the_call_itself_is_told() {
    let mut stream = Streaming::new();
    stream.call(1000, 0, "Bash");
    STREAM_CLOCK.set(1500);
    let events = stream.claude.message(&json!({
        "type": "assistant", "parent_tool_use_id": null,
        "message": { "id": "m1", "role": "assistant", "content": [
            { "type": "tool_use", "id": "t1", "name": "Bash", "input": { "command": "ls" } },
        ] },
    }));
    assert!(matches!(
        events[..],
        [
            AgentEvent::Update {
                update: SessionUpdate::ToolCall(_),
                ..
            },
            AgentEvent::Doing(None)
        ]
    ));
    assert!(stream.stop(1501, 0).is_empty(), "told once");
}

/// The lines counted of `tool`'s input, written in `fragments`.
fn lines_of(tool: &str, fragments: &[&str]) -> Value {
    let mut stream = Streaming::new();
    stream.call(0, 0, tool);
    let mut last = Value::Null;
    for (nth, fragment) in fragments.iter().enumerate() {
        if let Some(told) = stream.input((nth as u64 + 1) * 1000, fragment).pop() {
            last = told["lines"].clone();
        }
    }
    last
}

#[test]
fn lines_are_those_of_the_text_the_input_s_json_stands_for() {
    for (fragments, lines) in [
        (vec![r#"{"content":"a"#], json!(1)),
        (vec![r#"{"content":"a\nb"#], json!(2)),
        (vec![r#"{"content":"a\n"#], json!(1)),
        (vec![r#"{"content":"a\n\n"#], json!(2)),
        (vec![r#"{"content":"C:\\new\\names"#], json!(1)),
        (vec![r#"{"content":"a\\\nb"#], json!(2)),
        (vec![r#"{"content":"a\"\nb"#], json!(2)),
        (vec![r#"{"content":"a\u000ab"#], json!(2)),
        (vec![r#"{"content":"日本\n語"#], json!(2)),
        // An escape is split wherever a delta happens to end.
        (vec![r#"{"content":"a\"#, r"nb"], json!(2)),
        (vec![r#"{"content":"a\"#, r"\nb"], json!(1)),
        (vec![r#"{"content":"a\u00"#, r"0ab"], json!(2)),
        (vec![r#"{"cont"#, r#"ent" : "a\nb"#], json!(2)),
        // Only the content's own lines count.
        (
            vec![r#"{"file_path":"a\nb","content":"a","x":"b\nc\nd"}"#],
            json!(1),
        ),
        (vec![r#"{"file_path":"/a""#], Value::Null),
    ] {
        assert_eq!(lines_of("Write", &fragments), lines, "{fragments:?}");
    }
}

#[test]
fn lines_are_counted_of_what_each_tool_writes_and_of_nothing_else() {
    for (tool, input, lines) in [
        (
            "Bash",
            r#"{"command":"a\nb","description":"c\nd"}"#,
            json!(2),
        ),
        (
            "Edit",
            r#"{"file_path":"/a","old_string":"a\nb\nc","new_string":"d\ne"}"#,
            json!(2),
        ),
        (
            "MultiEdit",
            r#"{"file_path":"/a","edits":[{"old_string":"a","new_string":"b\nc"},{"old_string":"d","new_string":"e"}]}"#,
            json!(3),
        ),
        (
            "NotebookEdit",
            r#"{"notebook_path":"/a.ipynb","new_source":"a\nb"}"#,
            json!(2),
        ),
        ("Read", r#"{"file_path":"/a"}"#, Value::Null),
        ("mcp__x__y", r#"{"content":"a\nb"}"#, Value::Null),
    ] {
        assert_eq!(lines_of(tool, &[input]), lines, "{tool}");
    }
}

#[test]
fn a_path_is_the_one_the_call_itself_is_told_with() {
    for (tool, input, path) in [
        (
            "Edit",
            r#"{"file_path":"src/lib.rs"}"#,
            json!("/work/src/lib.rs"),
        ),
        ("Read", r#"{"file_path":"/a/\u65e5\"b"}"#, json!("/a/日\"b")),
        (
            "NotebookEdit",
            r#"{"notebook_path":"/a.ipynb"}"#,
            json!("/a.ipynb"),
        ),
        ("Grep", r#"{"path":"/a"}"#, Value::Null),
        ("mcp__x__y", r#"{"file_path":"/a"}"#, Value::Null),
    ] {
        let mut stream = Streaming::new();
        stream.call(0, 0, tool);
        let told = stream.input(10, input).pop().unwrap_or_default();
        // The host's separator joins a relative path.
        let told = serde_json::from_str::<Value>(
            &told["path"]
                .to_string()
                .replace(std::path::MAIN_SEPARATOR_STR, "/"),
        );
        assert_eq!(told.unwrap_or_default(), path, "{tool}");
    }
}

#[test]
fn whatever_cuts_a_block_off_ends_what_was_being_written() {
    let cuts = [
        json!({ "type": "stream_event", "event": { "type": "message_stop" } }),
        json!({ "type": "stream_event", "event": { "type": "message_start", "message": { "id": "m2" } } }),
        json!({ "type": "stream_event", "event": { "type": "content_block_delta", "index": 1,
            "delta": { "type": "text_delta", "text": "Done" } } }),
        json!({ "type": "system", "subtype": "api_retry" }),
        json!({ "type": "assistant", "message": { "id": "m2", "content": [{ "type": "text", "text": "Hi" }] } }),
        json!({ "type": "result", "subtype": "success", "is_error": false }),
        json!({ "type": "result", "subtype": "error_during_execution", "is_error": true }),
    ];
    for cut in cuts {
        let mut stream = Streaming::new();
        stream.call(0, 0, "Write");
        assert_eq!(stream.message(10, cut.clone()), [Value::Null], "{cut}");
        assert!(stream.stop(20, 0).is_empty(), "{cut}");
    }
}

#[test]
fn claude_code_that_ends_was_at_nothing_when_it_did() {
    let mut stream = Streaming::new();
    stream.think(0, 0);
    let mut events = stream.claude.ended();
    events.extend(stream.claude.exited());
    assert_eq!(doings(&events), [Value::Null]);
}

#[test]
fn a_block_that_follows_another_is_told_in_its_place() {
    let mut stream = Streaming::new();
    stream.think(0, 0);
    assert_eq!(
        stream.call(500, 1, "Bash"),
        [json!({ "type": "tool_input", "name": "Bash", "kind": "execute", "startedAt": 500 })]
    );
    assert!(
        stream.stop(510, 0).is_empty(),
        "the one before stopped late"
    );
    assert_eq!(
        stream.start(520, 2, json!({ "type": "text", "text": "" })),
        [Value::Null]
    );
}

#[test]
fn what_a_subagent_thinks_or_writes_is_not_the_session_s_own() {
    let mut stream = Streaming::new();
    let of_subagent = |event: Value| {
        json!({ "type": "stream_event", "api_message_id": "m9",
        "parent_tool_use_id": "toolu_agent", "event": event })
    };
    let think = json!({ "type": "content_block_start", "index": 0,
        "content_block": { "type": "thinking", "thinking": "" } });
    assert!(stream.message(0, of_subagent(think)).is_empty());
    stream.call(10, 0, "Write");
    for event in [
        json!({ "type": "message_start", "message": { "id": "m9" } }),
        json!({ "type": "content_block_delta", "index": 0,
            "delta": { "type": "input_json_delta", "partial_json": "{\"file_path\":\"/a\"" } }),
        json!({ "type": "content_block_stop", "index": 0 }),
    ] {
        assert!(
            stream.message(5000, of_subagent(event.clone())).is_empty(),
            "{event}"
        );
    }
    assert!(
        stream
            .message(5000, json!({ "type": "assistant", "parent_tool_use_id": "toolu_agent",
                "message": { "id": "m9", "content": [{ "type": "tool_use", "id": "t9", "name": "Bash", "input": {} }] } }))
            .is_empty()
    );
    assert_eq!(stream.stop(5010, 0), [Value::Null]);
}
