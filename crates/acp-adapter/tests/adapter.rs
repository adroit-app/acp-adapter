//! The adapter as an ACP client sees it, in-process, with a scripted agent
//! behind it.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_adapter::acp::schema::ProtocolVersion;
use acp_adapter::acp::v1::schema::{
    AuthCapabilities, AuthMethod, AuthMethodTerminal, CancelNotification, ClientCapabilities,
    ClientSessionCapabilities, CompactionCapabilities, CompactionStatus, CompactionUpdate,
    ContentBlock, ContentChunk, InitializeRequest, LogoutRequest, NewSessionRequest,
    PermissionOption, PermissionOptionKind, PromptRequest, RequestPermissionOutcome,
    RequestPermissionRequest, RequestPermissionResponse, SelectedPermissionOutcome,
    SessionConfigOption, SessionConfigSelectOption, SessionId, SessionNotification, SessionUpdate,
    SetSessionConfigOptionRequest, StopReason, ToolCallUpdate, ToolCallUpdateFields,
};
use acp_adapter::acp::{BoxFuture, Client};
use acp_adapter::adapter::ext::{
    ActivityNotification, QueueDeliverRequest, QueueListRequest, QueueRemoveRequest,
    UsageLimitsChangedNotification,
};
use acp_adapter::adapter::{
    Adapter, AgentCommand, AgentEvent, AgentInfo, AgentLink, Answer, AskId, Backend, Delivering,
    Delivery, Doing, Open, Opened, PromptId, Question, Redelivery,
};
use acp_adapter::usage::{AccountUsage, Severity, UsageLimit, Window};
use tokio::sync::mpsc;

const TIMEOUT: Duration = Duration::from_secs(10);

/// An agent that answers each prompt with its text, asks permission when the
/// prompt says "ask", and ends its turn when told to or at once.
struct Scripted {
    /// Prompts whose turn waits for `finish` before it ends.
    hold_turns: bool,
    finish: Arc<Mutex<Option<mpsc::UnboundedSender<()>>>>,
    logged_out: Arc<Mutex<bool>>,
    /// The id the agent gives every session it opens, when it names them
    /// itself.
    names: Option<&'static str>,
    /// The folder a session opened in never finishes opening.
    stall: Option<&'static str>,
    /// How many stalled openings are still alive, so a test sees them dropped.
    stalled: Arc<std::sync::atomic::AtomicUsize>,
    /// The folder whose `open` call itself blocks until told.
    block: Option<(&'static str, Arc<Mutex<std::sync::mpsc::Receiver<()>>>)>,
    /// The folder whose `open` call itself waits until its opening is given
    /// up.
    hang: Option<&'static str>,
    /// How many `open` calls are waiting so, so a test sees them return.
    hung: Arc<std::sync::atomic::AtomicUsize>,
    /// The folder whose opening finishes only when told.
    gate: Option<(&'static str, Arc<tokio::sync::Notify>)>,
    /// What the agent does with a prompt sent during a turn.
    delivering: Delivering,
    /// Whether the agent takes a prompt's context.
    context: bool,
    /// The prompts the agent gave back, so a test sees them recalled.
    given_back: Arc<Mutex<Vec<PromptId>>>,
    /// Whether each session opened was to suggest prompts, in order.
    suggesting: Arc<Mutex<Vec<bool>>>,
}

/// Counts a stalled opening while it lives.
struct Stalled(Arc<std::sync::atomic::AtomicUsize>);

impl Stalled {
    fn new(count: Arc<std::sync::atomic::AtomicUsize>) -> Self {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(count)
    }
}

impl Drop for Stalled {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Backend for Scripted {
    fn delivering(&self) -> Delivering {
        self.delivering
    }

    fn takes_context(&self) -> bool {
        self.context
    }

    fn info(&self) -> AgentInfo {
        AgentInfo {
            name: "scripted".into(),
            title: None,
            version: "0".into(),
            load_session: false,
            image: false,
            embedded_context: false,
            auth_methods: vec![AuthMethod::Terminal(
                AuthMethodTerminal::new("login", "Log in").args(vec!["--login".to_string()]),
            )],
            logout: true,
            list_sessions: true,
            set_title: false,
            fork_session: false,
            mcp_servers: true,
        }
    }

    fn logout(&self) -> BoxFuture<'static, Result<(), acp_adapter::acp::Error>> {
        *self.logged_out.lock().unwrap() = true;
        Box::pin(async { Ok(()) })
    }

    fn list_sessions(
        &self,
        query: acp_adapter::adapter::ListQuery,
    ) -> BoxFuture<'static, Result<acp_adapter::adapter::SessionPage, acp_adapter::acp::Error>>
    {
        // One session the agent has a history of, in `/work`, on one page.
        let sessions = if query
            .cwd
            .as_deref()
            .is_none_or(|cwd| cwd == std::path::Path::new("/work"))
        {
            vec![acp_adapter::acp::v1::schema::SessionInfo::new(
                "listed", "/work",
            )]
        } else {
            Vec::new()
        };
        Box::pin(async move {
            Ok(acp_adapter::adapter::SessionPage {
                sessions,
                next_cursor: None,
            })
        })
    }

    fn open(&self, open: Open) -> BoxFuture<'static, Result<Opened, acp_adapter::acp::Error>> {
        self.suggesting
            .lock()
            .unwrap()
            .push(open.prompt_suggestions);
        if let Some((cwd, release)) = &self.block
            && open.cwd == std::path::Path::new(cwd)
        {
            let _ = release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(15));
        }
        if self
            .hang
            .is_some_and(|hang| open.cwd == std::path::Path::new(hang))
        {
            let _waiting = Stalled::new(self.hung.clone());
            open.given_up.wait_timeout(Duration::from_secs(15));
            return Box::pin(std::future::pending());
        }
        if self
            .stall
            .is_some_and(|stall| open.cwd == std::path::Path::new(stall))
        {
            let alive = Stalled::new(self.stalled.clone());
            return Box::pin(async move {
                let _alive = alive;
                std::future::pending().await
            });
        }
        let gate = self
            .gate
            .as_ref()
            .filter(|(cwd, _)| open.cwd == std::path::Path::new(cwd))
            .map(|(_, gate)| gate.clone());
        let (commands, mut commanded) = mpsc::unbounded_channel::<AgentCommand>();
        let (events, received) = mpsc::unbounded_channel();
        let (finish, mut finished) = mpsc::unbounded_channel::<()>();
        *self.finish.lock().unwrap() = Some(finish);
        let hold = self.hold_turns;
        let named = self.names.map(SessionId::new);
        let given_back = self.given_back.clone();
        let session = named.clone().unwrap_or_else(|| open.session_id.clone());
        tokio::spawn(async move {
            let mut handed: Vec<PromptId> = Vec::new();
            while let Some(command) = commanded.recv().await {
                match command {
                    AgentCommand::Prompt {
                        id,
                        prompt,
                        context,
                    } => {
                        let _ = events.send(AgentEvent::Taken { id });
                        let text = match &prompt[0] {
                            ContentBlock::Text(text) => text.text.clone(),
                            _ => String::new(),
                        };
                        let echo = if context.is_empty() {
                            format!("echo: {text}")
                        } else {
                            format!("echo: {text} with {}", context.join(", "))
                        };
                        let _ = events.send(AgentEvent::Update {
                            session: session.clone(),
                            update: SessionUpdate::AgentMessageChunk(ContentChunk::new(
                                echo.into(),
                            )),
                        });
                        if text == "compact" {
                            let _ = events.send(AgentEvent::Update {
                                session: session.clone(),
                                update: SessionUpdate::CompactionUpdate(CompactionUpdate::new(
                                    "c1",
                                    CompactionStatus::Completed,
                                )),
                            });
                        }
                        if text == "think" {
                            let _ = events.send(AgentEvent::Doing(Some(Doing::Thinking {
                                started_at: 5,
                                tokens: None,
                            })));
                        }
                        if text == "usage" {
                            let _ = events.send(AgentEvent::UsageLimits(five_hours_used(42.0)));
                        }
                        if text == "signed out" {
                            let _ = events.send(AgentEvent::SignInRequired {
                                error: "Not logged in".into(),
                            });
                            continue;
                        }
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
                            loop {
                                tokio::select! {
                                    _ = finished.recv() => break,
                                    Some(command) = commanded.recv() => match command {
                                        AgentCommand::Deliver { id, .. } => handed.push(id),
                                        AgentCommand::Withdraw { ids } => {
                                            give_back(&events, &mut handed, ids, &given_back);
                                        }
                                        _ => {}
                                    },
                                }
                            }
                        }
                        let _ = events.send(AgentEvent::TurnEnded {
                            stop: StopReason::EndTurn,
                        });
                        #[cfg(feature = "prompt-suggestions")]
                        if text == "suggest" {
                            let _ = events.send(AgentEvent::Suggested {
                                prompt: vec![ContentBlock::from("what next".to_string())],
                            });
                        }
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
                    AgentCommand::ReadContext { .. } | AgentCommand::Mcp { .. } => {}
                    AgentCommand::Deliver { id, .. } => handed.push(id),
                    AgentCommand::Withdraw { ids } => {
                        give_back(&events, &mut handed, ids, &given_back)
                    }
                    AgentCommand::Interrupt => {}
                    AgentCommand::SetConfigOption { change, value, .. } => {
                        let level = value.as_value_id().map(|id| id.0.to_string());
                        let _ = events.send(AgentEvent::ConfigOptions {
                            options: thinking(&level.unwrap_or_default()),
                            change: Some(change),
                        });
                    }
                }
            }
        });
        Box::pin(async move {
            if let Some(gate) = gate {
                gate.notified().await;
            }
            Ok(Opened {
                link: AgentLink {
                    commands,
                    events: received,
                },
                history: Vec::new(),
                prompts: Vec::new(),
                session_id: named,
                config_options: thinking("low"),
            })
        })
    }
}

/// Gives back each of `ids` the agent was delivered and still has.
fn give_back(
    events: &mpsc::UnboundedSender<AgentEvent>,
    handed: &mut Vec<PromptId>,
    ids: Vec<PromptId>,
    given_back: &Mutex<Vec<PromptId>>,
) {
    for id in ids {
        let recalled = handed.contains(&id);
        if recalled {
            given_back.lock().unwrap().push(id.clone());
        }
        handed.retain(|handed| *handed != id);
        let _ = events.send(AgentEvent::Recalled { id, recalled });
    }
}

/// The one config option the scripted agent offers: how hard it thinks.
fn thinking(current: &str) -> Vec<SessionConfigOption> {
    vec![SessionConfigOption::select(
        "thought_level",
        "Thinking",
        current.to_string(),
        vec![
            SessionConfigSelectOption::new("low", "Low"),
            SessionConfigSelectOption::new("high", "High"),
        ],
    )]
}

fn scripted(hold_turns: bool) -> (Scripted, Arc<Mutex<Option<mpsc::UnboundedSender<()>>>>) {
    let finish = Arc::new(Mutex::new(None));
    (
        Scripted {
            hold_turns,
            finish: finish.clone(),
            logged_out: Arc::new(Mutex::new(false)),
            names: None,
            stall: None,
            stalled: Arc::default(),
            block: None,
            hang: None,
            hung: Arc::default(),
            gate: None,
            delivering: Delivering::HOLD,
            given_back: Arc::default(),
            suggesting: Arc::default(),
            context: false,
        },
        finish,
    )
}

/// The usage limits the scripted agent reports: one five-hour window,
/// `percent` used.
fn five_hours_used(percent: f64) -> AccountUsage {
    AccountUsage {
        agent: "scripted".into(),
        account: Some("/home/me/.scripted".into()),
        limits: vec![UsageLimit {
            label: "5h".into(),
            window: Window::Rolling { minutes: 300 },
            percent,
            amount: None,
            resets_at: Some(1_796_000_000_000),
            severity: Severity::Normal,
        }],
    }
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
            acp_adapter::acp::on_receive_notification!(),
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
async fn a_session_the_agent_names_itself_is_known_to_the_client_by_that_name() {
    let (mut backend, _) = scripted(false);
    backend.names = Some("agent-named");
    let updates = Arc::new(Mutex::new(Vec::new()));
    let seen = updates.clone();
    let client = Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                seen.lock().unwrap().push(notification);
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .connect_with(Adapter::new(backend), async |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = cx
                .send_request(NewSessionRequest::new("/tmp"))
                .block_task()
                .await?;
            assert_eq!(session.session_id.0.as_ref(), "agent-named");
            let response = cx
                .send_request(PromptRequest::new(session.session_id, vec!["hi".into()]))
                .block_task()
                .await?;
            assert_eq!(response.stop_reason, StopReason::EndTurn);
            Ok(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    let updates = updates.lock().unwrap();
    assert_eq!(texts(&updates), ["echo: hi"]);
    assert!(
        updates
            .iter()
            .all(|update| update.session_id.0.as_ref() == "agent-named")
    );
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
            acp_adapter::acp::on_receive_notification!(),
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
            acp_adapter::acp::on_receive_request!(),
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
async fn a_permission_open_when_the_turn_is_cancelled_is_withdrawn_from_the_client() {
    let (backend, _) = scripted(false);
    // The id of the permission request as it arrived, then as it was
    // withdrawn.
    let (asked, mut arrived) = mpsc::unbounded_channel::<String>();
    let (withdrawn, mut cancelled) = mpsc::unbounded_channel::<String>();
    let client = Client
        .v1()
        .on_receive_request(
            async move |_request: RequestPermissionRequest, responder, _cx| {
                let id = responder.id().to_string();
                let cancellation = responder.cancellation();
                let withdrawn = withdrawn.clone();
                let seen = id.clone();
                tokio::spawn(async move {
                    cancellation.cancelled().await;
                    let _ = withdrawn.send(seen);
                    // ACP answers a withdrawn permission request cancelled.
                    let _ = responder.respond(RequestPermissionResponse::new(
                        RequestPermissionOutcome::Cancelled,
                    ));
                });
                let _ = asked.send(id);
                Ok(())
            },
            acp_adapter::acp::on_receive_request!(),
        )
        .connect_with(Adapter::new(backend), async move |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = cx
                .send_request(NewSessionRequest::new("/tmp"))
                .block_task()
                .await?;
            let turn = cx.send_request(PromptRequest::new(
                session.session_id.clone(),
                vec!["ask".into()],
            ));
            let id = arrived.recv().await.expect("the permission was asked");
            cx.send_notification(CancelNotification::new(session.session_id))?;
            assert_eq!(turn.block_task().await?.stop_reason, StopReason::Cancelled);
            assert_eq!(cancelled.recv().await, Some(id));
            Ok(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
}

#[tokio::test]
async fn the_usage_limits_the_agent_reports_reach_the_client_beside_the_conversation() {
    let (backend, _) = scripted(false);
    let updates = Arc::new(Mutex::new(Vec::new()));
    let seen = updates.clone();
    let limits = Arc::new(Mutex::new(Vec::new()));
    let limits_seen = limits.clone();
    let client = Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                seen.lock().unwrap().push(notification);
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .on_receive_notification(
            async move |notification: UsageLimitsChangedNotification, _cx| {
                limits_seen.lock().unwrap().push(notification);
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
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
                .send_request(PromptRequest::new(
                    session.session_id.clone(),
                    vec!["usage".into()],
                ))
                .block_task()
                .await?;
            assert_eq!(response.stop_reason, StopReason::EndTurn);
            assert_eq!(
                *limits.lock().unwrap(),
                [UsageLimitsChangedNotification {
                    session_id: session.session_id,
                    usage: five_hours_used(42.0),
                }]
            );
            Ok(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    assert_eq!(texts(&updates.lock().unwrap()), ["echo: usage"]);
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
async fn initialize_tells_the_deliveries_the_agent_honours() {
    let (mut backend, _) = scripted(false);
    backend.delivering = Delivering {
        now: Delivery::Next,
        next: Delivery::Next,
        recall: false,
    };
    let client = Client.v1().connect_with(Adapter::new(backend), async |cx| {
        let initialized = cx
            .send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let meta = initialized.meta.expect("acp-adapter's meta");
        assert_eq!(
            meta["acpAdapter"]["delivery"],
            serde_json::json!({ "now": "next", "next": "next", "recall": false })
        );
        Ok(())
    });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
}

#[tokio::test]
async fn initialize_tells_whether_the_agent_takes_a_prompt_s_context() {
    for context in [true, false] {
        let (mut backend, _) = scripted(false);
        backend.context = context;
        let client = Client.v1().connect_with(Adapter::new(backend), async |cx| {
            let initialized = cx
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let meta = initialized.meta.expect("acp-adapter's meta");
            assert_eq!(
                meta["acpAdapter"].get("context"),
                context.then_some(&serde_json::json!(1)),
            );
            Ok(())
        });
        tokio::time::timeout(TIMEOUT, client)
            .await
            .expect("timed out")
            .expect("the connection failed");
    }
}

#[tokio::test]
async fn a_prompt_s_context_reaches_the_agent_and_is_not_told_as_the_user_s_message() {
    let (mut backend, _) = scripted(false);
    backend.context = true;
    let updates = Arc::new(Mutex::new(Vec::new()));
    let seen = updates.clone();
    let client = Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                seen.lock().unwrap().push(notification);
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .connect_with(Adapter::new(backend), async |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = cx
                .send_request(NewSessionRequest::new("/tmp"))
                .block_task()
                .await?;
            let meta: acp_adapter::acp::v1::schema::Meta = serde_json::from_value(
                serde_json::json!({ "acpAdapter": { "context": ["Plan first.", ""] } }),
            )
            .unwrap();
            cx.send_request(
                PromptRequest::new(session.session_id, vec!["hello".into()]).meta(meta),
            )
            .block_task()
            .await?;
            Ok(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    let updates = updates.lock().unwrap();
    assert_eq!(texts(&updates), ["echo: hello with Plan first."]);
    assert!(
        !updates
            .iter()
            .any(|notification| matches!(notification.update, SessionUpdate::UserMessageChunk(_)))
    );
}

#[tokio::test]
async fn a_prompt_whose_context_is_not_a_list_of_text_is_rejected_as_invalid() {
    let (mut backend, _) = scripted(false);
    backend.context = true;
    let client = Client.v1().connect_with(Adapter::new(backend), async |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let session = cx
            .send_request(NewSessionRequest::new("/tmp"))
            .block_task()
            .await?;
        let meta: acp_adapter::acp::v1::schema::Meta = serde_json::from_value(
            serde_json::json!({ "acpAdapter": { "context": "a reminder" } }),
        )
        .unwrap();
        let error = cx
            .send_request(PromptRequest::new(session.session_id, vec!["hi".into()]).meta(meta))
            .block_task()
            .await
            .expect_err("a context that is not a list");
        assert_eq!(error.code, acp_adapter::acp::Error::invalid_params().code);
        Ok(())
    });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
}

#[tokio::test]
async fn a_prompt_delivered_next_is_taken_back_from_the_agent_when_asked_to_wait() {
    let (mut backend, finish) = scripted(true);
    backend.delivering = Delivering {
        now: Delivery::Now,
        next: Delivery::Next,
        recall: true,
    };
    let given_back = backend.given_back.clone();
    let (echoed, mut echoes) = mpsc::unbounded_channel::<()>();
    let client = Client
        .v1()
        .on_receive_notification(
            async move |_notification: SessionNotification, _cx| {
                let _ = echoed.send(());
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .connect_with(Adapter::new(backend), async |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = cx
                .send_request(NewSessionRequest::new("/tmp"))
                .block_task()
                .await?;
            let id: SessionId = session.session_id;
            let first = cx.send_request(PromptRequest::new(id.clone(), vec!["first".into()]));
            echoes
                .recv()
                .await
                .expect("the agent took the first prompt");
            let meta: acp_adapter::acp::v1::schema::Meta =
                serde_json::from_value(serde_json::json!({ "acpAdapter": { "delivery": "next" } }))
                    .unwrap();
            let second =
                cx.send_request(PromptRequest::new(id.clone(), vec!["second".into()]).meta(meta));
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
            assert_eq!(listed.prompts[0].delivery, Delivery::Next);
            let prompt_id = listed.prompts[0].prompt_id.clone();
            let redelivered = cx
                .send_request(QueueDeliverRequest {
                    session_id: id.clone(),
                    prompt_id: prompt_id.clone(),
                    delivery: Delivery::Later,
                })
                .block_task()
                .await?;
            assert_eq!(redelivered.status, Redelivery::Changed);
            assert_eq!(*given_back.lock().unwrap(), [PromptId(prompt_id)]);
            let listed = cx
                .send_request(QueueListRequest {
                    session_id: id.clone(),
                })
                .block_task()
                .await?;
            assert_eq!(listed.prompts[0].delivery, Delivery::Later);
            let finish = finish.lock().unwrap().clone().expect("opened");
            let _ = finish.send(());
            let _ = finish.send(());
            assert_eq!(first.block_task().await?.stop_reason, StopReason::EndTurn);
            assert_eq!(second.block_task().await?.stop_reason, StopReason::EndTurn);
            Ok(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
}

#[tokio::test]
async fn a_session_still_opening_holds_up_no_other_session() {
    let (mut backend, _) = scripted(false);
    backend.stall = Some("/stall");
    let client = Client.v1().connect_with(Adapter::new(backend), async |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let open = cx
            .send_request(NewSessionRequest::new("/tmp"))
            .block_task()
            .await?;
        let _opening = cx.send_request(NewSessionRequest::new("/stall"));
        let listed = cx
            .send_request(QueueListRequest {
                session_id: open.session_id.clone(),
            })
            .block_task()
            .await?;
        assert!(listed.prompts.is_empty());
        let response = cx
            .send_request(PromptRequest::new(open.session_id, vec!["hello".into()]))
            .block_task()
            .await?;
        assert_eq!(response.stop_reason, StopReason::EndTurn);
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

#[tokio::test]
async fn a_client_that_runs_terminal_logins_is_offered_the_agent_s_login_and_logout() {
    let (backend, _) = scripted(false);
    let client = Client.v1().connect_with(Adapter::new(backend), async |cx| {
        let init = cx
            .send_request(
                InitializeRequest::new(ProtocolVersion::V1).client_capabilities(
                    ClientCapabilities::new().auth(AuthCapabilities::new().terminal(true)),
                ),
            )
            .block_task()
            .await?;
        assert!(
            matches!(&init.auth_methods[..], [AuthMethod::Terminal(method)]
            if method.id.0.as_ref() == "login" && method.args == ["--login"])
        );
        assert!(init.agent_capabilities.auth.logout.is_some());
        cx.send_request(LogoutRequest::new()).block_task().await?;
        Ok(())
    });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
}

#[tokio::test]
async fn compactions_reach_only_a_client_that_advertises_them() {
    for advertised in [false, true] {
        let (backend, _) = scripted(false);
        let updates = Arc::new(Mutex::new(Vec::new()));
        let seen = updates.clone();
        let mut capabilities = ClientCapabilities::new();
        if advertised {
            capabilities = capabilities.session(
                ClientSessionCapabilities::new().compaction(CompactionCapabilities::new()),
            );
        }
        let client = Client
            .v1()
            .on_receive_notification(
                async move |notification: SessionNotification, _cx| {
                    seen.lock().unwrap().push(notification);
                    Ok(())
                },
                acp_adapter::acp::on_receive_notification!(),
            )
            .connect_with(Adapter::new(backend), async move |cx| {
                cx.send_request(
                    InitializeRequest::new(ProtocolVersion::V1).client_capabilities(capabilities),
                )
                .block_task()
                .await?;
                let session = cx
                    .send_request(NewSessionRequest::new("/tmp"))
                    .block_task()
                    .await?;
                cx.send_request(PromptRequest::new(
                    session.session_id,
                    vec!["compact".into()],
                ))
                .block_task()
                .await?;
                Ok(())
            });
        tokio::time::timeout(TIMEOUT, client)
            .await
            .expect("timed out")
            .expect("the connection failed");
        let compactions = updates
            .lock()
            .unwrap()
            .iter()
            .filter(|notification| {
                matches!(notification.update, SessionUpdate::CompactionUpdate(_))
            })
            .count();
        assert_eq!(
            compactions,
            usize::from(advertised),
            "advertised: {advertised}"
        );
    }
}

#[tokio::test]
async fn a_client_that_cannot_run_a_terminal_login_is_offered_none() {
    let (backend, _) = scripted(false);
    let client = Client.v1().connect_with(Adapter::new(backend), async |cx| {
        let init = cx
            .send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        assert!(init.auth_methods.is_empty());
        Ok(())
    });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
}

#[tokio::test]
async fn a_turn_that_needs_a_sign_in_fails_with_auth_required() {
    let (backend, _) = scripted(false);
    let client = Client.v1().connect_with(Adapter::new(backend), async |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let session = cx
            .send_request(NewSessionRequest::new("/tmp"))
            .block_task()
            .await?;
        let failed = cx
            .send_request(PromptRequest::new(
                session.session_id,
                vec!["signed out".into()],
            ))
            .block_task()
            .await;
        let error = failed.expect_err("the turn needed a sign-in");
        assert_eq!(error.code, acp_adapter::acp::Error::auth_required().code);
        Ok(())
    });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
}

#[tokio::test]
async fn a_v1_client_lists_the_sessions_the_agent_has_a_history_of() {
    use acp_adapter::acp::v1::schema::ListSessionsRequest;
    let (backend, _) = scripted(false);
    let client = Client.v1().connect_with(Adapter::new(backend), async |cx| {
        let init = cx
            .send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        assert!(init.agent_capabilities.session_capabilities.list.is_some());
        let listed = cx
            .send_request(ListSessionsRequest::new().cwd(std::path::PathBuf::from("/work")))
            .block_task()
            .await?;
        assert_eq!(listed.sessions.len(), 1);
        assert_eq!(listed.sessions[0].session_id.0.as_ref(), "listed");
        let elsewhere = cx
            .send_request(ListSessionsRequest::new().cwd(std::path::PathBuf::from("/other")))
            .block_task()
            .await?;
        assert!(elsewhere.sessions.is_empty());
        Ok(())
    });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
}

#[tokio::test]
async fn a_backend_slow_to_start_opening_holds_up_no_other_session() {
    let (mut backend, _) = scripted(false);
    let (release, released) = std::sync::mpsc::channel();
    backend.block = Some(("/slow", Arc::new(Mutex::new(released))));
    let client = Client
        .v1()
        .connect_with(Adapter::new(backend), async move |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let open = cx
                .send_request(NewSessionRequest::new("/tmp"))
                .block_task()
                .await?;
            let _opening = cx.send_request(NewSessionRequest::new("/slow"));
            cx.send_request(PromptRequest::new(open.session_id, vec!["hello".into()]))
                .block_task()
                .await?;
            let _ = release.send(());
            Ok(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
}

#[tokio::test]
async fn a_session_still_opening_ends_with_its_connection() {
    let (mut backend, _) = scripted(false);
    backend.stall = Some("/stall");
    let stalled = backend.stalled.clone();
    let held = stalled.clone();
    let client = Client
        .v1()
        .connect_with(Adapter::new(backend), async move |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let _opening = cx.send_request(NewSessionRequest::new("/stall"));
            while held.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    tokio::time::timeout(Duration::from_secs(2), async {
        while stalled.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("an opening outlived its connection");
}

#[test]
fn an_open_call_still_waiting_lets_the_runtime_end_with_its_connection() {
    let (mut backend, _) = scripted(false);
    backend.hang = Some("/hang");
    let hung = backend.hung.clone();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async move {
        let client = Client
            .v1()
            .connect_with(Adapter::new(backend), async move |cx| {
                cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                let _opening = cx.send_request(NewSessionRequest::new("/hang"));
                while hung.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Ok(())
            });
        tokio::time::timeout(TIMEOUT, client)
            .await
            .expect("timed out")
            .expect("the connection failed");
    });
    let (ended, ending) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        drop(runtime);
        let _ = ended.send(());
    });
    ending
        .recv_timeout(Duration::from_secs(2))
        .expect("the runtime waited on an open call after its connection ended");
}

#[tokio::test]
async fn a_client_sets_a_config_option_the_agent_offers_and_is_told_every_option() {
    let (backend, _) = scripted(false);
    let client = Client.v1().connect_with(Adapter::new(backend), async |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let session = cx
            .send_request(NewSessionRequest::new("/tmp"))
            .block_task()
            .await?;
        assert_eq!(session.config_options, Some(thinking("low")));
        let set = cx
            .send_request(SetSessionConfigOptionRequest::new(
                session.session_id.clone(),
                "thought_level",
                "high",
            ))
            .block_task()
            .await?;
        assert_eq!(set.config_options, thinking("high"));
        let refused = cx
            .send_request(SetSessionConfigOptionRequest::new(
                session.session_id,
                "thought_level",
                "max",
            ))
            .block_task()
            .await;
        assert!(refused.is_err(), "a value the option does not list");
        Ok(())
    });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
}

/// The suggestion lists among `updates`, each by its prompts' text.
#[cfg(feature = "prompt-suggestions")]
fn suggestion_lists(updates: &[SessionNotification]) -> Vec<Vec<String>> {
    updates
        .iter()
        .filter_map(|notification| match &notification.update {
            SessionUpdate::PromptSuggestionsUpdate(update) => Some(
                update
                    .suggestions
                    .iter()
                    .map(|suggestion| match &suggestion.prompt[..] {
                        [ContentBlock::Text(text)] => text.text.clone(),
                        other => panic!("one text block: {other:?}"),
                    })
                    .collect(),
            ),
            _ => None,
        })
        .collect()
}

#[cfg(feature = "prompt-suggestions")]
#[tokio::test]
async fn a_client_that_offers_prompt_suggestions_is_offered_one_until_its_next_prompt() {
    use acp_adapter::acp::v1::schema::PromptSuggestionsCapabilities;
    for offered in [false, true] {
        let (backend, _) = scripted(false);
        let suggesting = backend.suggesting.clone();
        let updates = Arc::new(Mutex::new(Vec::new()));
        let seen = updates.clone();
        let live = updates.clone();
        let mut capabilities = ClientCapabilities::new();
        if offered {
            capabilities = capabilities.session(
                ClientSessionCapabilities::new()
                    .prompt_suggestions(PromptSuggestionsCapabilities::new()),
            );
        }
        let client = Client
            .v1()
            .on_receive_notification(
                async move |notification: SessionNotification, _cx| {
                    seen.lock().unwrap().push(notification);
                    Ok(())
                },
                acp_adapter::acp::on_receive_notification!(),
            )
            .connect_with(Adapter::new(backend), async move |cx| {
                cx.send_request(
                    InitializeRequest::new(ProtocolVersion::V1).client_capabilities(capabilities),
                )
                .block_task()
                .await?;
                let session = cx
                    .send_request(NewSessionRequest::new("/tmp"))
                    .block_task()
                    .await?;
                cx.send_request(PromptRequest::new(
                    session.session_id.clone(),
                    vec!["suggest".into()],
                ))
                .block_task()
                .await?;
                while offered && suggestion_lists(&live.lock().unwrap()).is_empty() {
                    tokio::task::yield_now().await;
                }
                cx.send_request(PromptRequest::new(session.session_id, vec!["hi".into()]))
                    .block_task()
                    .await?;
                Ok(())
            });
        tokio::time::timeout(TIMEOUT, client)
            .await
            .expect("timed out")
            .expect("the connection failed");
        assert_eq!(*suggesting.lock().unwrap(), [offered]);
        let expected = if offered {
            vec![vec!["what next".to_string()], Vec::new()]
        } else {
            Vec::new()
        };
        assert_eq!(
            suggestion_lists(&updates.lock().unwrap()),
            expected,
            "offered: {offered}"
        );
    }
}

#[tokio::test]
async fn a_v1_client_is_told_what_the_agent_is_doing_and_that_it_ended_with_the_turn() {
    let (backend, _) = scripted(false);
    let told = Arc::new(Mutex::new(Vec::new()));
    let seen = told.clone();
    let client = Client
        .v1()
        .on_receive_notification(
            async move |notification: ActivityNotification, _cx| {
                seen.lock().unwrap().push(notification.activity);
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .connect_with(Adapter::new(backend), async |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = cx
                .send_request(NewSessionRequest::new("/tmp"))
                .block_task()
                .await?;
            cx.send_request(PromptRequest::new(
                session.session_id.clone(),
                vec!["think".into()],
            ))
            .block_task()
            .await?;
            Ok(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    assert_eq!(
        *told.lock().unwrap(),
        [
            Some(Doing::Thinking {
                started_at: 5,
                tokens: None
            }),
            None
        ]
    );
}
