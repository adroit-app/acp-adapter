//! Generated question forms must survive the SDK, not only JSON assertions.
use acp_adapter::acp::v1::schema::{CreateElicitationRequest, SessionId};
use acp_adapter::adapter::ChoiceQuestion;
use acp_adapter::adapter::server::choice_elicitation;

#[test]
fn a_free_text_question_is_a_valid_acp_form_in_each_protocol_version() {
    let form = choice_elicitation(
        &SessionId::new("s"),
        "q1",
        &[ChoiceQuestion {
            question: "Which folder?".into(),
            header: None,
            options: vec![],
            multiple: false,
        }],
    );
    assert_eq!(
        form["requestedSchema"]["properties"]["q0"]["type"],
        "string"
    );
    assert!(
        form["requestedSchema"]["properties"]["q0"]
            .get("oneOf")
            .is_none()
    );
    serde_json::from_value::<CreateElicitationRequest>(form.clone()).unwrap();
    #[cfg(feature = "v2")]
    serde_json::from_value::<acp_adapter::acp::v2::schema::CreateElicitationRequest>(form).unwrap();
}

use acp_adapter::acp::{BoxFuture, Client};
use acp_adapter::adapter::{
    Adapter, AgentCommand, AgentEvent, AgentInfo, AgentLink, AskId, Backend, Open, Opened,
};
use serde_json::json;
use std::sync::Arc;
use tokio::sync::{Notify, mpsc};

struct Questions {
    answered: mpsc::UnboundedSender<String>,
}

impl Backend for Questions {
    fn info(&self) -> AgentInfo {
        AgentInfo {
            name: "questions".into(),
            title: None,
            version: "0".into(),
            load_session: false,
            image: false,
            embedded_context: false,
            auth_methods: vec![],
            logout: false,
            list_sessions: false,
            set_title: false,
            fork_session: false,
            mcp_servers: false,
        }
    }
    fn open(&self, open: Open) -> BoxFuture<'static, Result<Opened, acp_adapter::acp::Error>> {
        let (commands, mut commanded) = mpsc::unbounded_channel();
        let (events, received) = mpsc::unbounded_channel();
        let answered = self.answered.clone();
        tokio::spawn(async move {
            while let Some(command) = commanded.recv().await {
                if let AgentCommand::Prompt { id, prompt, .. } = command {
                    let text = match &prompt[0] {
                        acp_adapter::acp::v1::schema::ContentBlock::Text(t) => t.text.clone(),
                        _ => unreachable!(),
                    };
                    events.send(AgentEvent::Taken { id }).unwrap();
                    if text == "ask" {
                        // Use the same native conversion as a Codex async message.
                        let question = acp_adapter::codex::asks::async_question(&json!({ "id": "q1", "delivery": "async", "questions": [{ "title": "Where?", "options": ["staging", "production"] }] }), open.session_id.clone()).unwrap();
                        events
                            .send(AgentEvent::Asked {
                                ask: AskId("q1".into()),
                                question,
                            })
                            .unwrap();
                    } else {
                        answered.send(text).unwrap();
                    }
                    events
                        .send(AgentEvent::TurnEnded {
                            stop: acp_adapter::acp::v1::schema::StopReason::EndTurn,
                        })
                        .unwrap();
                }
            }
        });
        Box::pin(async move {
            Ok(Opened {
                link: AgentLink {
                    commands,
                    events: received,
                },
                history: vec![],
                prompts: vec![],
                session_id: None,
                config_options: vec![],
            })
        })
    }
}

macro_rules! async_form_round_trip {
    ($name:ident, $protocol:ident, $version:literal) => {
        #[tokio::test]
        async fn $name() {
            use acp_adapter::acp::$protocol::schema as wire;
            let release = Arc::new(Notify::new());
            let allow_answer = release.clone();
            let (sent, mut received) = mpsc::unbounded_channel();
            let backend = Questions { answered: sent };
            let client = Client.$protocol().on_receive_request(
                async move |request: wire::CreateElicitationRequest, responder, cx| {
                    assert_eq!(request.message, "Where?");
                    let release = allow_answer.clone();
                    cx.spawn(async move {
                        release.notified().await;
                        responder.respond(serde_json::from_value(json!({ "action": "accept", "content": { "q0": "staging" } })).unwrap())
                    })
                }, acp_adapter::acp::on_receive_request!(),
            ).connect_with(Adapter::new(backend), async move |cx| {
                let init: wire::InitializeRequest = serde_json::from_value(json!({ "protocolVersion": $version,
                    "info": { "name": "test", "version": "0" }, "capabilities": { "elicitation": { "form": {} } },
                    "clientCapabilities": { "elicitation": { "form": {} } }
                })).unwrap();
                cx.send_request(init).block_task().await?;
                let new: wire::NewSessionRequest = serde_json::from_value(json!({ "cwd": "/tmp", "mcpServers": [] })).unwrap();
                let session = cx.send_request(new).block_task().await?;
                let prompt: wire::PromptRequest = serde_json::from_value(json!({ "sessionId": session.session_id, "prompt": [{ "type": "text", "text": "ask" }] })).unwrap();
                cx.send_request(prompt).block_task().await?;
                release.notify_one();
                assert_eq!(received.recv().await.as_deref(), Some("Where? → staging"));
                Ok(())
            });
            tokio::time::timeout(std::time::Duration::from_secs(10), client).await.expect("form round trip timed out").unwrap();
        }
    };
}
async_form_round_trip!(
    a_v1_client_answers_an_async_form_after_the_prompt_finishes,
    v1,
    1
);
#[cfg(feature = "v2")]
async_form_round_trip!(
    a_v2_client_answers_an_async_form_and_the_answer_runs_as_a_prompt,
    v2,
    2
);
