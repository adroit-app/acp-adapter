//! The adapter as an ACP client sees it, in-process, with a scripted agent
//! behind it.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_adapter_core::acp::schema::ProtocolVersion;
use acp_adapter_core::acp::v1::schema::{
    ContentBlock, ContentChunk, InitializeRequest, NewSessionRequest, PermissionOption,
    PermissionOptionKind, PromptRequest, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, SelectedPermissionOutcome, SessionId, SessionNotification,
    SessionUpdate, StopReason, ToolCallUpdate, ToolCallUpdateFields,
};
use acp_adapter_core::acp::{BoxFuture, Client};
use acp_adapter_core::ext::{QueueListRequest, QueueRemoveRequest};
use acp_adapter_core::{
    Adapter, AgentCommand, AgentEvent, AgentInfo, AgentLink, Answer, AskId, Backend, Open, Opened,
    Question,
};
use tokio::sync::mpsc;

const TIMEOUT: Duration = Duration::from_secs(10);

/// An agent that answers each prompt with its text, asks permission when the
/// prompt says "ask", and ends its turn when told to or at once.
struct Scripted {
    /// Prompts whose turn waits for `finish` before it ends.
    hold_turns: bool,
    finish: Arc<Mutex<Option<mpsc::UnboundedSender<()>>>>,
}

impl Backend for Scripted {
    fn info(&self) -> AgentInfo {
        AgentInfo {
            name: "scripted".into(),
            title: None,
            version: "0".into(),
            load_session: false,
            image: false,
            embedded_context: false,
        }
    }

    fn open(&self, open: Open) -> BoxFuture<'static, Result<Opened, acp_adapter_core::acp::Error>> {
        let (commands, mut commanded) = mpsc::unbounded_channel::<AgentCommand>();
        let (events, received) = mpsc::unbounded_channel();
        let (finish, mut finished) = mpsc::unbounded_channel::<()>();
        *self.finish.lock().unwrap() = Some(finish);
        let hold = self.hold_turns;
        let session = open.session_id.clone();
        tokio::spawn(async move {
            while let Some(command) = commanded.recv().await {
                match command {
                    AgentCommand::Prompt { id, prompt } => {
                        let _ = events.send(AgentEvent::Taken { id });
                        let text = match &prompt[0] {
                            ContentBlock::Text(text) => text.text.clone(),
                            _ => String::new(),
                        };
                        let _ = events.send(AgentEvent::Update {
                            session: session.clone(),
                            update: SessionUpdate::AgentMessageChunk(ContentChunk::new(
                                format!("echo: {text}").into(),
                            )),
                        });
                        if text == "ask" {
                            let _ = events.send(AgentEvent::Asked {
                                ask: AskId("a1".into()),
                                question: Question::Permission {
                                    session: session.clone(),
                                    tool_call: ToolCallUpdate::new(
                                        "t1",
                                        ToolCallUpdateFields::new().title("Run ls".to_string()),
                                    ),
                                    options: vec![
                                        PermissionOption::new(
                                            "allow",
                                            "Allow",
                                            PermissionOptionKind::AllowOnce,
                                        ),
                                        PermissionOption::new(
                                            "reject",
                                            "Reject",
                                            PermissionOptionKind::RejectOnce,
                                        ),
                                    ],
                                    rule: None,
                                },
                            });
                            continue;
                        }
                        if hold {
                            let _ = finished.recv().await;
                        }
                        let _ = events.send(AgentEvent::TurnEnded {
                            stop: StopReason::EndTurn,
                        });
                    }
                    AgentCommand::Answer { answer, .. } => {
                        let said = match answer {
                            Answer::Selected { option } => option,
                            _ => "cancelled".into(),
                        };
                        let _ = events.send(AgentEvent::Update {
                            session: session.clone(),
                            update: SessionUpdate::AgentMessageChunk(ContentChunk::new(
                                format!("answered: {said}").into(),
                            )),
                        });
                        let _ = events.send(AgentEvent::TurnEnded {
                            stop: StopReason::EndTurn,
                        });
                    }
                    AgentCommand::Interrupt => {}
                }
            }
        });
        Box::pin(async move {
            Ok(Opened {
                link: AgentLink {
                    commands,
                    events: received,
                },
                history: Vec::new(),
                prompts: Vec::new(),
            })
        })
    }
}

fn scripted(hold_turns: bool) -> (Scripted, Arc<Mutex<Option<mpsc::UnboundedSender<()>>>>) {
    let finish = Arc::new(Mutex::new(None));
    (
        Scripted {
            hold_turns,
            finish: finish.clone(),
        },
        finish,
    )
}

fn texts(updates: &[SessionNotification]) -> Vec<String> {
    updates
        .iter()
        .filter_map(|notification| match &notification.update {
            SessionUpdate::AgentMessageChunk(chunk) => match &chunk.content {
                ContentBlock::Text(text) => Some(text.text.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_client_prompts_and_sees_the_agent_s_words_before_the_turn_ends() {
    let (backend, _) = scripted(false);
    let updates = Arc::new(Mutex::new(Vec::new()));
    let seen = updates.clone();
    let client = Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                seen.lock().unwrap().push(notification);
                Ok(())
            },
            acp_adapter_core::acp::on_receive_notification!(),
        )
        .connect_with(Adapter::new(backend), async |cx| {
            let init = cx
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            assert_eq!(init.protocol_version, ProtocolVersion::V1);
            let session = cx
                .send_request(NewSessionRequest::new("/tmp"))
                .block_task()
                .await?;
            let response = cx
                .send_request(PromptRequest::new(
                    session.session_id.clone(),
                    vec!["hello".into()],
                ))
                .block_task()
                .await?;
            assert_eq!(response.stop_reason, StopReason::EndTurn);
            Ok(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    assert_eq!(texts(&updates.lock().unwrap()), ["echo: hello"]);
}

#[tokio::test]
async fn a_permission_the_agent_asks_reaches_the_client_and_its_answer_the_agent() {
    let (backend, _) = scripted(false);
    let updates = Arc::new(Mutex::new(Vec::new()));
    let seen = updates.clone();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let asked_seen = asked.clone();
    let client = Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                seen.lock().unwrap().push(notification);
                Ok(())
            },
            acp_adapter_core::acp::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: RequestPermissionRequest, responder, _cx| {
                asked_seen
                    .lock()
                    .unwrap()
                    .push(request.tool_call.tool_call_id.0.to_string());
                responder.respond(RequestPermissionResponse::new(
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new("allow")),
                ))
            },
            acp_adapter_core::acp::on_receive_request!(),
        )
        .connect_with(Adapter::new(backend), async |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = cx
                .send_request(NewSessionRequest::new("/tmp"))
                .block_task()
                .await?;
            let response = cx
                .send_request(PromptRequest::new(session.session_id, vec!["ask".into()]))
                .block_task()
                .await?;
            assert_eq!(response.stop_reason, StopReason::EndTurn);
            Ok(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    assert_eq!(*asked.lock().unwrap(), ["t1"]);
    assert_eq!(
        texts(&updates.lock().unwrap()),
        ["echo: ask", "answered: allow"]
    );
}

#[tokio::test]
async fn a_prompt_sent_during_a_turn_is_listed_held_and_can_be_withdrawn() {
    let (backend, finish) = scripted(true);
    let client = Client.v1().connect_with(Adapter::new(backend), async |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let session = cx
            .send_request(NewSessionRequest::new("/tmp"))
            .block_task()
            .await?;
        let id: SessionId = session.session_id;
        let first = cx.send_request(PromptRequest::new(id.clone(), vec!["first".into()]));
        let second = cx.send_request(PromptRequest::new(id.clone(), vec!["second".into()]));
        let listed = loop {
            let listed = cx
                .send_request(QueueListRequest {
                    session_id: id.clone(),
                })
                .block_task()
                .await?;
            if !listed.prompts.is_empty() {
                break listed;
            }
            tokio::task::yield_now().await;
        };
        assert_eq!(listed.prompts.len(), 1);
        let removed = cx
            .send_request(QueueRemoveRequest {
                session_id: id.clone(),
                prompt_id: listed.prompts[0].prompt_id.clone(),
            })
            .block_task()
            .await?;
        assert!(removed.removed);
        assert_eq!(
            second.block_task().await?.stop_reason,
            StopReason::Cancelled
        );
        let finish = finish.lock().unwrap().clone().expect("opened");
        let _ = finish.send(());
        assert_eq!(first.block_task().await?.stop_reason, StopReason::EndTurn);
        Ok(())
    });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
}

#[tokio::test]
async fn a_prompt_for_a_session_never_opened_is_an_error() {
    let (backend, _) = scripted(false);
    let client = Client.v1().connect_with(Adapter::new(backend), async |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let failed = cx
            .send_request(PromptRequest::new("nope", vec!["hi".into()]))
            .block_task()
            .await;
        assert!(failed.is_err());
        Ok(())
    });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
}
