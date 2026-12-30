use super::*;
use crate::acp::v1::schema::{EnvVariable, McpServerHttp, McpServerStdio};
use crate::adapter::ChangeId;
use pretty_assertions::assert_eq;

fn start() -> Start {
    Start {
        cwd: PathBuf::from("/work"),
        ..Start::default()
    }
}

/// A translation whose thread `thr-1` is open, and what it sent so far.
fn opened(start: Start) -> (Codex, Vec<Value>) {
    let mut codex = Codex::new(start);
    let mut sent = codex.begin().send;
    let step = codex.message(&json!({ "id": 1, "result": { "userAgent": "acp-adapter/0.174.0" } }));
    sent.extend(step.send);
    let step = codex.message(&json!({ "id": 2, "result": { "thread": { "id": "thr-1" } } }));
    sent.extend(step.send);
    assert!(matches!(step.opened, Some(Ok(_))), "{:?}", step.opened);
    // No skills; the models (4) are left unlisted.
    codex.message(&json!({ "id": 3, "result": { "data": [] } }));
    (codex, sent)
}

fn prompt(codex: &mut Codex, id: &str, text: &str) -> Step {
    codex.command(AgentCommand::Prompt {
        id: PromptId(id.into()),
        prompt: vec![ContentBlock::from(text.to_string())],
        context: Vec::new(),
    })
}

fn taken(id: &str) -> AgentEvent {
    AgentEvent::Taken {
        id: PromptId(id.into()),
    }
}

#[test]
fn the_app_server_is_initialized_as_acp_adapter_and_told_it_is_initialized() {
    let mut codex = Codex::new(start());
    let first = codex.begin();
    assert_eq!(first.send.len(), 1);
    assert_eq!(first.send[0]["method"], "initialize");
    assert_eq!(first.send[0]["params"]["clientInfo"]["name"], "acp-adapter");
    let step = codex.message(&json!({ "id": 1, "result": {} }));
    assert_eq!(step.send[0], json!({ "method": "initialized" }));
    assert_eq!(step.send[1]["method"], "thread/start");
    assert_eq!(step.send[1]["params"]["cwd"], "/work");
}

#[test]
fn a_new_session_starts_a_thread_whose_id_becomes_the_session_s() {
    let (codex, sent) = opened(Start {
        model: Some("gpt-5.5".into()),
        ..start()
    });
    assert_eq!(sent[2]["method"], "thread/start");
    assert_eq!(sent[2]["params"]["model"], "gpt-5.5");
    assert_eq!(codex.session(), &SessionId::new("thr-1"));
}

#[test]
fn a_session_s_instructions_are_the_thread_s_developer_instructions_however_it_opens() {
    for (thread, fork, method) in [
        (None, false, "thread/start"),
        (Some("thr-1"), false, "thread/resume"),
        (Some("thr-1"), true, "thread/fork"),
    ] {
        let (_, sent) = opened(Start {
            thread: thread.map(Into::into),
            fork,
            instructions: Some("Keep your plan on the timeline.".into()),
            ..start()
        });
        assert_eq!(sent[2]["method"], method);
        assert_eq!(
            sent[2]["params"]["developerInstructions"],
            "Keep your plan on the timeline."
        );
    }
    let (_, sent) = opened(start());
    assert!(sent[2]["params"].get("developerInstructions").is_none());
}

/// A translation whose thread `thr-1`, gone on with, has `instructions`.
fn gone_on_with(fork: bool, instructions: Option<&str>) -> Codex {
    opened(Start {
        thread: Some("thr-1".into()),
        fork,
        instructions: instructions.map(Into::into),
        ..start()
    })
    .0
}

/// The instructions given with the request `method` of `step`, if any.
fn instructed(step: &Step, method: &str) -> Value {
    sent_request(step, method)["params"]["additionalContext"]["standing_instructions"].clone()
}

#[test]
fn a_thread_gone_on_with_is_told_its_instructions_with_every_prompt_beside_the_prompt_s_context() {
    for fork in [false, true] {
        let mut codex = gone_on_with(fork, Some("Keep your plan."));
        let first = with_context(&mut codex, "p1", "hi", &["Plan first."]);
        let told = instructed(&first, "turn/start");
        assert_eq!(told["kind"], "application");
        let text = told["value"].as_str().unwrap();
        assert!(text.ends_with("Keep your plan."), "{text}");
        assert!(text.contains("replace"), "{text}");
        assert_eq!(
            sent_request(&first, "turn/start")["params"]["additionalContext"]["context_p1_0000000000"]
                ["value"],
            "Plan first."
        );

        run_through(&mut codex, &first, "t1");
        let second = prompt(&mut codex, "p2", "go on");
        assert_eq!(
            instructed(&second, "turn/start"),
            told,
            "Codex tells the model again what one prompt left out"
        );
    }
}

#[test]
fn a_prompt_steered_into_a_turn_keeps_the_instructions_a_thread_was_told() {
    let mut codex = gone_on_with(false, Some("Keep your plan."));
    let first = prompt(&mut codex, "p1", "hi");
    let id = first.send[0]["id"].clone();
    codex.message(&json!({ "id": id, "result": { "turn": { "id": "t1", "status": "inProgress", "items": [] } } }));
    codex.message(&json!({ "method": "turn/started", "params": { "threadId": "thr-1", "turn": { "id": "t1" } } }));
    let steered = prompt(&mut codex, "p2", "also this");
    let told = instructed(&steered, "turn/steer");
    assert!(told["value"].is_string(), "{steered:?}");
    assert_eq!(told, instructed(&first, "turn/start"));
}

#[test]
fn a_thread_started_or_gone_on_with_without_instructions_is_told_none_with_a_prompt() {
    let (new, _) = opened(Start {
        instructions: Some("Keep your plan.".into()),
        ..start()
    });
    for mut codex in [new, gone_on_with(false, None)] {
        let step = prompt(&mut codex, "p1", "hi");
        assert_eq!(
            sent_request(&step, "turn/start")["params"]["additionalContext"],
            json!({})
        );
    }
}

#[test]
fn a_session_that_goes_on_with_a_thread_resumes_it() {
    let (_, sent) = opened(Start {
        thread: Some("thr-1".into()),
        ..start()
    });
    assert_eq!(sent[2]["method"], "thread/resume");
    assert_eq!(sent[2]["params"]["threadId"], "thr-1");
}

#[test]
fn a_forked_session_runs_on_a_copy_of_the_thread_and_replays_the_copy() {
    let mut codex = Codex::new(Start {
        thread: Some("thr-1".into()),
        fork: true,
        replay: true,
        ..start()
    });
    codex.begin();
    let step = codex.message(&json!({ "id": 1, "result": {} }));
    assert_eq!(step.send[1]["method"], "thread/fork");
    assert_eq!(step.send[1]["params"]["threadId"], "thr-1");
    assert_eq!(step.send[1]["params"]["cwd"], "/work");
    let step = codex.message(&json!({ "id": 2, "result": { "thread": { "id": "thr-2" } } }));
    assert_eq!(step.send[0]["method"], "thread/items/list");
    assert_eq!(step.send[0]["params"]["threadId"], "thr-2");
    let step = codex.message(&json!({ "id": 3, "result": { "data": [], "nextCursor": null } }));
    assert!(
        matches!(&step.opened, Some(Ok(thread)) if thread.id == "thr-2"),
        "{:?}",
        step.opened
    );
    assert_eq!(codex.session(), &SessionId::new("thr-2"));
}

#[test]
fn forking_a_thread_codex_does_not_have_is_refused_as_missing() {
    let mut codex = Codex::new(Start {
        thread: Some("gone".into()),
        fork: true,
        ..start()
    });
    codex.begin();
    codex.message(&json!({ "id": 1, "result": {} }));
    let step = codex
        .message(&json!({ "id": 2, "error": { "code": -32600, "message": "no rollout found" } }));
    assert!(
        matches!(&step.opened, Some(Err(Refused::NoThread(_)))),
        "{:?}",
        step.opened
    );
}

#[test]
fn a_thread_codex_does_not_have_is_refused_as_missing() {
    let mut codex = Codex::new(Start {
        thread: Some("gone".into()),
        ..start()
    });
    codex.begin();
    codex.message(&json!({ "id": 1, "result": {} }));
    let step = codex
        .message(&json!({ "id": 2, "error": { "code": -32600, "message": "no rollout found" } }));
    assert!(
        matches!(&step.opened, Some(Err(Refused::NoThread(error))) if error.contains("no rollout found")),
        "{:?}",
        step.opened
    );
}

#[test]
fn an_app_server_that_ends_while_opening_refuses_the_session() {
    let mut codex = Codex::new(start());
    codex.begin();
    let step = codex.exited();
    assert!(matches!(step.opened, Some(Err(Refused::Failed(_)))));
    assert!(step.events.is_empty());
}

#[test]
fn a_prompt_is_a_turn_on_the_thread_under_the_prompt_s_id() {
    let (mut codex, _) = opened(start());
    let step = prompt(&mut codex, "p1", "Fix the test");
    assert_eq!(
        step.send,
        [json!({
            "id": 5,
            "method": "turn/start",
            "params": {
                "threadId": "thr-1",
                "input": [{ "type": "text", "text": "Fix the test", "text_elements": [] }],
                "clientUserMessageId": "p1",
                "additionalContext": {},
            },
        })]
    );
    assert!(step.events.is_empty());
}

#[test]
fn the_prompt_is_taken_when_its_turn_starts_and_once_only() {
    let (mut codex, _) = opened(start());
    prompt(&mut codex, "p1", "hi");
    let response = codex.message(&json!({ "id": 5, "result": { "turn": { "id": "t1", "status": "inProgress", "items": [] } } }));
    assert_eq!(response.events, [taken("p1")]);
    let started = codex.message(&json!({ "method": "turn/started", "params": { "threadId": "thr-1", "turn": { "id": "t1" } } }));
    assert!(started.events.is_empty());
}

#[test]
fn a_turn_said_started_before_its_response_takes_the_prompt() {
    let (mut codex, _) = opened(start());
    prompt(&mut codex, "p1", "hi");
    let started = codex.message(&json!({ "method": "turn/started", "params": { "threadId": "thr-1", "turn": { "id": "t1" } } }));
    assert_eq!(started.events, [taken("p1")]);
}

#[test]
fn a_late_response_to_an_ended_turn_does_not_take_the_next_prompt() {
    let (mut codex, _) = opened(start());
    prompt(&mut codex, "p1", "hi");
    codex.message(&json!({ "method": "turn/started", "params": { "threadId": "thr-1", "turn": { "id": "t1" } } }));
    codex.message(&json!({ "method": "turn/completed", "params": { "threadId": "thr-1", "turn": { "id": "t1", "status": "completed" } } }));
    let next = prompt(&mut codex, "p2", "again");
    assert_eq!(next.send[0]["method"], "turn/start");
    let late = codex.message(&json!({ "id": 5, "result": { "turn": { "id": "t1" } } }));
    assert!(late.events.is_empty(), "{:?}", late.events);
    let started = codex.message(&json!({ "method": "turn/started", "params": { "threadId": "thr-1", "turn": { "id": "t2" } } }));
    assert_eq!(started.events, [taken("p2")]);
}

#[test]
fn a_turn_codex_refuses_to_start_fails_before_the_prompt_is_taken() {
    let (mut codex, _) = opened(start());
    prompt(&mut codex, "p1", "hi");
    let step =
        codex.message(&json!({ "id": 5, "error": { "code": -32600, "message": "thread busy" } }));
    assert_eq!(
        step.events,
        [AgentEvent::TurnFailed {
            error: "thread busy".into()
        }]
    );
}

#[test]
fn the_agent_s_words_stream_as_chunks_of_their_item_and_are_not_repeated() {
    let (mut codex, _) = opened(start());
    prompt(&mut codex, "p1", "hi");
    codex.message(&json!({ "id": 5, "result": { "turn": { "id": "t1" } } }));
    let delta = codex.message(&json!({ "method": "item/agentMessage/delta", "params": { "threadId": "thr-1", "turnId": "t1", "itemId": "msg_1", "delta": "Hello" } }));
    assert_eq!(
        delta.events,
        [AgentEvent::Update {
            session: SessionId::new("thr-1"),
            update: message_chunk("msg_1", "Hello"),
        }]
    );
    let completed = codex.message(&json!({ "method": "item/completed", "params": { "threadId": "thr-1", "turnId": "t1", "completedAtMs": 1, "item": { "type": "agentMessage", "id": "msg_1", "text": "Hello" } } }));
    assert!(completed.events.is_empty());
}

#[test]
fn an_agent_message_that_did_not_stream_is_told_whole() {
    let (mut codex, _) = opened(start());
    let completed = codex.message(&json!({ "method": "item/completed", "params": { "threadId": "thr-1", "turnId": "t1", "completedAtMs": 1, "item": { "type": "agentMessage", "id": "msg_2", "text": "Done." } } }));
    assert_eq!(
        completed.events,
        [AgentEvent::Update {
            session: SessionId::new("thr-1"),
            update: message_chunk("msg_2", "Done."),
        }]
    );
}

#[test]
fn notifications_of_another_thread_are_not_the_session_s() {
    let (mut codex, _) = opened(start());
    let delta = codex.message(&json!({ "method": "item/agentMessage/delta", "params": { "threadId": "thr-other", "itemId": "m", "delta": "x" } }));
    assert!(delta.events.is_empty());
}

#[test]
fn each_way_a_turn_completes_ends_the_session_s_turn() {
    for (status, error, expected) in [
        (
            "completed",
            Value::Null,
            AgentEvent::TurnEnded {
                stop: StopReason::EndTurn,
            },
        ),
        (
            "interrupted",
            Value::Null,
            AgentEvent::TurnEnded {
                stop: StopReason::Cancelled,
            },
        ),
        (
            "failed",
            json!({ "message": "stream disconnected" }),
            AgentEvent::TurnFailed {
                error: "stream disconnected".into(),
            },
        ),
    ] {
        let (mut codex, _) = opened(start());
        prompt(&mut codex, "p1", "hi");
        codex.message(&json!({ "id": 5, "result": { "turn": { "id": "t1" } } }));
        let step = codex.message(&json!({ "method": "turn/completed", "params": { "threadId": "thr-1", "turn": { "id": "t1", "status": status, "error": error, "items": [] } } }));
        assert_eq!(step.events, [expected], "{status}");
    }
}

#[test]
fn a_turn_the_session_did_not_start_ends_nothing() {
    let (mut codex, _) = opened(start());
    let step = codex.message(&json!({ "method": "turn/completed", "params": { "threadId": "thr-1", "turn": { "id": "t9", "status": "completed" } } }));
    assert!(step.events.is_empty());
}

#[test]
fn an_interrupt_stops_the_turn_in_flight_by_its_id() {
    let (mut codex, _) = opened(start());
    prompt(&mut codex, "p1", "hi");
    codex.message(&json!({ "id": 5, "result": { "turn": { "id": "t1" } } }));
    let step = codex.command(AgentCommand::Interrupt);
    assert_eq!(
        step.send,
        [
            json!({ "id": 6, "method": "turn/interrupt", "params": { "threadId": "thr-1", "turnId": "t1" } })
        ]
    );
}

#[test]
fn an_interrupt_before_the_turn_is_named_waits_for_its_name() {
    let (mut codex, _) = opened(start());
    prompt(&mut codex, "p1", "hi");
    let early = codex.command(AgentCommand::Interrupt);
    assert!(early.send.is_empty());
    let response = codex.message(&json!({ "id": 5, "result": { "turn": { "id": "t1" } } }));
    assert_eq!(response.events, [taken("p1")]);
    assert_eq!(response.send[0]["method"], "turn/interrupt");
    assert_eq!(response.send[0]["params"]["turnId"], "t1");
}

#[test]
fn an_interrupt_with_no_turn_sends_nothing() {
    let (mut codex, _) = opened(start());
    assert!(codex.command(AgentCommand::Interrupt).send.is_empty());
}

#[test]
fn an_app_server_that_ends_during_a_turn_ends_it_and_fails_later_prompts() {
    let (mut codex, _) = opened(start());
    prompt(&mut codex, "p1", "hi");
    codex.message(&json!({ "id": 5, "result": { "turn": { "id": "t1" } } }));
    assert_eq!(codex.exited().events, [AgentEvent::Exited]);
    let step = prompt(&mut codex, "p2", "again");
    assert!(step.send.is_empty());
    assert!(matches!(&step.events[..], [AgentEvent::TurnFailed { .. }]));
}

#[test]
fn a_request_acp_adapter_does_not_answer_is_refused_so_the_turn_goes_on() {
    let (mut codex, _) = opened(start());
    let step = codex.message(
        &json!({ "id": "srv-1", "method": "item/tool/call", "params": { "threadId": "thr-1" } }),
    );
    assert_eq!(step.send[0]["id"], "srv-1");
    assert_eq!(step.send[0]["error"]["code"], -32601);
}

#[test]
fn the_client_s_mcp_servers_join_codex_s_own() {
    let servers = vec![
        McpServer::Stdio(
            McpServerStdio::new("files", "/bin/files")
                .args(vec!["--root".to_string(), "/".to_string()])
                .env(vec![EnvVariable::new("TOKEN", "t")]),
        ),
        McpServer::Http(McpServerHttp::new("docs", "https://docs.example/mcp")),
    ];
    let (_, sent) = opened(Start {
        mcp_servers: servers,
        ..start()
    });
    let config = &sent[2]["params"]["config"]["mcp_servers"];
    assert_eq!(
        config["files"],
        json!({ "command": "/bin/files", "args": ["--root", "/"], "env": { "TOKEN": "t" } })
    );
    assert_eq!(config["docs"]["url"], "https://docs.example/mcp");
}

fn sent_input(prompt: Vec<ContentBlock>) -> Value {
    let (mut codex, _) = opened(start());
    let step = codex.command(AgentCommand::Prompt {
        id: PromptId("p1".into()),
        prompt,
        context: Vec::new(),
    });
    step.send[0]["params"]["input"].clone()
}

#[test]
fn a_linked_file_reaches_codex_as_an_at_mention_in_the_text() {
    use crate::acp::v1::schema::ResourceLink;
    let input = sent_input(vec![
        ContentBlock::from("Look at".to_string()),
        ContentBlock::ResourceLink(ResourceLink::new("a b.rs", "file:///work/a%20b.rs")),
        ContentBlock::ResourceLink(ResourceLink::new("spec", "https://example.com/spec")),
    ]);
    assert_eq!(
        input,
        json!([
            { "type": "text", "text": "Look at", "text_elements": [] },
            { "type": "text", "text": "@\"/work/a b.rs\"", "text_elements": [] },
            { "type": "text", "text": "[spec](https://example.com/spec)", "text_elements": [] },
        ])
    );
}

#[test]
fn an_embedded_file_reaches_codex_as_its_text_under_its_path() {
    use crate::acp::v1::schema::{
        EmbeddedResource, EmbeddedResourceResource, TextResourceContents,
    };
    let input = sent_input(vec![ContentBlock::Resource(EmbeddedResource::new(
        EmbeddedResourceResource::TextResourceContents(TextResourceContents::new(
            "fn main() {}",
            "file:///work/main.rs",
        )),
    ))]);
    assert_eq!(
        input[0]["text"],
        "<context ref=\"/work/main.rs\">\nfn main() {}\n</context>"
    );
}

#[test]
fn an_image_reaches_codex_as_an_image_and_a_local_one_by_its_path() {
    use crate::acp::v1::schema::ImageContent;
    let input = sent_input(vec![
        ContentBlock::Image(ImageContent::new("aGk=", "image/png")),
        ContentBlock::Image(
            ImageContent::new("", "image/png").uri("file:///work/shot.png".to_string()),
        ),
    ]);
    assert_eq!(
        input,
        json!([
            { "type": "image", "url": "data:image/png;base64,aGk=" },
            { "type": "localImage", "path": "/work/shot.png" },
        ])
    );
}

fn approval(id: &str) -> Value {
    json!({ "id": id, "method": "item/commandExecution/requestApproval", "params": {
        "threadId": "thr-1", "turnId": "t1", "itemId": "call-1", "startedAtMs": 1, "command": "ls", "cwd": "/work" } })
}

#[test]
fn an_approval_codex_asks_is_a_question_whose_answer_is_its_response() {
    let (mut codex, _) = opened(start());
    let asked = codex.message(&approval("srv-7"));
    assert!(asked.send.is_empty(), "the request waits for the user");
    let [AgentEvent::Asked { ask, question }] = &asked.events[..] else {
        panic!("{:?}", asked.events);
    };
    assert_eq!(question.session(), &SessionId::new("thr-1"));
    let answered = codex.command(AgentCommand::Answer {
        ask: ask.clone(),
        answer: crate::adapter::Answer::Selected {
            option: "allow-always".into(),
        },
    });
    assert_eq!(
        answered.send,
        [json!({ "id": "srv-7", "result": { "decision": "acceptForSession" } })]
    );
}

#[test]
fn a_request_codex_settled_itself_is_not_answered_again() {
    let (mut codex, _) = opened(start());
    let asked = codex.message(&approval("srv-8"));
    let [AgentEvent::Asked { ask, .. }] = &asked.events[..] else {
        panic!("{:?}", asked.events);
    };
    codex.message(&json!({ "method": "serverRequest/resolved", "params": { "threadId": "thr-1", "requestId": "srv-8" } }));
    let answered = codex.command(AgentCommand::Answer {
        ask: ask.clone(),
        answer: crate::adapter::Answer::Cancelled,
    });
    assert!(answered.send.is_empty());
}

#[test]
fn a_request_codex_settled_itself_is_withdrawn() {
    let (mut codex, _) = opened(start());
    let asked = codex.message(&approval("srv-8"));
    let [AgentEvent::Asked { ask, .. }] = &asked.events[..] else {
        panic!("{:?}", asked.events);
    };
    let resolved = codex.message(&json!({ "method": "serverRequest/resolved", "params": { "threadId": "thr-1", "requestId": "srv-8" } }));
    assert_eq!(
        resolved.events,
        [AgentEvent::Withdrawn { ask: ask.clone() }]
    );
}

#[test]
fn a_request_settled_by_the_answer_given_is_not_withdrawn() {
    let (mut codex, _) = opened(start());
    let asked = codex.message(&approval("srv-9"));
    let [AgentEvent::Asked { ask, .. }] = &asked.events[..] else {
        panic!("{:?}", asked.events);
    };
    codex.command(AgentCommand::Answer {
        ask: ask.clone(),
        answer: crate::adapter::Answer::Cancelled,
    });
    let resolved = codex.message(&json!({ "method": "serverRequest/resolved", "params": { "threadId": "thr-1", "requestId": "srv-9" } }));
    assert!(resolved.events.is_empty());
}

#[test]
fn the_thread_s_skills_are_listed_and_offered_with_the_built_in_commands() {
    let mut codex = Codex::new(start());
    codex.begin();
    codex.message(&json!({ "id": 1, "result": {} }));
    let opened = codex.message(&json!({ "id": 2, "result": { "thread": { "id": "thr-1" } } }));
    assert_eq!(opened.send[0]["method"], "skills/list");
    assert_eq!(opened.send[0]["params"]["cwds"], json!(["/work"]));
    let listed = codex.message(&json!({ "id": 3, "result": { "data": [{ "cwd": "/work", "errors": [], "skills": [
        { "name": "deploy", "description": "Deploy the app", "enabled": true, "path": "/s/deploy/SKILL.md", "scope": "repo" },
    ] }] } }));
    let [
        AgentEvent::Update {
            update: SessionUpdate::AvailableCommandsUpdate(update),
            ..
        },
    ] = &listed.events[..]
    else {
        panic!("{:?}", listed.events);
    };
    let names: Vec<&str> = update
        .available_commands
        .iter()
        .map(|command| command.name.as_str())
        .collect();
    assert!(
        names.contains(&"compact") && names.contains(&"deploy"),
        "{names:?}"
    );
}

#[test]
fn changed_skills_are_listed_again() {
    let (mut codex, _) = opened(start());
    let step = codex.message(&json!({ "method": "skills/changed", "params": {} }));
    assert_eq!(step.send[0]["method"], "skills/list");
    assert_eq!(step.send[0]["params"]["forceReload"], true);
}

#[test]
fn a_built_in_command_runs_codex_s_operation_as_the_prompt_s_turn() {
    let (mut codex, _) = opened(start());
    let step = prompt(&mut codex, "p1", "/compact");
    assert_eq!(step.send[0]["method"], "thread/compact/start");
    assert_eq!(step.send[0]["params"], json!({ "threadId": "thr-1" }));
    let answered = codex.message(&json!({ "id": step.send[0]["id"], "result": {} }));
    assert_eq!(answered.events, [taken("p1")]);
    let (mut codex, _) = opened(start());
    let step = prompt(&mut codex, "p1", "/review-branch main");
    assert_eq!(step.send[0]["method"], "review/start");
    assert_eq!(
        step.send[0]["params"]["target"],
        json!({ "type": "baseBranch", "branch": "main" })
    );
}

#[test]
fn a_skill_named_in_a_prompt_reaches_codex_as_its_skill_input() {
    let mut codex = Codex::new(start());
    codex.begin();
    codex.message(&json!({ "id": 1, "result": {} }));
    codex.message(&json!({ "id": 2, "result": { "thread": { "id": "thr-1" } } }));
    codex.message(&json!({ "id": 3, "result": { "data": [{ "cwd": "/work", "errors": [], "skills": [
        { "name": "deploy", "description": "Deploy", "enabled": true, "path": "/s/deploy/SKILL.md", "scope": "repo" },
    ] }] } }));
    let step = prompt(&mut codex, "p1", "/deploy to staging");
    assert_eq!(
        step.send[0]["params"]["input"],
        json!([
            { "type": "text", "text": "$deploy to staging", "text_elements": [] },
            { "type": "skill", "name": "deploy", "path": "/s/deploy/SKILL.md" },
        ])
    );
}

#[test]
fn a_session_does_not_open_while_codex_is_not_signed_in() {
    let mut codex = Codex::new(Start {
        check_sign_in: true,
        ..start()
    });
    codex.begin();
    let initialized = codex.message(&json!({ "id": 1, "result": {} }));
    assert_eq!(initialized.send[1]["method"], "account/read");
    let step = codex
        .message(&json!({ "id": 2, "result": { "account": null, "requiresOpenaiAuth": true } }));
    assert!(
        matches!(step.opened, Some(Err(Refused::SignedOut(_)))),
        "{:?}",
        step.opened
    );
}

#[test]
fn a_signed_in_codex_goes_on_to_open_the_thread() {
    let mut codex = Codex::new(Start {
        check_sign_in: true,
        ..start()
    });
    codex.begin();
    codex.message(&json!({ "id": 1, "result": {} }));
    let step = codex.message(&json!({ "id": 2, "result": { "account": { "type": "apiKey" }, "requiresOpenaiAuth": true } }));
    assert_eq!(step.send[0]["method"], "thread/start");
}

#[test]
fn a_turn_codex_fails_as_unauthorized_needs_a_sign_in() {
    let (mut codex, _) = opened(start());
    prompt(&mut codex, "p1", "hi");
    codex.message(&json!({ "id": 5, "result": { "turn": { "id": "t1" } } }));
    let step = codex.message(&json!({ "method": "turn/completed", "params": { "threadId": "thr-1", "turn": { "id": "t1", "status": "failed",
        "error": { "message": "401 Unauthorized", "codexErrorInfo": "unauthorized" } } } }));
    assert_eq!(
        step.events,
        [AgentEvent::SignInRequired {
            error: "401 Unauthorized".into()
        }]
    );
}

#[test]
fn a_thread_s_name_titles_the_session_when_it_opens_and_when_codex_renames_it() {
    let mut codex = Codex::new(Start {
        thread: Some("thr-1".into()),
        ..start()
    });
    codex.begin();
    codex.message(&json!({ "id": 1, "result": {} }));
    let resumed = codex.message(
        &json!({ "id": 2, "result": { "thread": { "id": "thr-1", "name": "Release prep" } } }),
    );
    assert_eq!(
        resumed.events,
        [AgentEvent::Titled {
            title: "Release prep".into(),
            by_user: false
        }]
    );
    let renamed = codex.message(&json!({ "method": "thread/name/updated", "params": { "threadId": "thr-1", "threadName": "Ship it" } }));
    assert_eq!(
        renamed.events,
        [AgentEvent::Titled {
            title: "Ship it".into(),
            by_user: false
        }]
    );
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

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

/// A translation whose thread opened on `gpt-5.5` at `high` effort; the
/// models are asked for as 4.
fn opened_on_a_model() -> Codex {
    let mut codex = Codex::new(start());
    codex.begin();
    codex.message(&json!({ "id": 1, "result": {} }));
    let step = codex.message(&json!({ "id": 2, "result": {
        "thread": { "id": "thr-1" }, "model": "gpt-5.5", "reasoningEffort": "high",
    } }));
    assert_eq!(step.send[1]["method"], "model/list");
    assert_eq!(step.send[1]["id"], 4);
    codex.message(&json!({ "id": 3, "result": { "data": [] } }));
    codex
}

fn model(id: &str, efforts: &[&str], default: &str) -> Value {
    json!({
        "id": id, "model": id, "displayName": id.to_uppercase(), "description": format!("{id} for work"),
        "hidden": false, "isDefault": false, "defaultReasoningEffort": default,
        "supportedReasoningEfforts": efforts.iter()
            .map(|effort| json!({ "reasoningEffort": effort, "description": format!("{effort} effort") }))
            .collect::<Vec<_>>(),
    })
}

/// Lists `gpt-5.5` and `gpt-5.5-mini` over two pages.
fn list_models(codex: &mut Codex) -> Vec<AgentEvent> {
    let first = codex.message(&json!({ "id": 4, "result": {
        "data": [model("gpt-5.5", &["low", "medium", "high", "xhigh"], "medium")],
        "nextCursor": "page-2",
    } }));
    assert!(first.events.is_empty(), "told once every page is in");
    assert_eq!(first.send[0]["params"]["cursor"], "page-2");
    let id = first.send[0]["id"].as_u64().unwrap();
    let mut hidden = model("codex-internal", &["low"], "low");
    hidden["hidden"] = json!(true);
    codex
        .message(&json!({ "id": id, "result": {
            "data": [model("gpt-5.5-mini", &["low", "medium"], "medium"), hidden],
            "nextCursor": null,
        } }))
        .events
}

#[test]
fn a_session_offers_the_model_and_effort_codex_opened_the_thread_with() {
    let codex = opened_on_a_model();
    assert_eq!(
        selects(&codex.config_options()),
        [
            ("model".into(), "gpt-5.5".into(), strings(&["gpt-5.5"])),
            ("thought_level".into(), "high".into(), strings(&["high"])),
        ]
    );
}

#[test]
fn the_models_codex_lists_and_the_efforts_the_model_takes_are_told_once_listed() {
    let mut codex = opened_on_a_model();
    let events = list_models(&mut codex);
    let [
        AgentEvent::ConfigOptions {
            options,
            change: None,
        },
    ] = &events[..]
    else {
        panic!("{events:?}");
    };
    // A model Codex hides from its picker is not offered.
    assert_eq!(
        selects(options),
        [
            (
                "model".into(),
                "gpt-5.5".into(),
                strings(&["gpt-5.5", "gpt-5.5-mini"])
            ),
            (
                "thought_level".into(),
                "high".into(),
                strings(&["low", "medium", "high", "xhigh"])
            ),
        ]
    );
}

#[test]
fn a_codex_that_does_not_list_its_models_keeps_offering_the_thread_s() {
    let mut codex = opened_on_a_model();
    let before = codex.config_options();
    let step = codex
        .message(&json!({ "id": 4, "error": { "code": -32601, "message": "unknown method" } }));
    assert!(step.events.is_empty());
    assert_eq!(codex.config_options(), before);
}

#[test]
fn a_model_the_client_picks_is_answered_at_once_and_set_by_the_next_turn() {
    let mut codex = opened_on_a_model();
    list_models(&mut codex);

    let step = codex.command(AgentCommand::SetConfigOption {
        change: ChangeId(1),
        config: "model".to_string().into(),
        value: SessionConfigOptionValue::value_id("gpt-5.5-mini".to_string()),
    });
    assert!(step.send.is_empty(), "nothing reaches Codex until a turn");
    let [
        AgentEvent::ConfigOptions {
            options,
            change: Some(ChangeId(1)),
        },
    ] = &step.events[..]
    else {
        panic!("{:?}", step.events);
    };
    // `high` is not an effort the model takes: its default is.
    assert_eq!(
        selects(options)[1],
        (
            "thought_level".into(),
            "medium".into(),
            strings(&["low", "medium"])
        )
    );

    let turn = prompt(&mut codex, "p1", "hi");
    assert_eq!(turn.send[0]["method"], "turn/start");
    assert_eq!(turn.send[0]["params"]["model"], "gpt-5.5-mini");
    assert_eq!(turn.send[0]["params"]["effort"], "medium");
}

#[test]
fn an_effort_the_client_picks_is_set_by_each_turn_from_then_on() {
    let mut codex = opened_on_a_model();
    list_models(&mut codex);
    let step = codex.command(AgentCommand::SetConfigOption {
        change: ChangeId(2),
        config: "thought_level".to_string().into(),
        value: SessionConfigOptionValue::value_id("xhigh".to_string()),
    });
    let [AgentEvent::ConfigOptions { options, .. }] = &step.events[..] else {
        panic!("{:?}", step.events);
    };
    assert_eq!(selects(options)[1].1, "xhigh");
    let turn = prompt(&mut codex, "p1", "hi");
    assert_eq!(turn.send[0]["params"]["effort"], "xhigh");
    assert!(turn.send[0]["params"].get("model").is_none());
}

#[test]
fn a_model_that_takes_no_effort_drops_the_effort_picked_before() {
    let mut codex = opened_on_a_model();
    let mut plain = model("gpt-5.5-plain", &[], "medium");
    plain["defaultReasoningEffort"] = Value::Null;
    codex.message(&json!({ "id": 4, "result": {
        "data": [model("gpt-5.5", &["low", "medium", "high", "xhigh"], "medium"), plain],
        "nextCursor": null,
    } }));
    codex.command(AgentCommand::SetConfigOption {
        change: ChangeId(1),
        config: "thought_level".to_string().into(),
        value: SessionConfigOptionValue::value_id("xhigh".to_string()),
    });
    let step = codex.command(AgentCommand::SetConfigOption {
        change: ChangeId(2),
        config: "model".to_string().into(),
        value: SessionConfigOptionValue::value_id("gpt-5.5-plain".to_string()),
    });
    let [AgentEvent::ConfigOptions { options, .. }] = &step.events[..] else {
        panic!("{:?}", step.events);
    };
    assert_eq!(
        selects(options),
        [(
            "model".into(),
            "gpt-5.5-plain".into(),
            strings(&["gpt-5.5", "gpt-5.5-plain"])
        )],
        "no effort is offered for a model that takes none"
    );
    let turn = prompt(&mut codex, "p1", "hi");
    assert_eq!(turn.send[0]["params"]["model"], "gpt-5.5-plain");
    assert!(
        turn.send[0]["params"].get("effort").is_none(),
        "{}",
        turn.send[0]["params"]
    );
}

#[test]
fn a_turn_before_any_choice_leaves_the_thread_s_model_to_codex() {
    let mut codex = opened_on_a_model();
    let turn = prompt(&mut codex, "p1", "hi");
    assert!(turn.send[0]["params"].get("model").is_none());
    assert!(turn.send[0]["params"].get("effort").is_none());
}

#[test]
fn a_change_once_the_app_server_ended_is_refused_with_why() {
    let mut codex = opened_on_a_model();
    codex.exited();
    let step = codex.command(AgentCommand::SetConfigOption {
        change: ChangeId(3),
        config: "model".to_string().into(),
        value: SessionConfigOptionValue::value_id("gpt-5.5".to_string()),
    });
    assert_eq!(
        step.events,
        [AgentEvent::ConfigRefused {
            change: ChangeId(3),
            error: "Codex's app server has ended".into(),
        }]
    );
}

fn rate_limits_updated() -> Value {
    json!({ "method": "account/rateLimits/updated", "params": { "rateLimits": {
        "limitId": "codex", "primary": { "usedPercent": 40, "windowDurationMins": 300 },
    } } })
}

#[test]
fn limits_that_moved_are_read_whole_once_at_a_time() {
    let (mut codex, _) = opened(start());
    let step = codex.message(&rate_limits_updated());
    assert_eq!(step.send.len(), 1);
    assert_eq!(step.send[0]["method"], "account/rateLimits/read");
    assert!(step.events.is_empty());
    assert!(codex.message(&rate_limits_updated()).send.is_empty());
    let id = step.send[0]["id"].clone();
    codex.message(&json!({ "id": id, "result": { "rateLimits": {} } }));
    assert_eq!(codex.message(&rate_limits_updated()).send.len(), 1);
}

#[test]
fn the_limits_read_are_the_account_s_usage_limits() {
    let (mut codex, _) = opened(start());
    codex.set_account(Some("/home/me/.codex".into()));
    let id = codex.message(&rate_limits_updated()).send[0]["id"].clone();
    let step = codex.message(&json!({ "id": id, "result": { "rateLimits": {
        "limitId": "codex",
        "primary": { "usedPercent": 42, "windowDurationMins": 300, "resetsAt": 1_792_500_000_u64 },
        "secondary": null,
    } } }));
    assert_eq!(
        step.events,
        [AgentEvent::UsageLimits(crate::usage::AccountUsage {
            agent: "codex".into(),
            account: Some("/home/me/.codex".into()),
            limits: vec![crate::usage::UsageLimit {
                label: "5h".into(),
                window: crate::usage::Window::Rolling { minutes: 300 },
                percent: 42.0,
                amount: None,
                resets_at: Some(1_792_500_000_000),
                severity: crate::usage::Severity::Normal,
            }],
        })]
    );
}

#[test]
fn limits_codex_refuses_to_read_tell_nothing() {
    let (mut codex, _) = opened(start());
    let id = codex.message(&rate_limits_updated()).send[0]["id"].clone();
    let step = codex.message(
        &json!({ "id": id, "error": { "code": -32600, "message": "chatgpt auth required" } }),
    );
    assert!(step.events.is_empty());
    assert_eq!(codex.message(&rate_limits_updated()).send.len(), 1);
}

#[test]
fn an_async_question_becomes_a_form_instead_of_plain_bullets() {
    let (mut codex, _) = opened(start());
    let step = codex.message(&json!({ "method": "item/completed", "params": {
        "threadId": "thr-1", "turnId": "t1", "item": {
            "type": "agentMessage", "id": "q1", "delivery": "async",
            "text": "Where?\n- staging\n- production",
            "questions": [{ "title": "Where?", "options": ["staging", "production"] }]
        }
    }}));
    let [
        AgentEvent::Asked {
            ask,
            question:
                crate::adapter::Question::Prompt {
                    questions,
                    tool_call,
                    ..
                },
        },
    ] = &step.events[..]
    else {
        panic!("a nonblocking form, got {:?}", step.events);
    };
    assert_eq!(ask.0, "async-q1");
    assert_eq!(questions[0].question, "Where?");
    assert_eq!(questions[0].options[0].label, "staging");
    assert_eq!(
        tool_call.fields.raw_input.as_ref().unwrap()["questions"][0]["question"],
        "Where?"
    );
    assert!(step.send.is_empty());
}

#[test]
fn a_question_without_options_still_offers_a_text_form() {
    let (mut codex, _) = opened(start());
    let step = codex.message(&json!({ "method": "item/completed", "params": {
        "threadId": "thr-1", "item": { "type": "agentMessage", "id": "q2",
        "delivery": "async", "text": "Which folder?", "questions": [{ "title": "Which folder?" }] }
    }}));
    assert!(
        matches!(&step.events[..], [AgentEvent::Asked { question: crate::adapter::Question::Prompt { questions, .. }, .. }] if questions[0].options.is_empty())
    );
}

#[test]
fn replayed_async_questions_are_history_and_do_not_ask_again() {
    let mut codex = Codex::new(start());
    codex.replay(&json!({ "type": "agentMessage", "id": "old-question", "delivery": "async", "text": "Where?", "questions": [{ "title": "Where?", "options": ["staging"] }] }), Some(1), Some(2));
    assert_eq!(codex.history.updates().count(), 1);
    assert!(matches!(
        codex.history.updates().next().unwrap().1,
        SessionUpdate::AgentMessageChunk(_)
    ));
}

#[test]
fn compaction_items_report_their_lifecycle_to_acp() {
    let (mut codex, _) = opened(start());
    for (method, status) in [
        ("item/started", "in_progress"),
        ("item/completed", "completed"),
    ] {
        let step = codex.message(&json!({ "method": method, "params": { "threadId": "thr-1", "item": { "type": "contextCompaction", "id": "compact-1" } } }));
        let values: Vec<Value> = step
            .events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::Update { update, .. } => Some(serde_json::to_value(update).unwrap()),
                _ => None,
            })
            .collect();
        assert!(
            values
                .iter()
                .any(|v| v["sessionUpdate"] == "compaction_update" && v["status"] == status),
            "{values:?}"
        );
    }
}

#[test]
fn a_final_file_patch_replaces_the_incomplete_patch_seen_at_start() {
    let (mut codex, _) = opened(start());
    codex.message(&json!({ "method": "item/started", "params": { "threadId": "thr-1", "item": { "type": "fileChange", "id": "edit-1", "changes": [] } } }));
    let step = codex.message(&json!({ "method": "item/completed", "params": { "threadId": "thr-1", "item": { "type": "fileChange", "id": "edit-1", "status": "completed", "changes": [{ "path": "/work/a", "kind": { "type": "add" }, "diff": "hello\n" }] } } }));
    let [
        AgentEvent::Update {
            update: SessionUpdate::ToolCallUpdate(call),
            ..
        },
    ] = &step.events[..]
    else {
        panic!("{:?}", step.events)
    };
    assert_eq!(call.fields.title.as_deref(), Some("Write /work/a"));
    assert_eq!(call.fields.content.as_ref().unwrap().len(), 1);
    assert_eq!(
        call.fields.locations.as_ref().unwrap()[0].path,
        PathBuf::from("/work/a")
    );
}

#[test]
fn an_unreadable_history_refuses_to_open_instead_of_claiming_an_empty_replay() {
    let mut codex = Codex::new(Start {
        thread: Some("thr-1".into()),
        replay: true,
        ..start()
    });
    codex.begin();
    codex.message(&json!({ "id": 1, "result": {} }));
    codex.message(&json!({ "id": 2, "result": { "thread": { "id": "thr-1" } } }));
    codex.message(&json!({ "id": 3, "error": { "code": -32601, "message": "not supported" } }));
    let step = codex.message(
        &json!({ "id": 4, "error": { "code": -32000, "message": "cannot read history" } }),
    );
    assert!(
        matches!(step.opened, Some(Err(Refused::Failed(_)))),
        "{:?}",
        step.opened
    );
}

#[test]
fn user_images_and_mentions_are_not_lost_when_history_is_replayed() {
    let mut codex = Codex::new(start());
    codex.replay(
        &json!({ "type": "userMessage", "id": "u1", "content": [
        { "type": "image", "url": "data:image/png;base64,aGk=" },
        { "type": "localImage", "path": "/work/a.png" },
        { "type": "mention", "name": "Docs", "path": "https://example.com/docs" }
    ] }),
        None,
        None,
    );
    assert_eq!(codex.history.updates().count(), 3);
    assert!(
        matches!(codex.history.updates().next().unwrap().1, SessionUpdate::UserMessageChunk(chunk) if matches!(&chunk.content, ContentBlock::Image(_)))
    );
    assert!(!format!("{:?}", codex.history.updates().nth(2).unwrap()).contains("$Docs"));
}

#[test]
fn an_idle_server_exit_with_an_open_question_is_still_reported() {
    let (mut codex, _) = opened(start());
    assert!(codex.exited().events.contains(&AgentEvent::Exited));
    assert!(
        codex.exited().events.is_empty(),
        "the exit is reported once"
    );
}

#[test]
fn command_output_is_visible_before_the_command_finishes() {
    let (mut codex, _) = opened(start());
    codex.message(&json!({ "method": "item/started", "params": { "threadId": "thr-1", "item": { "id": "cmd", "type": "commandExecution", "command": "cargo test", "status": "inProgress" } } }));
    for delta in ["first\n", "second\n"] {
        let step = codex.message(&json!({ "method": "item/commandExecution/outputDelta", "params": { "threadId": "thr-1", "itemId": "cmd", "delta": delta } }));
        assert!(
            matches!(&step.events[..], [AgentEvent::Update { update: SessionUpdate::ToolCallUpdate(call), .. }] if call.fields.content.is_some())
        );
    }
}

#[test]
fn native_subagent_activity_creates_a_child_and_reports_its_state() {
    let (mut codex, _) = opened(start());
    let item = json!({ "type": "subAgentActivity", "id": "child-start", "kind": "started", "agentThreadId": "child", "agentPath": "/root/review", "model": "gpt-test" });
    let started = codex.message(
        &json!({ "method": "item/completed", "params": { "threadId": "thr-1", "item": item } }),
    );
    assert!(started.events.iter().any(|e| matches!(
        e,
        AgentEvent::Update {
            update: SessionUpdate::SubagentUpdate(_),
            ..
        }
    )));
    let text = codex.message(&json!({ "method": "item/agentMessage/delta", "params": { "threadId": "child", "itemId": "m", "delta": "review done" } }));
    assert!(
        matches!(&text.events[..], [AgentEvent::Update { session, .. }] if session == &SessionId::new("child"))
    );
}

#[test]
fn compaction_in_progress_ends_cancelled_when_its_turn_is_interrupted() {
    let (mut codex, _) = opened(start());
    prompt(&mut codex, "p1", "work");
    codex.message(&json!({ "method": "turn/started", "params": { "threadId": "thr-1", "turn": { "id": "t1" } } }));
    codex.message(&json!({ "method": "item/started", "params": { "threadId": "thr-1", "item": { "type": "contextCompaction", "id": "c1" } } }));
    let step = codex.message(&json!({ "method": "turn/completed", "params": { "threadId": "thr-1", "turn": { "id": "t1", "status": "interrupted" } } }));
    assert!(step.events.iter().any(|e| matches!(e, AgentEvent::Update { update: SessionUpdate::CompactionUpdate(c), .. } if c.status == CompactionStatus::Cancelled)));
}

#[test]
fn deferred_history_output_is_read_before_later_items_are_replayed() {
    let mut codex = Codex::new(Start {
        thread: Some("thr-1".into()),
        replay: true,
        ..start()
    });
    codex.begin();
    codex.message(&json!({ "id": 1, "result": {} }));
    codex.message(&json!({ "id": 2, "result": { "thread": { "id": "thr-1" } } }));
    let entry = json!({ "turnId": "old-turn", "outputDeferred": true, "startedAtMs": 10, "completedAtMs": 20,
        "item": { "id": "cmd", "type": "commandExecution", "command": "ls", "status": "completed", "aggregatedOutput": null } });
    let step = codex.message(&json!({ "id": 3, "result": { "data": [entry, { "turnId": "old-turn", "item": { "type": "agentMessage", "id": "after", "text": "Done" } }], "nextCursor": null } }));
    assert!(step.opened.is_none());
    assert_eq!(step.send[0]["method"], "thread/items/read");
    let step = codex.message(&json!({ "id": step.send[0]["id"], "result": { "data": [{ "turnId": "old-turn", "item": { "id": "cmd", "type": "commandExecution", "command": "ls", "status": "completed", "aggregatedOutput": "a.rs", "exitCode": 0 } }] } }));
    let thread = step.opened.unwrap().unwrap();
    assert_eq!(thread.updates().count(), 3);
    assert!(
        matches!(thread.updates().nth(1).unwrap().1, SessionUpdate::ToolCallUpdate(c) if c.fields.content.is_some())
    );
    assert!(matches!(
        thread.updates().nth(2).unwrap().1,
        SessionUpdate::AgentMessageChunk(_)
    ));
}

/// A translation whose turn `t1`, of `p1`, Codex took.
fn running() -> Codex {
    let (mut codex, _) = opened(start());
    prompt(&mut codex, "p1", "hi");
    codex.message(&json!({ "id": 5, "result": { "turn": { "id": "t1" } } }));
    codex
}

fn completed(codex: &mut Codex, turn: &str) -> Step {
    codex.message(&json!({ "method": "turn/completed", "params": { "threadId": "thr-1", "turn": { "id": turn, "status": "completed", "items": [] } } }))
}

fn user_message(id: &str) -> Value {
    json!({ "method": "item/started", "params": { "threadId": "thr-1", "turnId": "t1", "item": { "type": "userMessage", "id": format!("item-{id}"), "clientId": id, "content": [] } } })
}

#[test]
fn a_turn_codex_took_takes_prompts_in() {
    let (mut codex, _) = opened(start());
    prompt(&mut codex, "p1", "hi");
    let response = codex.message(&json!({ "id": 5, "result": { "turn": { "id": "t1" } } }));
    assert_eq!(response.events, [taken("p1")]);
}

#[test]
fn a_turn_named_only_once_started_takes_prompts_in_from_then() {
    let (mut codex, _) = opened(start());
    prompt(&mut codex, "p1", "hi");
    let response = codex.message(&json!({ "id": 5, "result": {} }));
    assert_eq!(response.events, [taken("p1")]);
    let started = codex.message(&json!({ "method": "turn/started", "params": { "threadId": "thr-1", "turn": { "id": "t1" } } }));
    assert!(started.events.is_empty());
}

#[test]
fn a_built_in_command_s_turn_takes_no_prompt_in() {
    let (mut codex, _) = opened(start());
    prompt(&mut codex, "p1", "/compact");
    codex.message(&json!({ "id": 5, "result": {} }));
    let started = codex.message(&json!({ "method": "turn/started", "params": { "threadId": "thr-1", "turn": { "id": "t1" } } }));
    assert!(started.events.is_empty(), "{:?}", started.events);
}

#[test]
fn a_prompt_handed_during_the_turn_steers_it() {
    let mut codex = running();
    let step = prompt(&mut codex, "p2", "also this");
    assert_eq!(
        step.send,
        [json!({
            "id": 6,
            "method": "turn/steer",
            "params": {
                "threadId": "thr-1",
                "expectedTurnId": "t1",
                "input": [{ "type": "text", "text": "also this", "text_elements": [] }],
                "clientUserMessageId": "p2",
                "additionalContext": {},
            },
        })]
    );
    assert!(step.events.is_empty());
}

#[test]
fn a_steer_codex_accepts_takes_the_prompt_once() {
    let mut codex = running();
    prompt(&mut codex, "p2", "also this");
    let accepted = codex.message(&json!({ "id": 6, "result": { "turnId": "t1" } }));
    assert_eq!(accepted.events, [taken("p2")]);
    let item = codex.message(&user_message("p2"));
    assert!(item.events.is_empty(), "{:?}", item.events);
    let ended = completed(&mut codex, "t1");
    assert!(runs_nothing(&ended), "{:?}", ended.send);
}

#[test]
fn a_steered_prompt_codex_tells_as_its_user_message_is_taken() {
    let mut codex = running();
    prompt(&mut codex, "p2", "also this");
    let item = codex.message(&user_message("p2"));
    assert_eq!(item.events, [taken("p2")]);
    let accepted = codex.message(&json!({ "id": 6, "result": { "turnId": "t1" } }));
    assert!(accepted.events.is_empty(), "{:?}", accepted.events);
}

#[test]
fn a_steer_codex_refuses_runs_the_prompt_as_the_next_turn() {
    let mut codex = running();
    prompt(&mut codex, "p2", "also this");
    let refused = codex.message(
        &json!({ "id": 6, "error": { "code": -32600, "message": "active turn not steerable" } }),
    );
    assert!(refused.events.is_empty());
    assert!(refused.send.is_empty(), "{:?}", refused.send);
    let ended = completed(&mut codex, "t1");
    assert_eq!(
        ended.events,
        [AgentEvent::TurnEnded {
            stop: StopReason::EndTurn
        }]
    );
    assert_eq!(ended.send[0]["method"], "turn/start");
    assert_eq!(ended.send[0]["params"]["clientUserMessageId"], "p2");
    let response =
        codex.message(&json!({ "id": ended.send[0]["id"], "result": { "turn": { "id": "t2" } } }));
    assert_eq!(response.events, [taken("p2")]);
}

#[test]
fn a_steer_refused_once_the_turn_ended_starts_the_prompt_s_turn_at_once() {
    let mut codex = running();
    prompt(&mut codex, "p2", "also this");
    let ended = completed(&mut codex, "t1");
    assert!(runs_nothing(&ended), "{:?}", ended.send);
    let refused = codex
        .message(&json!({ "id": 6, "error": { "code": -32600, "message": "no active turn" } }));
    assert_eq!(refused.send[0]["method"], "turn/start");
    assert_eq!(refused.send[0]["params"]["clientUserMessageId"], "p2");
}

#[test]
fn prompts_left_for_the_next_turn_run_in_order_and_steer_it() {
    let mut codex = running();
    prompt(&mut codex, "p2", "second");
    prompt(&mut codex, "p3", "third");
    codex.message(&json!({ "id": 6, "error": { "code": -32600, "message": "no" } }));
    codex.message(&json!({ "id": 7, "error": { "code": -32600, "message": "no" } }));
    let ended = completed(&mut codex, "t1");
    assert_eq!(ended.send.len(), 1);
    assert_eq!(ended.send[0]["params"]["clientUserMessageId"], "p2");
    let response =
        codex.message(&json!({ "id": ended.send[0]["id"], "result": { "turn": { "id": "t2" } } }));
    assert_eq!(response.events, [taken("p2")]);
    assert_eq!(response.send[0]["method"], "turn/steer");
    assert_eq!(response.send[0]["params"]["expectedTurnId"], "t2");
    assert_eq!(response.send[0]["params"]["clientUserMessageId"], "p3");
}

#[test]
fn a_prompt_handed_behind_one_left_for_the_next_turn_waits_with_it() {
    let mut codex = running();
    prompt(&mut codex, "p2", "second");
    codex.message(&json!({ "id": 6, "error": { "code": -32600, "message": "no" } }));
    let step = prompt(&mut codex, "p3", "third");
    assert!(step.send.is_empty(), "{:?}", step.send);
}

#[test]
fn a_built_in_command_handed_during_a_turn_runs_once_the_turn_ends() {
    let mut codex = running();
    let step = prompt(&mut codex, "p2", "/compact");
    assert!(step.send.is_empty(), "{:?}", step.send);
    let ended = completed(&mut codex, "t1");
    assert_eq!(ended.send[0]["method"], "thread/compact/start");
}

#[test]
fn a_withdrawn_prompt_codex_was_not_steered_with_is_given_back_and_not_run() {
    let mut codex = running();
    prompt(&mut codex, "p2", "second");
    codex.message(&json!({ "id": 6, "error": { "code": -32600, "message": "no" } }));
    let step = codex.command(AgentCommand::Withdraw {
        ids: vec![PromptId("p2".into())],
    });
    assert!(step.send.is_empty(), "{:?}", step.send);
    assert_eq!(
        step.events,
        [AgentEvent::Recalled {
            id: PromptId("p2".into()),
            recalled: true,
        }]
    );
    let ended = completed(&mut codex, "t1");
    assert!(runs_nothing(&ended), "{:?}", ended.send);
}

#[test]
fn a_prompt_withdrawn_while_steering_is_not_run_when_the_steer_is_refused() {
    let mut codex = running();
    prompt(&mut codex, "p2", "second");
    let withdrawn = codex.command(AgentCommand::Withdraw {
        ids: vec![PromptId("p2".into())],
    });
    assert_eq!(
        withdrawn.events,
        [AgentEvent::Recalled {
            id: PromptId("p2".into()),
            recalled: false,
        }],
        "a steer is not taken back"
    );
    completed(&mut codex, "t1");
    let refused = codex.message(&json!({ "id": 6, "error": { "code": -32600, "message": "no" } }));
    assert!(refused.send.is_empty() && refused.events.is_empty());
}

#[test]
fn an_app_server_that_ends_forgets_the_prompts_handed_to_it() {
    let mut codex = running();
    prompt(&mut codex, "p2", "second");
    assert_eq!(codex.exited().events, [AgentEvent::Exited]);
    let refused = codex.message(&json!({ "id": 6, "error": { "code": -32600, "message": "no" } }));
    assert!(refused.send.is_empty() && refused.events.is_empty());
}

#[test]
fn a_next_turn_codex_refuses_to_start_runs_the_one_left_after_it() {
    let mut codex = running();
    prompt(&mut codex, "p2", "/compact");
    prompt(&mut codex, "p3", "third");
    let ended = completed(&mut codex, "t1");
    assert_eq!(ended.send[0]["method"], "thread/compact/start");
    let refused = codex.message(
        &json!({ "id": ended.send[0]["id"], "error": { "code": -32600, "message": "busy" } }),
    );
    assert_eq!(
        refused.events,
        [AgentEvent::TurnFailed {
            error: "busy".into()
        }]
    );
    assert_eq!(refused.send[0]["method"], "turn/start");
    assert_eq!(refused.send[0]["params"]["clientUserMessageId"], "p3");
}

#[test]
fn a_turn_that_needs_a_sign_in_starts_none_of_those_left_for_the_next() {
    let mut codex = running();
    prompt(&mut codex, "p2", "second");
    codex.message(&json!({ "id": 6, "error": { "code": -32600, "message": "no" } }));
    let step = codex.message(&json!({ "method": "turn/completed", "params": { "threadId": "thr-1", "turn": { "id": "t1", "status": "failed",
        "error": { "message": "401 Unauthorized", "codexErrorInfo": "unauthorized" } } } }));
    assert!(runs_nothing(&step), "{:?}", step.send);
}

#[test]
fn a_prompt_still_being_steered_when_its_turn_is_stopped_ends_cancelled_unrun() {
    let mut codex = running();
    prompt(&mut codex, "p2", "second");
    // The turn ends before Codex answers the steer: the session runs p2 next.
    completed(&mut codex, "t1");
    let interrupt = codex.command(AgentCommand::Interrupt);
    assert!(interrupt.send.is_empty(), "{:?}", interrupt.send);
    let refused = codex
        .message(&json!({ "id": 6, "error": { "code": -32600, "message": "no active turn" } }));
    assert!(refused.send.is_empty(), "{:?}", refused.send);
    assert_eq!(
        refused.events,
        [AgentEvent::TurnEnded {
            stop: StopReason::Cancelled
        }]
    );
}

#[test]
fn a_steer_refused_after_a_turn_that_needs_a_sign_in_starts_nothing() {
    let mut codex = running();
    prompt(&mut codex, "p2", "second");
    codex.message(&json!({ "method": "turn/completed", "params": { "threadId": "thr-1", "turn": { "id": "t1", "status": "failed",
        "error": { "message": "401 Unauthorized", "codexErrorInfo": "unauthorized" } } } }));
    // Read before the session's withdrawal of p2 reaches the translation.
    let refused = codex
        .message(&json!({ "id": 6, "error": { "code": -32600, "message": "no active turn" } }));
    assert!(refused.send.is_empty(), "{:?}", refused.send);
    let next = prompt(&mut codex, "p3", "signed in again");
    assert_eq!(next.send[0]["method"], "turn/start");
}

#[test]
fn a_turn_started_for_a_prompt_the_session_then_withdrew_is_stopped_unreported() {
    let mut codex = running();
    prompt(&mut codex, "p2", "/compact");
    // The turn ends before the session's cancel reaches the translation.
    let ended = completed(&mut codex, "t1");
    assert_eq!(ended.send[0]["method"], "thread/compact/start");
    let withdrawn = codex.command(AgentCommand::Withdraw {
        ids: vec![PromptId("p2".into())],
    });
    assert!(withdrawn.send.is_empty(), "{:?}", withdrawn.send);
    assert_eq!(
        withdrawn.events,
        [AgentEvent::Recalled {
            id: PromptId("p2".into()),
            recalled: false,
        }]
    );
    let answered = codex.message(&json!({ "id": ended.send[0]["id"], "result": {} }));
    assert!(answered.events.is_empty(), "{:?}", answered.events);
    let started = codex.message(&json!({ "method": "turn/started", "params": { "threadId": "thr-1", "turn": { "id": "t2" } } }));
    assert!(started.events.is_empty(), "{:?}", started.events);
    assert_eq!(started.send[0]["method"], "turn/interrupt");
    assert_eq!(started.send[0]["params"]["turnId"], "t2");
    let stopped = codex.message(&json!({ "method": "turn/completed", "params": { "threadId": "thr-1", "turn": { "id": "t2", "status": "interrupted" } } }));
    assert!(stopped.events.is_empty(), "{:?}", stopped.events);
    let next = prompt(&mut codex, "p3", "next");
    assert_eq!(next.send[0]["method"], "turn/start");
}

/// Each turn bound a thread's history holds: `"began"` or how the turn
/// ended, and when.
fn turn_bounds(thread: &Thread) -> Vec<(String, Option<u64>)> {
    thread
        .history
        .iter()
        .filter_map(|entry| match entry {
            HistoryEntry::TurnBegan { at } => Some(("began".into(), *at)),
            HistoryEntry::TurnEnded { ending, at } => Some((format!("{ending:?}"), *at)),
            _ => None,
        })
        .collect()
}

/// A translation resuming thread `thr-1`, asked for its items.
fn resuming() -> Codex {
    let mut codex = Codex::new(Start {
        thread: Some("thr-1".into()),
        replay: true,
        ..start()
    });
    codex.begin();
    codex.message(&json!({ "id": 1, "result": {} }));
    codex.message(&json!({ "id": 2, "result": { "thread": { "id": "thr-1" } } }));
    codex
}

#[test]
fn a_listed_thread_s_turns_begin_and_end_where_its_items_change_turns() {
    let mut codex = resuming();
    let step = codex.message(&json!({ "id": 3, "result": { "data": [
        { "turnId": "t1", "startedAtMs": 10, "completedAtMs": 10, "item": { "type": "userMessage", "id": "u1", "content": [{ "type": "text", "text": "hi" }] } },
        { "turnId": "t1", "startedAtMs": 11, "completedAtMs": 15, "item": { "type": "agentMessage", "id": "m1", "text": "hello" } },
    ], "nextCursor": "page-2" } }));
    assert!(step.opened.is_none());
    let step = codex.message(&json!({ "id": step.send[0]["id"], "result": { "data": [
        { "turnId": "t2", "startedAtMs": 20, "completedAtMs": 20, "item": { "type": "userMessage", "id": "u2", "content": [{ "type": "text", "text": "again" }] } },
        { "turnId": "t2", "startedAtMs": 21, "completedAtMs": 29, "item": { "type": "agentMessage", "id": "m2", "text": "hello again" } },
    ], "nextCursor": null } }));
    let thread = step.opened.unwrap().unwrap();
    assert_eq!(
        turn_bounds(&thread),
        [
            ("began".into(), Some(10)),
            ("None".into(), Some(15)),
            ("began".into(), Some(20)),
            ("None".into(), Some(29)),
        ]
    );
    assert!(matches!(
        thread.history.first(),
        Some(HistoryEntry::TurnBegan { .. })
    ));
    assert!(matches!(
        thread.history.last(),
        Some(HistoryEntry::TurnEnded { .. })
    ));
}

#[test]
fn a_read_thread_s_turns_end_as_their_status_says() {
    let mut codex = resuming();
    let step = codex
        .message(&json!({ "id": 3, "error": { "code": -32601, "message": "unknown method" } }));
    assert_eq!(step.send[0]["method"], "thread/read");
    let turn = |id: &str, status: &str, started: u64, completed: Value, error: Value| {
        json!({ "id": id, "status": status, "startedAt": started, "completedAt": completed, "error": error,
            "items": [{ "type": "userMessage", "id": format!("u-{id}"), "content": [{ "type": "text", "text": id }] }] })
    };
    let step = codex.message(
        &json!({ "id": step.send[0]["id"], "result": { "thread": { "id": "thr-1", "turns": [
        turn("t1", "completed", 1, json!(2), Value::Null),
        turn("t2", "interrupted", 3, json!(4), Value::Null),
        turn("t3", "failed", 5, json!(6), json!({ "message": "boom" })),
        turn("t4", "inProgress", 7, Value::Null, Value::Null),
    ] } } }),
    );
    let thread = step.opened.unwrap().unwrap();
    assert_eq!(
        turn_bounds(&thread),
        [
            ("began".into(), Some(1000)),
            ("Some(Stopped(EndTurn))".into(), Some(2000)),
            ("began".into(), Some(3000)),
            ("Some(Stopped(Cancelled))".into(), Some(4000)),
            ("began".into(), Some(5000)),
            ("Some(Failed(\"boom\"))".into(), Some(6000)),
            ("began".into(), Some(7000)),
        ]
    );
}

#[cfg(feature = "v2")]
#[test]
fn a_replayed_prompt_says_when_it_was_taken() {
    let mut codex = Codex::new(start());
    codex.replay(
        &json!({ "type": "userMessage", "id": "u1", "clientId": "p1", "content": [{ "type": "text", "text": "hi" }] }),
        Some(42),
        Some(42),
    );
    let taken: Vec<Value> = codex
        .history
        .history
        .iter()
        .filter_map(|entry| match entry {
            HistoryEntry::V2Update { update, .. } => serde_json::to_value(update).ok(),
            _ => None,
        })
        .collect();
    assert_eq!(
        taken,
        [json!({
            "sessionUpdate": "user_message", "messageId": "p1",
            "_meta": { "acpAdapter": { "at": 42 } },
        })]
    );
}

#[cfg(feature = "v2")]
#[test]
fn a_reasoning_item_says_when_it_ran() {
    let (mut codex, _) = opened(start());
    let thought_times = |events: &[AgentEvent]| -> Vec<Value> {
        events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::V2Update { update, .. } => serde_json::to_value(update).ok(),
                _ => None,
            })
            .collect()
    };
    let item = json!({ "type": "reasoning", "id": "rs-1", "summary": [], "content": [] });
    let started = codex.message(&json!({ "method": "item/started", "params": { "threadId": "thr-1", "startedAtMs": 10, "item": item } }));
    assert_eq!(
        thought_times(&started.events),
        Vec::<Value>::new(),
        "no thought yet"
    );
    let delta = codex.message(&json!({ "method": "item/reasoning/summaryTextDelta", "params": { "threadId": "thr-1", "itemId": "rs-1", "summaryIndex": 0, "delta": "Looking" } }));
    assert_eq!(
        thought_times(&delta.events),
        [
            json!({ "sessionUpdate": "agent_thought", "messageId": "rs-1",
            "_meta": { "acpAdapter": { "startedAt": 10 } } })
        ]
    );
    let completed = codex.message(
        &json!({ "method": "item/completed", "params": { "threadId": "thr-1", "completedAtMs": 20,
        "item": { "type": "reasoning", "id": "rs-1", "summary": ["Looking"], "content": [] } } }),
    );
    assert_eq!(
        thought_times(&completed.events),
        [
            json!({ "sessionUpdate": "agent_thought", "messageId": "rs-1",
            "_meta": { "acpAdapter": { "startedAt": 10, "endedAt": 20 } } })
        ]
    );
}

#[cfg(feature = "v2")]
#[test]
fn a_replayed_reasoning_item_says_when_it_ran() {
    let mut codex = Codex::new(start());
    codex.replay(
        &json!({ "type": "reasoning", "id": "rs-1", "summary": ["Off by one."], "content": [] }),
        Some(5),
        Some(9),
    );
    let times: Vec<Value> = codex
        .history
        .history
        .iter()
        .filter_map(|entry| match entry {
            HistoryEntry::V2Update { update, .. } => serde_json::to_value(update).ok(),
            _ => None,
        })
        .collect();
    assert_eq!(
        times,
        [
            json!({ "sessionUpdate": "agent_thought", "messageId": "rs-1",
            "_meta": { "acpAdapter": { "startedAt": 5, "endedAt": 9 } } })
        ]
    );
}

#[cfg(feature = "v2")]
#[test]
fn a_reasoning_item_without_text_says_no_time() {
    let (mut codex, _) = opened(start());
    codex.message(
        &json!({ "method": "item/started", "params": { "threadId": "thr-1", "startedAtMs": 10,
        "item": { "type": "reasoning", "id": "rs-1", "summary": [], "content": [] } } }),
    );
    let completed = codex.message(
        &json!({ "method": "item/completed", "params": { "threadId": "thr-1", "completedAtMs": 20,
        "item": { "type": "reasoning", "id": "rs-1", "summary": [], "content": [] } } }),
    );
    assert!(
        !completed
            .events
            .iter()
            .any(|event| matches!(event, AgentEvent::V2Update { .. }))
    );
}

/// The times the compaction and subagent updates among `events` say.
fn ran(events: &[AgentEvent]) -> Vec<Value> {
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::Update {
                update: update @ (SessionUpdate::CompactionUpdate(_) | SessionUpdate::SubagentUpdate(_)),
                ..
            } => Some(serde_json::to_value(update).unwrap()["_meta"]["acpAdapter"].clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_compaction_item_says_when_it_ran() {
    let (mut codex, _) = opened(start());
    let started = codex.message(
        &json!({ "method": "item/started", "params": { "threadId": "thr-1", "startedAtMs": 5,
        "item": { "type": "contextCompaction", "id": "c1" } } }),
    );
    assert_eq!(ran(&started.events), [json!({ "startedAt": 5 })]);
    let completed = codex.message(
        &json!({ "method": "item/completed", "params": { "threadId": "thr-1", "completedAtMs": 9,
        "item": { "type": "contextCompaction", "id": "c1" } } }),
    );
    assert_eq!(
        ran(&completed.events),
        [json!({ "startedAt": 5, "endedAt": 9 })]
    );
}

#[test]
fn a_subagent_says_when_it_ran() {
    let (mut codex, _) = opened(start());
    let item = json!({ "type": "subAgentActivity", "id": "child-start", "kind": "started", "agentThreadId": "child", "agentPath": "/root/review" });
    let started = codex.message(&json!({ "method": "item/completed", "params": { "threadId": "thr-1", "completedAtMs": 10, "item": item } }));
    assert_eq!(
        ran(&started.events).last(),
        Some(&json!({ "startedAt": 10 }))
    );
    let ended = codex.message(
        &json!({ "method": "turn/completed", "params": { "threadId": "child",
        "turn": { "id": "ct1", "status": "completed", "completedAt": 20 } } }),
    );
    assert_eq!(
        ran(&ended.events),
        [json!({ "startedAt": 10, "endedAt": 20_000 })]
    );
}

#[test]
fn usage_is_told_each_time_codex_counts_tokens() {
    let mut codex = running();
    let counted = |codex: &mut Codex, total: u64| {
        let step = codex.message(&json!({ "method": "thread/tokenUsage/updated", "params": { "threadId": "thr-1", "turnId": "t1",
            "tokenUsage": { "total": { "totalTokens": total, "reasoningOutputTokens": 0 },
                "last": { "totalTokens": total, "reasoningOutputTokens": 0 }, "modelContextWindow": 258_400 } } }));
        step.events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::Update {
                    update: SessionUpdate::UsageUpdate(usage),
                    ..
                } => Some((usage.used, usage.size)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(counted(&mut codex, 1_000), [(1_000, 258_400)]);
    assert_eq!(counted(&mut codex, 2_500), [(2_500, 258_400)]);
}

#[cfg(feature = "turn-usage")]
#[test]
fn a_turn_s_token_usage_is_what_codex_counted_during_it() {
    let mut codex = running();
    let counted = |codex: &mut Codex, total: u64, last: u64| {
        let tokens = |n: u64| {
            json!({ "totalTokens": n, "inputTokens": n * 8 / 10,
            "cachedInputTokens": n / 2, "cacheWriteInputTokens": n / 20, "outputTokens": n / 5,
            "reasoningOutputTokens": n / 10 })
        };
        codex.message(&json!({ "method": "thread/tokenUsage/updated", "params": { "threadId": "thr-1", "turnId": "t1",
            "tokenUsage": { "total": tokens(total), "last": tokens(last), "modelContextWindow": 258_400 } } }));
    };
    // The thread had spent tokens before this turn: only its first request
    // counts, then what the total grows by.
    counted(&mut codex, 10_000, 1_000);
    counted(&mut codex, 12_000, 2_000);
    let ended = completed(&mut codex, "t1");
    let usage = ended
        .events
        .iter()
        .find_map(|event| match event {
            AgentEvent::TurnUsage { usage } => Some(serde_json::to_value(usage).unwrap()),
            _ => None,
        })
        .expect("the turn's usage is told");
    assert_eq!(
        usage,
        json!({ "totalTokens": 3_000, "inputTokens": 2_400, "outputTokens": 600,
            "thoughtTokens": 300, "cachedReadTokens": 1_500, "cachedWriteTokens": 150 })
    );
    assert!(
        matches!(ended.events.last(), Some(AgentEvent::TurnEnded { .. })),
        "told before the turn ends"
    );
}

#[cfg(feature = "turn-usage")]
#[test]
fn a_full_context_window_is_not_counted_as_tokens_the_turn_spent() {
    let mut codex = running();
    let counted = |codex: &mut Codex, total: Value, last: Value| {
        codex.message(&json!({ "method": "thread/tokenUsage/updated", "params": { "threadId": "thr-1", "turnId": "t1",
            "tokenUsage": { "total": total, "last": last, "modelContextWindow": 258_400 } } }));
    };
    let tokens = |total: u64, input: u64, output: u64| {
        json!({ "totalTokens": total, "inputTokens": input, "cachedInputTokens": 0,
            "outputTokens": output, "reasoningOutputTokens": 0 })
    };
    counted(&mut codex, tokens(1_000, 900, 100), tokens(1_000, 900, 100));
    // Codex fills the total to the window when the context overflows,
    // which no request spent.
    counted(&mut codex, tokens(258_400, 0, 0), tokens(257_400, 0, 0));
    counted(&mut codex, tokens(258_900, 450, 50), tokens(500, 450, 50));
    let ended = completed(&mut codex, "t1");
    let usage = ended
        .events
        .iter()
        .find_map(|event| match event {
            AgentEvent::TurnUsage { usage } => Some(serde_json::to_value(usage).unwrap()),
            _ => None,
        })
        .expect("the turn's usage is told");
    assert_eq!(
        usage,
        json!({ "totalTokens": 1_500, "inputTokens": 1_350, "outputTokens": 150,
            "thoughtTokens": 0, "cachedReadTokens": 0 })
    );
}

// A prompt's context reaches Codex as application context, which Codex gives
// the model as a developer message and never shows as the user's.

/// The request `step` sends by `method`.
fn sent_request<'a>(step: &'a Step, method: &str) -> &'a Value {
    step.send
        .iter()
        .find(|sent| sent["method"] == method)
        .unwrap_or_else(|| panic!("{method} in {:?}", step.send))
}

/// Whether `step` asks Codex for nothing but what it still runs.
fn runs_nothing(step: &Step) -> bool {
    step.send
        .iter()
        .all(|sent| sent["method"] == "thread/backgroundTerminals/list")
}

/// Runs `step`'s turn to its end.
fn run_through(codex: &mut Codex, step: &Step, turn: &str) {
    let id = sent_request(step, "turn/start")["id"].clone();
    codex.message(&json!({ "id": id, "result": { "turn": { "id": turn } } }));
    completed(codex, turn);
}

fn with_context(codex: &mut Codex, id: &str, text: &str, context: &[&str]) -> Step {
    codex.command(AgentCommand::Prompt {
        id: PromptId(id.into()),
        prompt: vec![ContentBlock::from(text.to_string())],
        context: context.iter().map(|item| item.to_string()).collect(),
    })
}

#[test]
fn a_prompt_s_context_starts_its_turn_as_application_context_apart_from_the_input() {
    let (mut codex, _) = opened(start());
    let step = with_context(
        &mut codex,
        "p1",
        "hi",
        &["The timeline is empty.", "Name: work"],
    );
    let params = &step.send[0]["params"];
    assert_eq!(step.send[0]["method"], "turn/start");
    assert_eq!(
        params["input"],
        json!([{ "type": "text", "text": "hi", "text_elements": [] }])
    );
    assert_eq!(
        params["additionalContext"],
        json!({
            "context_p1_0000000000": { "kind": "application", "value": "The timeline is empty." },
            "context_p1_0000000001": { "kind": "application", "value": "Name: work" },
        })
    );
}

#[test]
fn each_prompt_s_context_is_given_anew_even_when_it_repeats() {
    let (mut codex, _) = opened(start());
    let first = with_context(&mut codex, "p1", "hi", &["Plan first."]);
    run_through(&mut codex, &first, "t1");
    let step = with_context(&mut codex, "p2", "go on", &["Plan first."]);
    assert_eq!(
        sent_request(&step, "turn/start")["params"]["additionalContext"],
        json!({ "context_p2_0000000000": { "kind": "application", "value": "Plan first." } })
    );
}

#[test]
fn a_prompt_without_context_after_one_with_it_clears_codex_s_context() {
    let (mut codex, _) = opened(start());
    let first = with_context(&mut codex, "p1", "hi", &["Plan first."]);
    run_through(&mut codex, &first, "t1");
    let cleared = prompt(&mut codex, "p2", "go on");
    assert_eq!(
        sent_request(&cleared, "turn/start")["params"]["additionalContext"],
        json!({})
    );
    run_through(&mut codex, &cleared, "t2");
    let plain = prompt(&mut codex, "p3", "and on");
    assert_eq!(
        sent_request(&plain, "turn/start")["params"]["additionalContext"],
        json!({}),
        "a clear Codex refused, or one from before a resume, is not taken for done"
    );
}

#[test]
fn a_prompt_without_context_clears_what_codex_kept_from_before_a_resume() {
    let (mut codex, _) = opened(start());
    let plain = prompt(&mut codex, "p1", "hi");
    assert_eq!(
        sent_request(&plain, "turn/start")["params"]["additionalContext"],
        json!({})
    );
}

#[test]
fn codex_orders_a_prompt_s_context_as_the_client_gave_it() {
    let (mut codex, _) = opened(start());
    let items: Vec<String> = (1..=11).map(|n| format!("item {n}")).collect();
    let items: Vec<&str> = items.iter().map(String::as_str).collect();
    let step = with_context(&mut codex, "p1", "hi", &items);
    // Codex keeps application context in a map ordered by key.
    let given: std::collections::BTreeMap<String, Value> = serde_json::from_value(
        sent_request(&step, "turn/start")["params"]["additionalContext"].clone(),
    )
    .unwrap();
    let values: Vec<&str> = given
        .values()
        .map(|item| item["value"].as_str().unwrap())
        .collect();
    assert_eq!(values, items);
}

#[test]
fn a_prompt_steered_into_the_turn_takes_its_context() {
    let mut codex = running();
    let step = with_context(&mut codex, "p2", "also this", &["Plan first."]);
    assert_eq!(step.send[0]["method"], "turn/steer");
    assert_eq!(
        sent_request(&step, "turn/steer")["params"]["additionalContext"],
        json!({ "context_p2_0000000000": { "kind": "application", "value": "Plan first." } })
    );
}

fn doings(step: &Step) -> Vec<Value> {
    step.events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::Doing(doing) => Some(serde_json::to_value(doing).unwrap()),
            _ => None,
        })
        .collect()
}

fn item(method: &str, thread: &str, item: Value) -> Value {
    json!({ "method": method, "params": {
        "threadId": thread, "startedAtMs": 10, "completedAtMs": 20, "item": item } })
}

#[test]
fn a_reasoning_item_is_thinking_until_it_completes_whether_or_not_it_has_text() {
    let (mut codex, _) = opened(start());
    let reasoning = json!({ "type": "reasoning", "id": "rs-1", "summary": [], "content": [] });
    let started = codex.message(&item("item/started", "thr-1", reasoning.clone()));
    assert_eq!(
        doings(&started),
        [json!({ "type": "thinking", "startedAt": 10 })]
    );
    let completed = codex.message(&item("item/completed", "thr-1", reasoning));
    assert_eq!(doings(&completed), [Value::Null]);
}

#[test]
fn reasoning_codex_never_completes_ends_with_what_comes_after_it() {
    let reasoning = json!({ "type": "reasoning", "id": "rs-1", "summary": [], "content": [] });
    for after in [
        item(
            "item/started",
            "thr-1",
            json!({ "type": "commandExecution", "id": "c1", "command": "ls", "status": "inProgress" }),
        ),
        json!({ "method": "item/agentMessage/delta", "params": {
            "threadId": "thr-1", "itemId": "m1", "delta": "Done" } }),
        json!({ "method": "turn/completed", "params": {
            "threadId": "thr-1", "turn": { "id": "turn-1", "status": "interrupted" } } }),
    ] {
        let (mut codex, _) = opened(start());
        codex.message(&item("item/started", "thr-1", reasoning.clone()));
        assert_eq!(doings(&codex.message(&after)), [Value::Null], "{after}");
        let completed = codex.message(&item("item/completed", "thr-1", reasoning.clone()));
        assert!(doings(&completed).is_empty(), "{after}");
    }
    let (mut codex, _) = opened(start());
    codex.message(&item("item/started", "thr-1", reasoning));
    assert_eq!(doings(&codex.exited()), [Value::Null]);
}

#[test]
fn a_subagent_s_reasoning_is_not_the_session_s_own() {
    let (mut codex, _) = opened(start());
    let child = json!({ "type": "subAgentActivity", "id": "child-start", "kind": "started", "agentThreadId": "child", "agentPath": "/root/review" });
    codex.message(&item("item/started", "thr-1", child));
    let reasoning = json!({ "type": "reasoning", "id": "rs-9", "summary": [], "content": [] });
    let started = codex.message(&item("item/started", "child", reasoning.clone()));
    assert!(doings(&started).is_empty());
    codex.message(&item(
        "item/started",
        "thr-1",
        json!({ "type": "reasoning", "id": "rs-1", "summary": [], "content": [] }),
    ));
    let completed = codex.message(&item("item/completed", "child", reasoning));
    assert!(doings(&completed).is_empty());
}

#[cfg(feature = "v2")]
mod background;
