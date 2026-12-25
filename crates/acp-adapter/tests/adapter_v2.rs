//! The adapter as an ACP v2 client sees it, in-process, with a scripted
//! agent behind it.
#![cfg(feature = "v2")]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_adapter::acp::schema::ProtocolVersion;
use acp_adapter::acp::v1::schema::{
    ContentBlock, ContentChunk, MessageId, PermissionOption, PermissionOptionKind, SessionUpdate,
    StopReason, ToolCallUpdate, ToolCallUpdateFields,
};
use acp_adapter::acp::v2::schema as v2;
use acp_adapter::acp::{BoxFuture, Client};
use acp_adapter::adapter::{
    Adapter, AgentCommand, AgentEvent, AgentInfo, AgentLink, AskId, Backend, Doing, GivenUp, Open,
    Opened, Question,
};
use serde_json::Value;
use tokio::sync::mpsc;

const TIMEOUT: Duration = Duration::from_secs(10);

#[tokio::test]
async fn unsupported_or_malformed_launch_permissions_never_allocate_or_open_a_session() {
    let (backend, _) = scripted();
    let allocated = backend.allocated.clone();
    let opened = backend.given_up.clone();
    run(backend, async |cx| {
        let initialized = cx.send_request(initialize()).block_task().await?;
        assert!(
            serde_json::to_value(initialized).unwrap()["_meta"]["acpAdapter"]["permissions"]
                .is_null()
        );
        for profile in [
            serde_json::json!("read_only"),
            serde_json::json!("default"),
            serde_json::json!(true),
        ] {
            let meta: v2::Meta =
                serde_json::from_value(serde_json::json!({"acpAdapter":{"permissions":profile}}))
                    .unwrap();
            let error = cx
                .send_request(v2::NewSessionRequest::new("/work").meta(meta))
                .block_task()
                .await
                .unwrap_err();
            assert_eq!(i32::from(error.code), -32602);
        }
        Ok(())
    })
    .await;
    assert_eq!(allocated.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(opened.lock().unwrap().is_none());
}

/// An agent that takes each prompt at once and answers with its text. A
/// prompt saying "wait" ends its turn only when `finish` is told; one saying
/// "ask" asks permission and ends its turn when answered; "ask_rule" can be
/// allowed always.
#[derive(Clone, Default)]
enum ConfigBehavior {
    #[default]
    Apply,
    Wait(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>),
    Exit,
}

#[derive(Clone, Default)]
enum CheckpointBehavior {
    #[default]
    Ready,
    Refuse,
    Wait(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>),
}

type ConfigurationGate = (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>);

struct Scripted {
    #[cfg(feature = "session-options")]
    offers_options: bool,
    #[cfg(feature = "session-options")]
    option_wait: Option<Arc<tokio::sync::Notify>>,
    #[cfg(feature = "session-options")]
    option_queries: Arc<Mutex<Vec<Value>>>,
    configuration: Arc<Mutex<Option<ConfigurationGate>>>,
    allocated: Arc<std::sync::atomic::AtomicUsize>,
    interrupted: Arc<tokio::sync::Notify>,
    checkpoint_behavior: Arc<Mutex<CheckpointBehavior>>,
    config_behavior: Arc<Mutex<ConfigBehavior>>,
    checkpoint_scope: Arc<Mutex<Option<String>>>,
    checkpoint_moves: bool,
    finish: Arc<Mutex<Option<mpsc::UnboundedSender<()>>>>,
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
    /// The signal the last `open` call was given.
    given_up: Arc<Mutex<Option<GivenUp>>>,
    /// The folder whose opening finishes only when told.
    /// Whether the backend gives the agent the client's MCP servers.
    mcp_servers: bool,
    /// Whether the agent tells what fills its context window, and what: a
    /// reading waits forever when it has nothing to say.
    context: Option<Option<Result<acp_adapter::context::ContextBreakdown, String>>>,
    /// Answers about the MCP servers, when the agent manages them: its list
    /// to a listing, and the server and change it was given as a sign-in
    /// address; never when none.
    mcp: Option<Option<Vec<acp_adapter::mcp::McpServerState>>>,
    gate: Option<(&'static str, Arc<tokio::sync::Notify>)>,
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
    fn new_session_id(&self) -> acp_adapter::acp::v1::schema::SessionId {
        self.allocated
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        acp_adapter::acp::v1::schema::SessionId::new(uuid::Uuid::new_v4().to_string())
    }
    #[cfg(feature = "session-options")]
    fn supports_options(&self) -> bool {
        self.offers_options
    }

    #[cfg(feature = "session-options")]
    fn session_options(
        &self,
        request: acp_adapter::acp::v1::schema::SessionOptionsRequest,
    ) -> BoxFuture<
        'static,
        Result<Vec<acp_adapter::acp::v1::schema::SessionConfigOption>, acp_adapter::acp::Error>,
    > {
        self.option_queries
            .lock()
            .unwrap()
            .push(serde_json::to_value(request).unwrap());
        let waiting = self.option_wait.clone();
        let count = self.stalled.clone();
        Box::pin(async move {
            if let Some(entered) = waiting {
                let _alive = Stalled::new(count);
                entered.notify_one();
                std::future::pending::<()>().await;
            }
            Ok(vec![model_option("small")])
        })
    }

    fn tells_context(&self) -> bool {
        self.context.is_some()
    }

    fn manages_mcp(&self) -> bool {
        self.mcp.is_some()
    }

    fn supports_tui(&self) -> bool {
        self.checkpoint_scope().is_some()
    }

    fn tui_command(
        &self,
        session: &acp_adapter::acp::v1::schema::SessionId,
        cwd: &std::path::Path,
        _options: &[acp_adapter::acp::v1::schema::SessionConfigOption],
    ) -> Result<acp_adapter::acp::v1::schema::CreateTerminalRequest, acp_adapter::acp::Error> {
        Ok(acp_adapter::acp::v1::schema::CreateTerminalRequest::new(
            session.clone(),
            "native-agent",
        )
        .args(vec!["resume".into(), session.0.to_string()])
        .cwd(cwd.to_path_buf()))
    }

    fn waits_for_configuration(&self) -> bool {
        self.configuration.lock().unwrap().is_some()
    }
    fn checkpoint_ready(
        &self,
        _session: acp_adapter::acp::v1::schema::SessionId,
        _cwd: std::path::PathBuf,
    ) -> BoxFuture<'static, Result<(), acp_adapter::acp::Error>> {
        let behavior = self.checkpoint_behavior.lock().unwrap().clone();
        Box::pin(async move {
            match behavior {
                CheckpointBehavior::Ready => Ok(()),
                CheckpointBehavior::Refuse => Err(acp_adapter::acp::Error::invalid_params()),
                CheckpointBehavior::Wait(started, proceed) => {
                    started.notify_one();
                    proceed.notified().await;
                    Ok(())
                }
            }
        })
    }
    fn checkpoint_scope(&self) -> Option<String> {
        self.checkpoint_scope.lock().unwrap().clone()
    }
    fn checkpoint_moves(&self) -> BoxFuture<'static, bool> {
        let moves = self.checkpoint_moves;
        Box::pin(async move { moves })
    }

    fn info(&self) -> AgentInfo {
        AgentInfo {
            name: "scripted".into(),
            title: None,
            version: "0".into(),
            load_session: false,
            image: false,
            embedded_context: false,
            auth_methods: Vec::new(),
            logout: false,
            list_sessions: true,
            set_title: true,
            fork_session: false,
            mcp_servers: self.mcp_servers,
        }
    }

    fn set_title(
        &self,
        _session: acp_adapter::acp::v1::schema::SessionId,
        _cwd: Option<std::path::PathBuf>,
        title: String,
    ) -> BoxFuture<'static, Result<String, acp_adapter::acp::Error>> {
        Box::pin(async move { Ok(title) })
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
        *self.given_up.lock().unwrap() = Some(open.given_up.clone());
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
        let named = self.names.map(acp_adapter::acp::v1::schema::SessionId::new);
        let session = named.clone().unwrap_or_else(|| open.session_id.clone());
        // The agent's commands, offered as the session opens.
        let _ = events.send(AgentEvent::Update {
            session: session.clone(),
            update: SessionUpdate::AvailableCommandsUpdate(
                acp_adapter::acp::v1::schema::AvailableCommandsUpdate::new(vec![
                    acp_adapter::acp::v1::schema::AvailableCommand::new("review", "Review it"),
                ]),
            ),
        });
        let configuration = self.configuration.lock().unwrap().clone();
        let pending_configuration = configuration.is_some();
        if let Some((started, proceed)) = configuration {
            let events = events.clone();
            let behavior = self.config_behavior.lock().unwrap().clone();
            tokio::spawn(async move {
                started.notify_one();
                proceed.notified().await;
                if matches!(behavior, ConfigBehavior::Exit) {
                    let _ = events.send(AgentEvent::Exited);
                    return;
                }
                let _ = events.send(AgentEvent::ConfigOptions {
                    options: vec![model_option("small")],
                    change: None,
                });
                let _ = events.send(AgentEvent::ConfigurationReady { ready: true });
            });
        }
        let context = self.context.clone().flatten();
        let mcp = self.mcp.clone().flatten();
        let config_behavior = self.config_behavior.clone();
        let interrupted = self.interrupted.clone();
        tokio::spawn(async move {
            while let Some(command) = commanded.recv().await {
                if let AgentCommand::SetConfigOption { change, value, .. } = &command {
                    let behavior = config_behavior.lock().unwrap().clone();
                    match behavior {
                        ConfigBehavior::Apply => {}
                        ConfigBehavior::Wait(entered, release) => {
                            entered.notify_one();
                            release.notified().await;
                        }
                        ConfigBehavior::Exit => {
                            let _ = events.send(AgentEvent::Exited);
                            break;
                        }
                    }
                    let model = serde_json::to_value(value).unwrap()["value"].clone();
                    let _ = events.send(AgentEvent::ConfigOptions {
                        options: vec![model_option(model.as_str().unwrap_or_default())],
                        change: Some(*change),
                    });
                    continue;
                }
                if let AgentCommand::Mcp { read, ask } = command {
                    use acp_adapter::mcp::{McpAnswer, McpAsk};
                    let Some(servers) = mcp.clone() else {
                        continue;
                    };
                    let result = match ask {
                        McpAsk::List => Ok(McpAnswer::Servers(servers)),
                        McpAsk::Change { server, .. } if server == "gone" => {
                            Err("Server not found: gone".into())
                        }
                        McpAsk::Change { server, change } => Ok(McpAnswer::Changed {
                            sign_in_url: Some(format!("{server}: {change:?}")),
                        }),
                    };
                    let _ = events.send(AgentEvent::McpAnswered { read, result });
                    continue;
                }
                if let AgentCommand::ReadContext { read } = command {
                    if let Some(result) = context.clone() {
                        let _ = events.send(AgentEvent::ContextRead { read, result });
                    }
                    continue;
                }
                if let AgentCommand::Interrupt = command {
                    interrupted.notify_one();
                    let _ = events.send(AgentEvent::TurnEnded {
                        stop: StopReason::Cancelled,
                    });
                    continue;
                }
                if let AgentCommand::Answer { .. } = command {
                    let _ = events.send(AgentEvent::TurnEnded {
                        stop: StopReason::EndTurn,
                    });
                    continue;
                }
                if let AgentCommand::Prompt { id, prompt, .. } = command {
                    let _ = events.send(AgentEvent::Taken { id: id.clone() });
                    let text = match &prompt[0] {
                        ContentBlock::Text(text) => text.text.clone(),
                        _ => String::new(),
                    };
                    let _ = events.send(AgentEvent::Update {
                        session: session.clone(),
                        update: SessionUpdate::AgentMessageChunk(
                            ContentChunk::new(format!("echo: {text}").into())
                                .message_id(MessageId::new(format!("reply-{id}"))),
                        ),
                    });
                    if matches!(text.as_str(), "background" | "background_done") {
                        let work = if text == "background_done" {
                            Vec::new()
                        } else {
                            vec![v2::BackgroundWork::Other(v2::OtherBackgroundWork::new(
                                "_scripted/task",
                                Default::default(),
                            ))]
                        };
                        let _ = events.send(AgentEvent::Background { work: Some(work) });
                    }
                    if text == "compact" {
                        let _ = events.send(AgentEvent::Update {
                            session: session.clone(),
                            update: SessionUpdate::CompactionUpdate(
                                acp_adapter::acp::v1::schema::CompactionUpdate::new(
                                    "c1",
                                    acp_adapter::acp::v1::schema::CompactionStatus::Completed,
                                ),
                            ),
                        });
                    }
                    if text == "think" {
                        let _ = events.send(AgentEvent::Doing(Some(Doing::Thinking {
                            started_at: 5,
                            tokens: None,
                        })));
                    }
                    if text == "chunks" {
                        let _ = events.send(AgentEvent::Update {
                            session: session.clone(),
                            update: SessionUpdate::AgentMessageChunk(
                                ContentChunk::new(" more".into())
                                    .message_id(MessageId::new(format!("reply-{id}"))),
                            ),
                        });
                    }
                    if text == "timed" {
                        let _ = events.send(AgentEvent::V2Update {
                            session: session.clone(),
                            update: serde_json::from_value(serde_json::json!({
                                "sessionUpdate": "agent_message",
                                "messageId": format!("reply-{id}"),
                                "_meta": { "acpAdapter": { "at": 1 } },
                            }))
                            .unwrap(),
                        });
                    }
                    if matches!(text.as_str(), "ask" | "ask_rule") {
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
                                        "always",
                                        "Always allow",
                                        PermissionOptionKind::AllowAlways,
                                    ),
                                ],
                                rule: (text == "ask_rule").then(|| "ls".to_string()),
                            },
                        });
                        continue;
                    }
                    if text == "exit" {
                        let _ = events.send(AgentEvent::Exited);
                        continue;
                    }
                    if text == "hold" {
                        continue;
                    }
                    #[cfg(feature = "turn-usage")]
                    if text == "usage" {
                        let _ = events.send(AgentEvent::TurnUsage {
                            usage: serde_json::from_value(serde_json::json!({
                                "totalTokens": 150, "inputTokens": 100, "outputTokens": 50,
                            }))
                            .unwrap(),
                        });
                    }
                    if text == "wait" {
                        let _ = finished.recv().await;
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
                config_options: if pending_configuration {
                    Vec::new()
                } else {
                    vec![model_option("small")]
                },
            })
        })
    }
}

/// The scripted agent's one config option: its model, `small` or `large`.
fn model_option(current: &str) -> acp_adapter::acp::v1::schema::SessionConfigOption {
    serde_json::from_value(serde_json::json!({
        "id": "model", "name": "Model", "category": "model", "type": "select",
        "currentValue": current,
        "options": [{ "value": "small", "name": "Small" }, { "value": "large", "name": "Large" }],
    }))
    .unwrap()
}

fn scripted() -> (Scripted, Arc<Mutex<Option<mpsc::UnboundedSender<()>>>>) {
    let finish = Arc::new(Mutex::new(None));
    (
        Scripted {
            #[cfg(feature = "session-options")]
            offers_options: false,
            #[cfg(feature = "session-options")]
            option_wait: None,
            #[cfg(feature = "session-options")]
            option_queries: Arc::default(),
            configuration: Arc::default(),
            allocated: Arc::default(),
            interrupted: Arc::default(),
            checkpoint_behavior: Arc::default(),
            config_behavior: Arc::default(),
            checkpoint_scope: Arc::new(Mutex::new(Some("scripted-account".into()))),
            checkpoint_moves: true,
            finish: finish.clone(),
            names: None,
            stall: None,
            stalled: Arc::default(),
            block: None,
            hang: None,
            hung: Arc::default(),
            given_up: Arc::default(),
            gate: None,
            context: None,
            mcp: None,
            mcp_servers: true,
            suggesting: Arc::default(),
        },
        finish,
    )
}

fn initialize() -> v2::InitializeRequest {
    v2::InitializeRequest::new(ProtocolVersion::V2, v2::Implementation::new("test", "0"))
}

fn prompt(session: &v2::SessionId, text: &str) -> v2::PromptRequest {
    v2::PromptRequest::new(
        session.clone(),
        vec![v2::ContentBlock::from(text.to_string())],
    )
}

/// The updates a client was sent, as JSON, in order.
type Seen = Arc<Mutex<Vec<Value>>>;

async fn run(
    backend: Scripted,
    body: impl AsyncFnOnce(
        acp_adapter::acp::v2::ConnectionTo<acp_adapter::acp::Agent>,
    ) -> Result<(), acp_adapter::acp::Error>
    + Send
    + 'static,
) -> Vec<Value> {
    run_seeing(backend, Seen::default(), body).await
}

/// [`run`], with the updates told so far in `seen` while `body` runs.
async fn run_seeing(
    backend: Scripted,
    seen: Seen,
    body: impl AsyncFnOnce(
        acp_adapter::acp::v2::ConnectionTo<acp_adapter::acp::Agent>,
    ) -> Result<(), acp_adapter::acp::Error>
    + Send
    + 'static,
) -> Vec<Value> {
    let saw = seen.clone();
    let client = Client
        .v2()
        .on_receive_notification(
            async move |notification: v2::UpdateSessionNotification, _cx| {
                saw.lock()
                    .unwrap()
                    .push(serde_json::to_value(&notification.update).unwrap());
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .connect_with(Adapter::new(backend), body);
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    seen.lock().unwrap().clone()
}

#[cfg(feature = "session-options")]
#[tokio::test]
async fn options_are_read_without_opening_or_changing_a_conversation() {
    let (mut backend, _) = scripted();
    backend.offers_options = true;
    let queries = backend.option_queries.clone();
    let opened = backend.given_up.clone();
    let seen = run(backend, async move |cx| {
        let init = cx.send_request(initialize()).block_task().await?;
        let init = serde_json::to_value(init).unwrap();
        assert!(init["capabilities"]["session"]["options"].is_object());
        for session in [None, Some("listed")] {
            let mut params =
                serde_json::json!({"cwd":"/work", "additionalDirectories":["/shared"]});
            if let Some(session) = session {
                params["sessionId"] = session.into();
            }
            let request: v2::SessionOptionsRequest = serde_json::from_value(params).unwrap();
            let options = cx.send_request(request).block_task().await?;
            let options = serde_json::to_value(options).unwrap();
            assert_eq!(options["configOptions"][0]["currentValue"], "small");
        }
        let listed = cx
            .send_request(v2::ListSessionsRequest::new())
            .block_task()
            .await?;
        assert_eq!(listed.sessions.len(), 1);
        assert_eq!(listed.sessions[0].session_id.0.as_ref(), "listed");
        Ok(())
    })
    .await;
    assert!(seen.is_empty());
    assert!(opened.lock().unwrap().is_none());
    let queries = queries.lock().unwrap();
    assert_eq!(queries.len(), 2);
    assert_eq!(queries[0]["cwd"], "/work");
    assert_eq!(
        queries[0]["additionalDirectories"],
        serde_json::json!(["/shared"])
    );
    assert_eq!(queries[1]["sessionId"], "listed");
}

#[cfg(feature = "session-options")]
#[tokio::test]
async fn initial_values_are_applied_before_a_new_session_is_answered() {
    let (mut backend, _) = scripted();
    backend.offers_options = true;
    run(backend, async |cx| {
        cx.send_request(initialize()).block_task().await?;
        let request: v2::NewSessionRequest = serde_json::from_value(serde_json::json!({
            "cwd":"/work", "configOptions":[{"configId":"model", "type":"id", "value":"large"}]
        }))
        .unwrap();
        let started = cx.send_request(request).block_task().await?;
        let options = serde_json::to_value(&started).unwrap();
        assert_eq!(options["configOptions"][0]["currentValue"], "large");
        Ok(())
    })
    .await;
}

#[cfg(feature = "session-options")]
#[tokio::test]
async fn initial_values_do_not_let_a_prompt_or_another_config_change_overtake_setup() {
    let (mut backend, _) = scripted();
    backend.offers_options = true;
    backend.names = Some("initializing");
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *backend.config_behavior.lock().unwrap() =
        ConfigBehavior::Wait(entered.clone(), release.clone());
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let request = v2::NewSessionRequest::new("/work").config_options(vec![
            v2::InitialSessionConfigOption::new("model", v2::SessionConfigOptionValue::id("large")),
        ]);
        let mut setup = Box::pin(cx.send_request(request).block_task());
        tokio::select! {
            _ = entered.notified() => {},
            result = &mut setup => panic!("setup answered before configuration: {result:?}"),
        }
        let id = v2::SessionId::new("initializing");
        let prompt = tokio::time::timeout(
            Duration::from_millis(200),
            cx.send_request(prompt(&id, "must not run")).block_task(),
        )
        .await;
        assert!(
            prompt.is_ok_and(|result| result.is_err()),
            "setup must refuse a prompt at once"
        );
        let change = tokio::time::timeout(
            Duration::from_millis(200),
            cx.send_request(v2::SetSessionConfigOptionRequest::new(
                id,
                "model",
                v2::SessionConfigOptionValue::id("small"),
            ))
            .block_task(),
        )
        .await;
        assert!(
            change.is_ok_and(|result| result.is_err()),
            "setup must refuse a competing change at once"
        );
        release.notify_one();
        let started = setup.await?;
        assert_eq!(
            serde_json::to_value(started).unwrap()["configOptions"][0]["currentValue"],
            "large"
        );
        Ok(())
    })
    .await;
}

#[cfg(feature = "session-options")]
#[tokio::test]
async fn initial_values_are_refused_before_opening_when_the_capability_is_not_offered() {
    let (backend, _) = scripted();
    let opened = backend.given_up.clone();
    let allocated = backend.allocated.clone();
    run(backend, async |cx| {
        let init = cx.send_request(initialize()).block_task().await?;
        assert!(
            serde_json::to_value(init).unwrap()["capabilities"]["session"]["options"].is_null()
        );
        let request = v2::NewSessionRequest::new("/work").config_options(vec![
            v2::InitialSessionConfigOption::new("model", v2::SessionConfigOptionValue::id("large")),
        ]);
        let error = cx.send_request(request).block_task().await.unwrap_err();
        assert_eq!(i32::from(error.code), -32602);
        Ok(())
    })
    .await;
    assert!(opened.lock().unwrap().is_none());
    assert_eq!(allocated.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[cfg(feature = "session-options")]
#[tokio::test]
async fn initial_values_can_change_an_already_open_conversation_on_resume() {
    let (mut backend, _) = scripted();
    backend.offers_options = true;
    run(backend, async |cx| {
        cx.send_request(initialize()).block_task().await?;
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        let request = v2::ResumeSessionRequest::new(id, "/work").config_options(vec![
            v2::InitialSessionConfigOption::new("model", v2::SessionConfigOptionValue::id("large")),
        ]);
        let resumed = cx.send_request(request).block_task().await?;
        assert_eq!(
            serde_json::to_value(resumed).unwrap()["configOptions"][0]["currentValue"],
            "large"
        );
        Ok(())
    })
    .await;
}

#[cfg(feature = "session-options")]
#[tokio::test]
async fn initial_setup_waits_for_the_native_configuration_snapshot() {
    let (mut backend, _) = scripted();
    backend.offers_options = true;
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *backend.configuration.lock().unwrap() = Some((entered.clone(), release.clone()));
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let request = v2::NewSessionRequest::new("/work").config_options(vec![
            v2::InitialSessionConfigOption::new("model", v2::SessionConfigOptionValue::id("large")),
        ]);
        let mut setup = Box::pin(cx.send_request(request).block_task());
        tokio::select! {
            _ = entered.notified() => {},
            result = &mut setup => panic!("setup answered before native options: {result:?}"),
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut setup)
                .await
                .is_err()
        );
        release.notify_one();
        let started = setup.await?;
        assert_eq!(
            serde_json::to_value(started).unwrap()["configOptions"][0]["currentValue"],
            "large"
        );
        Ok(())
    })
    .await;
}

#[cfg(feature = "session-options")]
#[tokio::test]
async fn initial_setup_can_be_closed_while_a_native_change_is_pending() {
    let (mut backend, _) = scripted();
    backend.offers_options = true;
    backend.names = Some("initializing");
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *backend.config_behavior.lock().unwrap() =
        ConfigBehavior::Wait(entered.clone(), release.clone());
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let request = v2::NewSessionRequest::new("/work").config_options(vec![
            v2::InitialSessionConfigOption::new("model", v2::SessionConfigOptionValue::id("large")),
        ]);
        let mut setup = Box::pin(cx.send_request(request).block_task());
        tokio::select! {
            _ = entered.notified() => {},
            result = &mut setup => panic!("setup answered before native choice: {result:?}"),
        }
        cx.send_request(v2::CloseSessionRequest::new("initializing"))
            .block_task()
            .await?;
        let error = setup.await.unwrap_err();
        assert_eq!(i32::from(error.code), -32800);
        release.notify_one();
        Ok(())
    })
    .await;
}

#[cfg(feature = "session-options")]
#[tokio::test]
async fn initial_setup_ignores_a_stale_value_and_keeps_the_actual_configuration() {
    let (mut backend, _) = scripted();
    backend.offers_options = true;
    run(backend, async |cx| {
        cx.send_request(initialize()).block_task().await?;
        let request = v2::NewSessionRequest::new("/work").config_options(vec![
            v2::InitialSessionConfigOption::new(
                "model",
                v2::SessionConfigOptionValue::id("unoffered"),
            ),
            v2::InitialSessionConfigOption::new(
                "no-longer-offered",
                v2::SessionConfigOptionValue::id("old"),
            ),
        ]);
        let started = cx.send_request(request).block_task().await?;
        assert_eq!(
            serde_json::to_value(started).unwrap()["configOptions"][0]["currentValue"],
            "small"
        );
        Ok(())
    })
    .await;
}

#[cfg(feature = "session-options")]
#[tokio::test]
async fn duplicate_initial_options_are_refused_before_allocating_a_session() {
    let (mut backend, _) = scripted();
    backend.offers_options = true;
    let allocated = backend.allocated.clone();
    run(backend, async |cx| {
        cx.send_request(initialize()).block_task().await?;
        let request = v2::NewSessionRequest::new("/work").config_options(vec![
            v2::InitialSessionConfigOption::new("model", v2::SessionConfigOptionValue::id("large")),
            v2::InitialSessionConfigOption::new("model", v2::SessionConfigOptionValue::id("small")),
        ]);
        let error = cx.send_request(request).block_task().await.unwrap_err();
        assert_eq!(i32::from(error.code), -32602);
        Ok(())
    })
    .await;
    assert_eq!(allocated.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[cfg(feature = "session-options")]
#[tokio::test]
async fn initial_choice_is_reported_when_the_open_conversation_options_are_read() {
    let (mut backend, _) = scripted();
    backend.offers_options = true;
    let queries = backend.option_queries.clone();
    run(backend, async |cx| {
        cx.send_request(initialize()).block_task().await?;
        let request = v2::NewSessionRequest::new("/work").config_options(vec![
            v2::InitialSessionConfigOption::new("model", v2::SessionConfigOptionValue::id("large")),
        ]);
        let id = cx.send_request(request).block_task().await?.session_id;
        let request: v2::SessionOptionsRequest =
            serde_json::from_value(serde_json::json!({"cwd":"/work", "sessionId":id})).unwrap();
        let options = cx.send_request(request).block_task().await?;
        assert_eq!(
            serde_json::to_value(options).unwrap()["configOptions"][0]["currentValue"],
            "large"
        );
        Ok(())
    })
    .await;
    assert!(
        queries.lock().unwrap().is_empty(),
        "an open conversation is already authoritative"
    );
}

#[tokio::test]
async fn a_v2_client_is_served_v2_and_told_the_revision() {
    let (backend, _) = scripted();
    run(backend, async |cx| {
        let init = cx.send_request(initialize()).block_task().await?;
        assert_eq!(init.protocol_version, ProtocolVersion::V2);
        let meta = serde_json::to_value(&init.meta).unwrap();
        assert_eq!(
            meta["acpAdapter"]["acp"]["v2Revision"],
            acp_adapter::revision::SCHEMA_VERSION
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_v2_client_is_told_the_agent_runs_stdio_mcp_servers() {
    let (backend, _) = scripted();
    run(backend, async |cx| {
        let init = cx.send_request(initialize()).block_task().await?;
        let capabilities = serde_json::to_value(&init.capabilities).unwrap();
        assert!(
            capabilities["session"]["mcp"]["stdio"].is_object(),
            "{capabilities}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_v2_client_is_not_told_of_mcp_servers_an_agent_cannot_take() {
    let (mut backend, _) = scripted();
    backend.mcp_servers = false;
    run(backend, async |cx| {
        let init = cx.send_request(initialize()).block_task().await?;
        let capabilities = serde_json::to_value(&init.capabilities).unwrap();
        assert!(capabilities["session"]["mcp"].is_null(), "{capabilities}");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_prompt_is_answered_with_its_message_and_the_turn_runs_then_goes_idle() {
    let (backend, _) = scripted();
    let message = Arc::new(Mutex::new(String::new()));
    let answered = message.clone();
    let seen = run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
            .block_task()
            .await?;
        let response = cx
            .send_request(prompt(&session.session_id, "hi"))
            .block_task()
            .await?;
        *answered.lock().unwrap() = response.message_id.0.to_string();
        // Wait for the turn to end before closing the connection.
        cx.send_request(v2::CloseSessionRequest::new(session.session_id))
            .block_task()
            .await?;
        Ok(())
    })
    .await;
    let kinds: Vec<String> = seen
        .iter()
        .map(|update| {
            let kind = update["sessionUpdate"].as_str().unwrap_or_default();
            match update["state"].as_str() {
                Some(state) => format!("{kind}:{state}"),
                None => kind.to_string(),
            }
        })
        .collect();
    assert_eq!(kinds[0], "state_update:idle", "a new session is idle");
    assert!(
        kinds.contains(&"state_update:running".to_string()),
        "{kinds:?}"
    );
    let inserted = seen
        .iter()
        .find(|update| update["sessionUpdate"] == "user_message")
        .expect("the prompt is told as inserted");
    assert_eq!(inserted["messageId"], *message.lock().unwrap());
    assert!(
        seen.iter()
            .any(|update| update["sessionUpdate"] == "agent_message_chunk")
    );
    assert_eq!(kinds.last().unwrap(), "state_update:idle");
}

#[cfg(feature = "turn-usage")]
#[tokio::test]
async fn a_turn_s_token_usage_is_told_once_before_it_goes_idle() {
    let (backend, _) = scripted();
    let seen = run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
            .block_task()
            .await?;
        for text in ["usage", "hi"] {
            cx.send_request(prompt(&session.session_id, text))
                .block_task()
                .await?;
        }
        cx.send_request(v2::CloseSessionRequest::new(session.session_id))
            .block_task()
            .await?;
        Ok(())
    })
    .await;
    let told: Vec<&Value> = seen
        .iter()
        .filter(|update| {
            update["sessionUpdate"] == "token_usage"
                || (update["sessionUpdate"] == "state_update"
                    && update["_meta"]["acpAdapter"].get("at").is_some())
        })
        .collect();
    let [_, usage, counted, _, uncounted] = &told[..] else {
        panic!("one usage, between a turn's start and its end: {told:#?}")
    };
    assert_eq!(
        **usage,
        serde_json::json!({
            "sessionUpdate": "token_usage",
            "usage": { "totalTokens": 150, "inputTokens": 100, "outputTokens": 50 },
        })
    );
    assert_eq!(counted["state"], "idle");
    assert_eq!(uncounted["state"], "idle");
}

#[cfg(feature = "turn-usage")]
#[tokio::test]
async fn a_turn_s_token_usage_is_not_replayed() {
    let (backend, _) = scripted();
    let replayed = replay_after(backend, &["usage"]).await;
    assert_eq!(
        states(&replayed),
        [state("running", ""), state("idle", "end_turn")],
        "{replayed:#?}"
    );
    assert!(
        replayed
            .iter()
            .all(|update| update["sessionUpdate"] != "token_usage"),
        "{replayed:#?}"
    );
}

#[tokio::test]
async fn resuming_a_session_during_its_turn_tells_it_running_and_lets_the_turn_go_on() {
    let (backend, _) = scripted();
    let finish = backend.finish.clone();
    let seen = run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
            .block_task()
            .await?;
        cx.send_request(prompt(&session.session_id, "wait"))
            .block_task()
            .await?;
        cx.send_request(resume(
            &session.session_id,
            Some(serde_json::json!({ "type": "start" })),
        ))
        .block_task()
        .await?;
        finish.lock().unwrap().as_ref().unwrap().send(()).unwrap();
        let idle = acp_adapter::adapter::ext::IdleRequest {
            session_id: acp_adapter::acp::v1::schema::SessionId::new(
                session.session_id.0.to_string(),
            ),
        };
        while !cx.send_request(idle.clone()).block_task().await?.idle {
            tokio::task::yield_now().await;
        }
        Ok(())
    })
    .await;
    let replayed = seen
        .iter()
        .position(|update| update["sessionUpdate"] == "replay_complete")
        .expect("the replay completes");
    assert_eq!(
        states(&seen[replayed..]),
        [state("running", ""), state("idle", "end_turn")],
        "{seen:#?}"
    );
}

#[tokio::test]
async fn a_session_the_agent_names_itself_is_known_to_a_v2_client_by_that_name() {
    let (mut backend, _) = scripted();
    backend.names = Some("agent-named");
    run(backend, async |cx| {
        cx.send_request(initialize()).block_task().await?;
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
            .block_task()
            .await?;
        assert_eq!(session.session_id.0.as_ref(), "agent-named");
        cx.send_request(prompt(&session.session_id, "hi"))
            .block_task()
            .await?;
        cx.send_request(v2::CloseSessionRequest::new(session.session_id))
            .block_task()
            .await?;
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn the_commands_an_agent_offers_as_a_session_opens_reach_a_v2_client() {
    let (backend, _) = scripted();
    let seen = run(backend, async |cx| {
        cx.send_request(initialize()).block_task().await?;
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
            .block_task()
            .await?;
        cx.send_request(v2::CloseSessionRequest::new(session.session_id))
            .block_task()
            .await?;
        Ok(())
    })
    .await;
    let commands = seen
        .iter()
        .find(|update| update["sessionUpdate"] == "available_commands_update")
        .expect("the commands reach the client");
    assert_eq!(commands["availableCommands"][0]["name"], "review");
    assert_eq!(commands["availableCommands"][0]["type"], "command");
}

#[tokio::test]
async fn a_v2_client_is_told_compactions_without_advertising_them() {
    let (backend, _) = scripted();
    let seen = run(backend, async |cx| {
        cx.send_request(initialize()).block_task().await?;
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
            .block_task()
            .await?;
        cx.send_request(prompt(&session.session_id, "compact"))
            .block_task()
            .await?;
        cx.send_request(v2::CloseSessionRequest::new(session.session_id))
            .block_task()
            .await?;
        Ok(())
    })
    .await;
    let compaction = seen
        .iter()
        .find(|update| update["sessionUpdate"] == "compaction_update")
        .expect("the compaction reaches the client");
    assert_eq!(compaction["compactionId"], "c1");
    assert_eq!(compaction["status"], "completed");
}

#[tokio::test]
async fn a_prompt_resent_with_its_key_gets_the_same_message() {
    let (backend, _) = scripted();
    run(backend, async |cx| {
        cx.send_request(initialize()).block_task().await?;
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
            .block_task()
            .await?;
        let key = v2::IdempotencyKey::new("k1").unwrap();
        let first = cx
            .send_request(prompt(&session.session_id, "hi").idempotency_key(key.clone()))
            .block_task()
            .await?;
        let again = cx
            .send_request(prompt(&session.session_id, "hi").idempotency_key(key))
            .block_task()
            .await?;
        assert_eq!(first.message_id, again.message_id);
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_prompt_held_behind_a_turn_is_dropped_by_cancel_as_a_cancelled_request() {
    let (backend, finish) = scripted();
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
            .block_task()
            .await?;
        let id = session.session_id;
        cx.send_request(prompt(&id, "wait")).block_task().await?;
        let held = cx.send_request(prompt(&id, "later"));
        // Let the held prompt reach the adapter before cancelling.
        cx.send_request(acp_adapter::adapter::ext::QueueListRequest {
            session_id: acp_adapter::acp::v1::schema::SessionId::new(id.0.clone()),
        })
        .block_task()
        .await?;
        cx.send_notification(v2::CancelSessionNotification::new(id.clone()))?;
        let error = held
            .block_task()
            .await
            .expect_err("dropped before insertion");
        assert_eq!(
            error.code,
            acp_adapter::acp::Error::request_cancelled().code
        );
        let finish = finish.lock().unwrap().clone().expect("opened");
        let _ = finish.send(());
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_permission_open_when_the_turn_is_cancelled_is_withdrawn_from_a_v2_client() {
    let (backend, _) = scripted();
    // The id of the permission request as it arrived, then as it was
    // withdrawn.
    let (asked, mut arrived) = mpsc::unbounded_channel::<String>();
    let (withdrawn, mut cancelled) = mpsc::unbounded_channel::<String>();
    let client = Client
        .v2()
        .on_receive_request(
            async move |_request: v2::RequestPermissionRequest, responder, _cx| {
                let id = serde_json::to_string(responder.id()).unwrap();
                let cancellation = responder.cancellation();
                let withdrawn = withdrawn.clone();
                let seen = id.clone();
                tokio::spawn(async move {
                    cancellation.cancelled().await;
                    let _ = withdrawn.send(seen);
                    // ACP answers a withdrawn permission request cancelled.
                    let _ = responder.respond(
                        serde_json::from_value(
                            serde_json::json!({ "outcome": { "outcome": "cancelled" } }),
                        )
                        .unwrap(),
                    );
                });
                let _ = asked.send(id);
                Ok(())
            },
            acp_adapter::acp::on_receive_request!(),
        )
        .connect_with(Adapter::new(backend), async move |cx| {
            cx.send_request(initialize()).block_task().await?;
            let session = cx
                .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
                .block_task()
                .await?;
            let id = session.session_id;
            cx.send_request(prompt(&id, "ask")).block_task().await?;
            let request = arrived.recv().await.expect("the permission was asked");
            assert!(
                cx.send_request(acp_adapter::adapter::ext::TuiRequest {
                    session_id: acp_adapter::acp::v1::schema::SessionId::new(id.0.clone()),
                })
                .block_task()
                .await
                .is_err()
            );
            cx.send_notification(v2::CancelSessionNotification::new(id.clone()))?;
            assert_eq!(cancelled.recv().await, Some(request));
            cx.send_request(v2::CloseSessionRequest::new(id))
                .block_task()
                .await?;
            Ok(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
}

#[tokio::test]
async fn a_v2_client_lists_the_agent_s_sessions_after_the_ones_open_on_the_connection() {
    let (backend, _) = scripted();
    run(backend, async |cx| {
        cx.send_request(initialize()).block_task().await?;
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/work")))
            .block_task()
            .await?;
        let listed = cx
            .send_request(v2::ListSessionsRequest::new())
            .block_task()
            .await?;
        let ids: Vec<String> = listed
            .sessions
            .iter()
            .map(|session| session.session_id.0.to_string())
            .collect();
        assert_eq!(
            ids,
            [session.session_id.0.to_string(), "listed".to_string()]
        );
        Ok(())
    })
    .await;
}

/// The titles a client was told, in order.
fn titles(seen: &[Value]) -> Vec<String> {
    seen.iter()
        .filter(|update| update["sessionUpdate"] == "session_info_update")
        .filter_map(|update| update["title"].as_str().map(str::to_string))
        .collect()
}

#[tokio::test]
async fn a_session_is_titled_by_its_first_prompt() {
    let (backend, _) = scripted();
    let seen = run(backend, async |cx| {
        cx.send_request(initialize()).block_task().await?;
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
            .block_task()
            .await?;
        cx.send_request(prompt(&session.session_id, "Fix the test\nplease"))
            .block_task()
            .await?;
        cx.send_request(v2::CloseSessionRequest::new(session.session_id))
            .block_task()
            .await?;
        Ok(())
    })
    .await;
    assert_eq!(titles(&seen), ["Fix the test"]);
}

#[cfg(feature = "session-title")]
#[tokio::test]
async fn a_title_the_client_sets_is_kept_trimmed_and_told() {
    let (backend, _) = scripted();
    let seen = run(backend, async |cx| {
        let init = cx.send_request(initialize()).block_task().await?;
        let capabilities = serde_json::to_value(&init.capabilities).unwrap();
        assert!(
            capabilities["session"]["title"].is_object(),
            "{capabilities}"
        );
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
            .block_task()
            .await?;
        let set = cx
            .send_request(v2::SetSessionTitleRequest::new(
                session.session_id.clone(),
                "  Release prep ",
            ))
            .block_task()
            .await?;
        assert_eq!(set.title, "Release prep");
        let empty = cx
            .send_request(v2::SetSessionTitleRequest::new(
                session.session_id.clone(),
                "   ",
            ))
            .block_task()
            .await
            .expect_err("an empty title is refused");
        assert_eq!(empty.code, acp_adapter::acp::Error::invalid_params().code);
        cx.send_request(prompt(&session.session_id, "hello"))
            .block_task()
            .await?;
        cx.send_request(v2::CloseSessionRequest::new(session.session_id))
            .block_task()
            .await?;
        Ok(())
    })
    .await;
    assert_eq!(titles(&seen), ["Release prep"], "the user's title stands");
}

#[tokio::test]
async fn a_session_still_opening_holds_up_no_other_session_on_v2() {
    let (mut backend, _) = scripted();
    backend.stall = Some("/stall");
    run(backend, async |cx| {
        cx.send_request(initialize()).block_task().await?;
        let open = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
            .block_task()
            .await?;
        let _opening = cx.send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/stall")));
        cx.send_request(prompt(&open.session_id, "hello"))
            .block_task()
            .await?;
        Ok(())
    })
    .await;
}

fn resume(session: &v2::SessionId, replay_from: Option<Value>) -> v2::ResumeSessionRequest {
    let mut request = serde_json::json!({ "sessionId": session.0, "cwd": "/tmp" });
    if let Some(replay_from) = replay_from {
        request["replayFrom"] = replay_from;
    }
    serde_json::from_value(request).unwrap()
}

fn echoes(seen: &[Value], text: &str) -> usize {
    seen.iter()
        .filter(|update| {
            update["sessionUpdate"] == "agent_message_chunk" && update["content"]["text"] == text
        })
        .count()
}

#[tokio::test]
async fn resuming_an_open_session_from_the_start_replays_what_it_said() {
    let (backend, _) = scripted();
    let seen = run(backend, async |cx| {
        cx.send_request(initialize()).block_task().await?;
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
            .block_task()
            .await?;
        cx.send_request(prompt(&session.session_id, "hello"))
            .block_task()
            .await?;
        cx.send_request(resume(
            &session.session_id,
            Some(serde_json::json!({ "type": "start" })),
        ))
        .block_task()
        .await?;
        Ok(())
    })
    .await;
    let replayed = seen
        .iter()
        .position(|update| update["sessionUpdate"] == "replay_complete")
        .expect("the replay completes");
    assert_eq!(echoes(&seen[..replayed], "echo: hello"), 2, "{seen:#?}");
}

#[tokio::test]
async fn a_replay_cursor_the_adapter_does_not_know_is_refused() {
    let (backend, _) = scripted();
    run(backend, async |cx| {
        cx.send_request(initialize()).block_task().await?;
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
            .block_task()
            .await?;
        let refused = cx
            .send_request(resume(
                &session.session_id,
                Some(serde_json::json!({ "type": "_after", "messageId": "m1" })),
            ))
            .block_task()
            .await
            .expect_err("an unknown cursor is refused");
        assert_eq!(refused.code, acp_adapter::acp::Error::invalid_params().code);
        let unknown = cx
            .send_request(resume(
                &v2::SessionId::new("never-opened"),
                Some(serde_json::json!({ "type": "_after", "messageId": "m1" })),
            ))
            .block_task()
            .await
            .expect_err("an unknown cursor is refused before opening");
        assert_eq!(unknown.code, acp_adapter::acp::Error::invalid_params().code);
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn resuming_an_open_session_tells_how_its_last_turn_ended() {
    let (backend, _) = scripted();
    let seen = run(backend, async |cx| {
        cx.send_request(initialize()).block_task().await?;
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
            .block_task()
            .await?;
        cx.send_request(prompt(&session.session_id, "exit"))
            .block_task()
            .await?;
        cx.send_request(resume(&session.session_id, None))
            .block_task()
            .await?;
        Ok(())
    })
    .await;
    let last = seen
        .iter()
        .rev()
        .find(|update| update["sessionUpdate"] == "state_update")
        .expect("a state");
    assert_eq!(last["state"], "idle", "{seen:#?}");
    assert_eq!(last["stopReason"], "error", "{seen:#?}");
}

#[cfg(feature = "session-title")]
#[tokio::test]
async fn an_open_session_is_listed_with_its_title() {
    let (backend, _) = scripted();
    run(backend, async |cx| {
        cx.send_request(initialize()).block_task().await?;
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
            .block_task()
            .await?;
        cx.send_request(v2::SetSessionTitleRequest::new(
            session.session_id.clone(),
            "Release prep",
        ))
        .block_task()
        .await?;
        let listed = cx
            .send_request(v2::ListSessionsRequest::new())
            .block_task()
            .await?;
        let listed = serde_json::to_value(&listed.sessions).unwrap();
        assert_eq!(listed[0]["sessionId"], session.session_id.0.to_string());
        assert_eq!(listed[0]["title"], "Release prep", "{listed}");
        Ok(())
    })
    .await;
}

/// Waits until no stalled opening is alive, or fails.
async fn all_dropped(stalled: &std::sync::atomic::AtomicUsize) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while stalled.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("an opening outlived its connection");
}

#[tokio::test]
async fn a_backend_slow_to_start_opening_holds_up_no_other_session_on_v2() {
    let (mut backend, _) = scripted();
    let (release, released) = std::sync::mpsc::channel();
    backend.block = Some(("/slow", Arc::new(Mutex::new(released))));
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let open = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
            .block_task()
            .await?;
        let _opening = cx.send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/slow")));
        cx.send_request(prompt(&open.session_id, "hello"))
            .block_task()
            .await?;
        let _ = release.send(());
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_session_closed_while_opening_does_not_open_after_all() {
    let (mut backend, _) = scripted();
    let gate = Arc::new(tokio::sync::Notify::new());
    backend.gate = Some(("/gate", gate.clone()));
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let request: v2::ResumeSessionRequest =
            serde_json::from_value(serde_json::json!({ "sessionId": "late", "cwd": "/gate" }))
                .unwrap();
        let resuming = cx.send_request(request);
        cx.send_request(v2::CloseSessionRequest::new(v2::SessionId::new("late")))
            .block_task()
            .await?;
        gate.notify_one();
        resuming
            .block_task()
            .await
            .expect_err("a session closed while opening is not resumed");
        let listed = cx
            .send_request(v2::ListSessionsRequest::new())
            .block_task()
            .await?;
        let listed = serde_json::to_value(&listed.sessions).unwrap();
        assert!(
            listed
                .as_array()
                .unwrap()
                .iter()
                .all(|s| s["sessionId"] != "late"),
            "{listed}"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_session_still_opening_ends_with_its_connection_on_v2() {
    let (mut backend, _) = scripted();
    backend.stall = Some("/stall");
    let stalled = backend.stalled.clone();
    let held = stalled.clone();
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let _opening = cx.send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/stall")));
        while held.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok(())
    })
    .await;
    all_dropped(&stalled).await;
}

/// Waits until `count` is above zero.
async fn some_alive(count: &std::sync::atomic::AtomicUsize) {
    while count.load(std::sync::atomic::Ordering::SeqCst) == 0 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn a_session_closed_while_its_open_call_waits_stops_the_call() {
    let (mut backend, _) = scripted();
    backend.hang = Some("/hang");
    let hung = backend.hung.clone();
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let request: v2::ResumeSessionRequest =
            serde_json::from_value(serde_json::json!({ "sessionId": "late", "cwd": "/hang" }))
                .unwrap();
        let resuming = cx.send_request(request);
        some_alive(&hung).await;
        cx.send_request(v2::CloseSessionRequest::new(v2::SessionId::new("late")))
            .block_task()
            .await?;
        tokio::time::timeout(Duration::from_secs(2), async {
            while hung.load(std::sync::atomic::Ordering::SeqCst) > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("an open call outlived the close of its session");
        resuming
            .block_task()
            .await
            .expect_err("a session closed while opening is not resumed");
        Ok(())
    })
    .await;
}

#[test]
fn an_open_call_still_waiting_lets_the_runtime_end_with_its_connection_on_v2() {
    let (mut backend, _) = scripted();
    backend.hang = Some("/hang");
    let hung = backend.hung.clone();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let _opening = cx.send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/hang")));
        some_alive(&hung).await;
        Ok(())
    }));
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
async fn an_opening_that_finished_is_not_given_up_when_its_session_closes() {
    let (backend, _) = scripted();
    let given_up = backend.given_up.clone();
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
            .block_task()
            .await?;
        cx.send_request(v2::CloseSessionRequest::new(session.session_id))
            .block_task()
            .await?;
        Ok(())
    })
    .await;
    let given_up = given_up.lock().unwrap().clone().expect("no session opened");
    assert!(!given_up.is_given_up());
}

#[tokio::test]
async fn an_open_session_retains_a_message_once_however_many_chunks_it_came_in() {
    let (backend, _) = scripted();
    let seen = run(backend, async |cx| {
        cx.send_request(initialize()).block_task().await?;
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
            .block_task()
            .await?;
        cx.send_request(prompt(&session.session_id, "chunks"))
            .block_task()
            .await?;
        cx.send_request(resume(
            &session.session_id,
            Some(serde_json::json!({ "type": "start" })),
        ))
        .block_task()
        .await?;
        Ok(())
    })
    .await;
    let resumed = seen
        .iter()
        .rposition(|update| update["sessionUpdate"] == "user_message")
        .expect("the prompt is replayed");
    let replayed: Vec<_> = seen[resumed..]
        .iter()
        .filter(|update| update["sessionUpdate"] == "agent_message_chunk")
        .map(|update| update["content"]["text"].clone())
        .collect();
    assert_eq!(replayed, ["echo: chunks more"], "{seen:#?}");
}

#[tokio::test]
async fn a_v2_client_is_given_the_session_s_config_options_and_sets_them_through_the_agent() {
    let (backend, _) = scripted();
    run(backend, async |cx| {
        cx.send_request(initialize()).block_task().await?;
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
            .block_task()
            .await?;
        let current = |options: &[v2::SessionConfigOption]| {
            let option = serde_json::to_value(&options[0]).unwrap();
            assert_eq!(
                option["configId"], "model",
                "v2 names an option's id configId"
            );
            option["currentValue"].clone()
        };
        assert_eq!(current(&session.config_options), "small");
        let set = cx
            .send_request(v2::SetSessionConfigOptionRequest::new(
                session.session_id.clone(),
                "model",
                v2::SessionConfigOptionValue::id("large"),
            ))
            .block_task()
            .await?;
        assert_eq!(current(&set.config_options), "large");
        let refused = cx
            .send_request(v2::SetSessionConfigOptionRequest::new(
                session.session_id.clone(),
                "model",
                v2::SessionConfigOptionValue::id("huge"),
            ))
            .block_task()
            .await
            .expect_err("a value the option does not list");
        assert_eq!(refused.code, acp_adapter::acp::Error::invalid_params().code);
        let resumed = cx
            .send_request(v2::ResumeSessionRequest::new(
                session.session_id,
                v2::AbsolutePath::new("/tmp"),
            ))
            .block_task()
            .await?;
        assert_eq!(current(&resumed.config_options), "large");
        let unknown = cx
            .send_request(v2::SetSessionConfigOptionRequest::new(
                "unknown",
                "model",
                v2::SessionConfigOptionValue::id("large"),
            ))
            .block_task()
            .await;
        assert!(unknown.is_err(), "no session is open under that id");
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn an_acp_host_restores_choices_and_accepted_keys_after_reopening_a_session() {
    use acp_adapter::adapter::ext::{CheckpointRequest, RestoreRequest};
    let (backend, _) = scripted();
    let seen = run(backend, async move |cx| {
        let initialized = cx.send_request(initialize()).block_task().await?;
        assert_eq!(initialized.meta.unwrap()["acpAdapter"]["checkpoint"], 1);
        let opened = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?;
        let id = opened.session_id;
        cx.send_request(v2::SetSessionConfigOptionRequest::new(
            id.clone(),
            "model",
            v2::SessionConfigOptionValue::id("large"),
        ))
        .block_task()
        .await?;
        let mut request = prompt(&id, "echo once");
        request.idempotency_key = Some(v2::IdempotencyKey::new("saved-key").unwrap());
        let accepted = cx.send_request(request.clone()).block_task().await?;
        // The next request follows the scripted backend's queued turn end.
        let checkpoint = cx
            .send_request(CheckpointRequest {
                session_id: acp_adapter::acp::v1::schema::SessionId::new(id.0.to_string()),
            })
            .block_task()
            .await?
            .checkpoint;
        cx.send_request(v2::CloseSessionRequest::new(id.clone()))
            .block_task()
            .await?;
        cx.send_request(v2::ResumeSessionRequest::new(id.clone(), "/work"))
            .block_task()
            .await?;
        let restored = cx
            .send_request(RestoreRequest {
                session_id: acp_adapter::acp::v1::schema::SessionId::new(id.0.to_string()),
                checkpoint,
                cwd: None,
            })
            .block_task()
            .await?;
        assert_eq!(
            serde_json::to_value(restored.config_options).unwrap()[0]["currentValue"],
            "large"
        );
        let repeated = cx.send_request(request).block_task().await?;
        assert_eq!(repeated.message_id, accepted.message_id);
        Ok(())
    })
    .await;
    assert_eq!(
        seen.iter()
            .filter(|update| update["sessionUpdate"] == "agent_message_chunk"
                && update["content"]["text"] == "echo: echo once")
            .count(),
        1
    );
}

#[tokio::test]
async fn checkpoints_are_refused_during_a_turn_and_cannot_restore_in_another_folder() {
    use acp_adapter::adapter::ext::{CheckpointRequest, RestoreRequest};
    let (backend, finish) = scripted();
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        let session_id = acp_adapter::acp::v1::schema::SessionId::new(id.0.to_string());
        let saved = cx
            .send_request(CheckpointRequest {
                session_id: session_id.clone(),
            })
            .block_task()
            .await?;
        cx.send_request(prompt(&id, "wait")).block_task().await?;
        assert!(
            cx.send_request(CheckpointRequest {
                session_id: session_id.clone()
            })
            .block_task()
            .await
            .is_err()
        );
        finish.lock().unwrap().as_ref().unwrap().send(()).unwrap();
        cx.send_request(v2::CloseSessionRequest::new(id.clone()))
            .block_task()
            .await?;
        cx.send_request(v2::ResumeSessionRequest::new(id, "/another"))
            .block_task()
            .await?;
        assert!(
            cx.send_request(RestoreRequest {
                session_id,
                checkpoint: saved.checkpoint,
                cwd: None,
            })
            .block_task()
            .await
            .is_err()
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_moved_checkpoint_keeps_the_session_but_not_what_was_allowed_always_in_its_old_folder() {
    use acp_adapter::adapter::ext::{CheckpointRequest, RestoreRequest};
    for (folder, moved_from, asked_again) in [
        ("/another", Some("/work"), true),
        ("/work", Some("/work"), false),
        ("/work", None, false),
    ] {
        let (backend, _) = scripted();
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let asking = asked.clone();
        let ended = Arc::new(tokio::sync::Notify::new());
        let ending = ended.clone();
        let mut running = false;
        let client = Client
            .v2()
            .on_receive_request(
                async move |_request: v2::RequestPermissionRequest, responder, _cx| {
                    asking.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    responder.respond(v2::RequestPermissionResponse::new(
                        v2::RequestPermissionOutcome::Selected(v2::SelectedPermissionOutcome::new(
                            "always",
                        )),
                    ))
                },
                acp_adapter::acp::on_receive_request!(),
            )
            .on_receive_notification(
                async move |notification: v2::UpdateSessionNotification, _cx| {
                    let update = serde_json::to_value(&notification.update).unwrap();
                    // An opening session tells idle too, without a turn.
                    if update["state"] == "running" {
                        running = true;
                    } else if update["state"] == "idle" && std::mem::take(&mut running) {
                        ending.notify_one();
                    }
                    Ok(())
                },
                acp_adapter::acp::on_receive_notification!(),
            )
            .connect_with(Adapter::new(backend), async move |cx| {
                let initialized = cx.send_request(initialize()).block_task().await?;
                assert_eq!(initialized.meta.unwrap()["acpAdapter"]["checkpointMove"], 1);
                let id = cx
                    .send_request(v2::NewSessionRequest::new("/work"))
                    .block_task()
                    .await?
                    .session_id;
                let session_id = acp_adapter::acp::v1::schema::SessionId::new(id.0.to_string());
                cx.send_request(v2::SetSessionConfigOptionRequest::new(
                    id.clone(),
                    "model",
                    "large",
                ))
                .block_task()
                .await?;
                let mut first = prompt(&id, "ask_rule");
                first.idempotency_key = Some(v2::IdempotencyKey::new("before").unwrap());
                let accepted = cx.send_request(first.clone()).block_task().await?;
                ended.notified().await;
                let saved = cx
                    .send_request(CheckpointRequest {
                        session_id: session_id.clone(),
                    })
                    .block_task()
                    .await?;
                cx.send_request(v2::CloseSessionRequest::new(id.clone()))
                    .block_task()
                    .await?;
                cx.send_request(v2::ResumeSessionRequest::new(id.clone(), folder))
                    .block_task()
                    .await?;
                let restored = cx
                    .send_request(RestoreRequest {
                        session_id,
                        checkpoint: saved.checkpoint,
                        cwd: moved_from.map(Into::into),
                    })
                    .block_task()
                    .await?;
                assert_eq!(
                    serde_json::to_value(restored.config_options).unwrap()[0]["currentValue"],
                    "large"
                );
                let repeated = cx.send_request(first).block_task().await?;
                assert_eq!(repeated.message_id, accepted.message_id);
                cx.send_request(prompt(&id, "ask_rule"))
                    .block_task()
                    .await?;
                ended.notified().await;
                Ok(())
            });
        tokio::time::timeout(TIMEOUT, client)
            .await
            .expect("timed out")
            .expect("the connection failed");
        assert_eq!(
            asked.load(std::sync::atomic::Ordering::SeqCst),
            if asked_again { 2 } else { 1 },
            "restored in {folder}, moved from {moved_from:?}"
        );
    }
}

#[tokio::test]
async fn a_move_is_refused_from_a_folder_the_checkpoint_was_not_taken_in_or_from_another_account() {
    use acp_adapter::adapter::ext::{CheckpointRequest, RestoreRequest};
    let (backend, _) = scripted();
    let scope = backend.checkpoint_scope.clone();
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        let session_id = acp_adapter::acp::v1::schema::SessionId::new(id.0.to_string());
        let checkpoint = cx
            .send_request(CheckpointRequest {
                session_id: session_id.clone(),
            })
            .block_task()
            .await?
            .checkpoint;
        cx.send_request(v2::CloseSessionRequest::new(id.clone()))
            .block_task()
            .await?;
        cx.send_request(v2::ResumeSessionRequest::new(id, "/another"))
            .block_task()
            .await?;
        let restore = |cwd: &str| {
            cx.send_request(RestoreRequest {
                session_id: session_id.clone(),
                checkpoint: checkpoint.clone(),
                cwd: Some(cwd.into()),
            })
            .block_task()
        };
        assert!(restore("/another").await.is_err());
        *scope.lock().unwrap() = Some("another-account".into());
        assert!(restore("/work").await.is_err());
        *scope.lock().unwrap() = Some("scripted-account".into());
        restore("/work").await?;
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_backend_whose_conversations_stay_in_their_folder_neither_announces_nor_accepts_a_move() {
    use acp_adapter::adapter::ext::{CheckpointRequest, RestoreRequest};
    let (mut backend, _) = scripted();
    backend.checkpoint_moves = false;
    run(backend, async move |cx| {
        let initialized = cx.send_request(initialize()).block_task().await?;
        let announced = &initialized.meta.unwrap()["acpAdapter"];
        assert_eq!(announced["checkpoint"], 1);
        assert!(announced.get("checkpointMove").is_none());
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        let session_id = acp_adapter::acp::v1::schema::SessionId::new(id.0.to_string());
        let checkpoint = cx
            .send_request(CheckpointRequest {
                session_id: session_id.clone(),
            })
            .block_task()
            .await?
            .checkpoint;
        cx.send_request(v2::CloseSessionRequest::new(id.clone()))
            .block_task()
            .await?;
        cx.send_request(v2::ResumeSessionRequest::new(id, "/another"))
            .block_task()
            .await?;
        assert!(
            cx.send_request(RestoreRequest {
                session_id,
                checkpoint,
                cwd: Some("/work".into()),
            })
            .block_task()
            .await
            .is_err()
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_restoring_session_refuses_new_work_and_closing_it_cancels_restoration() {
    use acp_adapter::adapter::ext::{CheckpointRequest, RestoreRequest};
    let (backend, _) = scripted();
    let behavior = backend.config_behavior.clone();
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        let session_id = acp_adapter::acp::v1::schema::SessionId::new(id.0.clone());
        cx.send_request(v2::SetSessionConfigOptionRequest::new(
            id.clone(),
            "model",
            "large",
        ))
        .block_task()
        .await?;
        let saved = cx
            .send_request(CheckpointRequest {
                session_id: session_id.clone(),
            })
            .block_task()
            .await?;
        cx.send_request(v2::CloseSessionRequest::new(id.clone()))
            .block_task()
            .await?;
        cx.send_request(v2::ResumeSessionRequest::new(id.clone(), "/work"))
            .block_task()
            .await?;
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        *behavior.lock().unwrap() = ConfigBehavior::Wait(entered.clone(), release.clone());
        let restoring = cx.send_request(RestoreRequest {
            session_id: session_id.clone(),
            checkpoint: saved.checkpoint,
            cwd: None,
        });
        entered.notified().await;
        assert!(
            cx.send_request(prompt(&id, "must not run"))
                .block_task()
                .await
                .is_err()
        );
        assert!(
            cx.send_request(v2::SetSessionConfigOptionRequest::new(
                id.clone(),
                "model",
                "small"
            ))
            .block_task()
            .await
            .is_err()
        );
        assert!(
            cx.send_request(CheckpointRequest { session_id })
                .block_task()
                .await
                .is_err()
        );
        cx.send_request(v2::CloseSessionRequest::new(id))
            .block_task()
            .await?;
        assert!(restoring.block_task().await.is_err());
        release.notify_one();
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_backend_that_exits_while_restoring_fails_the_restore_request() {
    use acp_adapter::adapter::ext::{CheckpointRequest, RestoreRequest};
    let (backend, _) = scripted();
    let behavior = backend.config_behavior.clone();
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        let session_id = acp_adapter::acp::v1::schema::SessionId::new(id.0.clone());
        cx.send_request(v2::SetSessionConfigOptionRequest::new(
            id.clone(),
            "model",
            "large",
        ))
        .block_task()
        .await?;
        let saved = cx
            .send_request(CheckpointRequest {
                session_id: session_id.clone(),
            })
            .block_task()
            .await?;
        cx.send_request(v2::CloseSessionRequest::new(id.clone()))
            .block_task()
            .await?;
        cx.send_request(v2::ResumeSessionRequest::new(id, "/work"))
            .block_task()
            .await?;
        *behavior.lock().unwrap() = ConfigBehavior::Exit;
        assert!(
            tokio::time::timeout(
                TIMEOUT,
                cx.send_request(RestoreRequest {
                    session_id,
                    checkpoint: saved.checkpoint,
                    cwd: None,
                })
                .block_task()
            )
            .await
            .expect("the exit must answer the request")
            .is_err()
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn checkpoints_are_optional_and_are_bound_to_the_backend_account_scope() {
    use acp_adapter::adapter::ext::{CheckpointRequest, RestoreRequest};
    let (backend, _) = scripted();
    let scope = backend.checkpoint_scope.clone();
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        let session_id = acp_adapter::acp::v1::schema::SessionId::new(id.0.clone());
        let saved = cx
            .send_request(CheckpointRequest {
                session_id: session_id.clone(),
            })
            .block_task()
            .await?;
        cx.send_request(v2::CloseSessionRequest::new(id.clone()))
            .block_task()
            .await?;
        cx.send_request(v2::ResumeSessionRequest::new(id, "/work"))
            .block_task()
            .await?;
        *scope.lock().unwrap() = Some("another-account".into());
        assert!(
            cx.send_request(RestoreRequest {
                session_id: session_id.clone(),
                checkpoint: saved.checkpoint,
                cwd: None,
            })
            .block_task()
            .await
            .is_err()
        );
        *scope.lock().unwrap() = None;
        assert!(
            cx.send_request(CheckpointRequest { session_id })
                .block_task()
                .await
                .is_err()
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_closed_agents_late_config_reply_cannot_change_a_reopened_session() {
    use acp_adapter::adapter::ext::{CheckpointRequest, RestoreRequest};
    let (backend, _) = scripted();
    let behavior = backend.config_behavior.clone();
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        let session_id = acp_adapter::acp::v1::schema::SessionId::new(id.0.clone());
        cx.send_request(v2::SetSessionConfigOptionRequest::new(
            id.clone(),
            "model",
            "large",
        ))
        .block_task()
        .await?;
        let saved = cx
            .send_request(CheckpointRequest {
                session_id: session_id.clone(),
            })
            .block_task()
            .await?;
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        *behavior.lock().unwrap() = ConfigBehavior::Wait(entered.clone(), release.clone());
        let changing = cx.send_request(v2::SetSessionConfigOptionRequest::new(
            id.clone(),
            "model",
            "small",
        ));
        entered.notified().await;
        cx.send_request(v2::CloseSessionRequest::new(id.clone()))
            .block_task()
            .await?;
        *behavior.lock().unwrap() = ConfigBehavior::Apply;
        cx.send_request(v2::ResumeSessionRequest::new(id.clone(), "/work"))
            .block_task()
            .await?;
        cx.send_request(RestoreRequest {
            session_id,
            checkpoint: saved.checkpoint,
            cwd: None,
        })
        .block_task()
        .await?;
        release.notify_one();
        assert!(
            changing.block_task().await.is_err(),
            "closing cancels unanswered configuration changes"
        );
        let resumed = cx
            .send_request(v2::ResumeSessionRequest::new(id, "/work"))
            .block_task()
            .await?;
        assert_eq!(
            serde_json::to_value(resumed.config_options).unwrap()[0]["currentValue"],
            "large"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_backend_without_a_checkpoint_scope_does_not_advertise_checkpoints() {
    let (backend, _) = scripted();
    *backend.checkpoint_scope.lock().unwrap() = None;
    run(backend, async move |cx| {
        let initialized = cx.send_request(initialize()).block_task().await?;
        assert!(
            initialized.meta.unwrap()["acpAdapter"]
                .get("checkpoint")
                .is_none()
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn every_foreground_state_keeps_the_background_snapshot_and_checkpoints_refuse_live_tasks() {
    use acp_adapter::adapter::ext::CheckpointRequest;
    let (backend, _) = scripted();
    let seen = run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        cx.send_request(prompt(&id, "background"))
            .block_task()
            .await?;
        assert!(
            cx.send_request(acp_adapter::adapter::ext::TuiRequest {
                session_id: acp_adapter::acp::v1::schema::SessionId::new(id.0.clone()),
            })
            .block_task()
            .await
            .is_err()
        );
        assert!(
            cx.send_request(CheckpointRequest {
                session_id: acp_adapter::acp::v1::schema::SessionId::new(id.0.clone())
            })
            .block_task()
            .await
            .is_err()
        );
        cx.send_request(prompt(&id, "another turn"))
            .block_task()
            .await?;
        cx.send_request(prompt(&id, "background_done"))
            .block_task()
            .await?;
        cx.send_request(CheckpointRequest {
            session_id: acp_adapter::acp::v1::schema::SessionId::new(id.0.clone()),
        })
        .block_task()
        .await?;
        Ok(())
    })
    .await;
    let states: Vec<_> = seen
        .iter()
        .filter(|update| update["sessionUpdate"] == "state_update")
        .collect();
    let first = states
        .iter()
        .position(|update| update["background"].is_array())
        .unwrap();
    assert!(
        states[first..]
            .iter()
            .all(|update| update["background"].is_array())
    );
    assert!(
        states[first..]
            .iter()
            .any(|update| update["state"] == "running"
                && update["background"].as_array().unwrap().len() == 1)
    );
    assert!(
        states.last().unwrap()["background"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_runtime_checkpoint_requires_native_history_and_checks_current_work_after_the_query() {
    use acp_adapter::adapter::ext::CheckpointRequest;
    let (backend, _) = scripted();
    let behavior = backend.checkpoint_behavior.clone();
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        let request = CheckpointRequest {
            session_id: acp_adapter::acp::v1::schema::SessionId::new(id.0.to_string()),
        };
        *behavior.lock().unwrap() = CheckpointBehavior::Refuse;
        assert!(cx.send_request(request.clone()).block_task().await.is_err());
        let started = Arc::new(tokio::sync::Notify::new());
        let proceed = Arc::new(tokio::sync::Notify::new());
        *behavior.lock().unwrap() = CheckpointBehavior::Wait(started.clone(), proceed.clone());
        let query = tokio::spawn(cx.send_request(request.clone()).block_task());
        started.notified().await;
        // A slow native-history check must not block prompt delivery.
        cx.send_request(prompt(&id, "wait")).block_task().await?;
        proceed.notify_one();
        assert!(
            query.await.unwrap().is_err(),
            "the session became busy during the check"
        );
        Ok(())
    })
    .await;
}

fn read_context(session: &v2::SessionId) -> acp_adapter::adapter::ext::ContextRequest {
    acp_adapter::adapter::ext::ContextRequest {
        session_id: acp_adapter::acp::v1::schema::SessionId::new(session.0.to_string()),
    }
}

#[tokio::test]
async fn a_v2_client_reads_what_fills_the_context_window_also_during_a_turn() {
    use acp_adapter::context::{ContextBreakdown, ContextItem, ContextPart, PartKind};
    let (mut backend, _) = scripted();
    backend.context = Some(Some(Ok(ContextBreakdown {
        model: None,
        used: 30,
        size: 100,
        parts: vec![
            ContextPart {
                name: "Tools".into(),
                tokens: 30,
                kind: PartKind::Used,
                items: vec![ContextItem {
                    name: "search".into(),
                    source: Some("docs".into()),
                    tokens: 12,
                }],
            },
            ContextPart {
                name: "Kept for compacting".into(),
                tokens: 10,
                kind: PartKind::Reserved,
                items: Vec::new(),
            },
        ],
    })));
    run(backend, async move |cx| {
        let initialized = cx.send_request(initialize()).block_task().await?;
        assert_eq!(
            initialized.meta.unwrap()["acpAdapter"]["contextBreakdown"],
            1
        );
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        cx.send_request(prompt(&id, "hold")).block_task().await?;
        let told = cx.send_request(read_context(&id)).block_task().await?;
        assert_eq!(
            serde_json::to_value(told).unwrap(),
            serde_json::json!({
                "used": 30, "size": 100,
                "parts": [
                    { "name": "Tools", "tokens": 30, "kind": "used",
                      "items": [{ "name": "search", "source": "docs", "tokens": 12 }] },
                    { "name": "Kept for compacting", "tokens": 10, "kind": "reserved" },
                ],
            })
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_context_reading_that_cannot_be_answered_is_an_error_never_a_wait() {
    // An agent that tells none is not asked, and does not say it does.
    run(scripted().0, async move |cx| {
        let initialized = cx.send_request(initialize()).block_task().await?;
        assert!(initialized.meta.unwrap()["acpAdapter"]["contextBreakdown"].is_null());
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        let error = cx
            .send_request(read_context(&id))
            .block_task()
            .await
            .unwrap_err();
        assert_eq!(i32::from(error.code), -32601);
        Ok(())
    })
    .await;
    // The agent's reason reaches the client.
    let (mut backend, _) = scripted();
    backend.context = Some(Some(Err("too old".into())));
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        let error = cx
            .send_request(read_context(&id))
            .block_task()
            .await
            .unwrap_err();
        assert_eq!(error.data, Some("too old".into()));
        Ok(())
    })
    .await;
    // Closing the session answers a reading the agent did not.
    let (mut backend, _) = scripted();
    backend.context = Some(None);
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        let reading = cx.send_request(read_context(&id)).block_task();
        let reading = tokio::spawn(reading);
        // The request is written before the close that follows it.
        tokio::task::yield_now().await;
        cx.send_request(v2::CloseSessionRequest::new(id.clone()))
            .block_task()
            .await?;
        assert!(reading.await.unwrap().is_err());
        assert!(
            cx.send_request(read_context(&id))
                .block_task()
                .await
                .is_err()
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_reading_is_answered_when_a_failed_restoration_ends_its_session() {
    use acp_adapter::adapter::ext::{CheckpointRequest, RestoreRequest};
    let (mut backend, _) = scripted();
    backend.context = Some(None);
    let behavior = backend.config_behavior.clone();
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        let session_id = acp_adapter::acp::v1::schema::SessionId::new(id.0.clone());
        cx.send_request(v2::SetSessionConfigOptionRequest::new(
            id.clone(),
            "model",
            "large",
        ))
        .block_task()
        .await?;
        let saved = cx
            .send_request(CheckpointRequest {
                session_id: session_id.clone(),
            })
            .block_task()
            .await?;
        cx.send_request(v2::CloseSessionRequest::new(id.clone()))
            .block_task()
            .await?;
        cx.send_request(v2::ResumeSessionRequest::new(id.clone(), "/work"))
            .block_task()
            .await?;
        *behavior.lock().unwrap() = ConfigBehavior::Exit;
        let reading = cx.send_request(read_context(&id));
        let restoring = cx.send_request(RestoreRequest {
            session_id,
            checkpoint: saved.checkpoint,
            cwd: None,
        });
        assert!(restoring.block_task().await.is_err());
        assert!(
            tokio::time::timeout(TIMEOUT, reading.block_task())
                .await
                .expect("the reading is answered")
                .is_err()
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn idle_queries_need_no_native_history_and_observe_accepted_work() {
    use acp_adapter::adapter::ext::{CheckpointRequest, IdleRequest};
    for scope in [None, Some("test".to_string())] {
        let (backend, finish) = scripted();
        *backend.checkpoint_scope.lock().unwrap() = scope;
        *backend.checkpoint_behavior.lock().unwrap() = CheckpointBehavior::Refuse;
        run(backend, async move |cx| {
            let initialized = cx.send_request(initialize()).block_task().await?;
            let id = cx
                .send_request(v2::NewSessionRequest::new("/work"))
                .block_task()
                .await?
                .session_id;
            let native = acp_adapter::acp::v1::schema::SessionId::new(id.0.to_string());
            assert!(
                cx.send_request(CheckpointRequest {
                    session_id: native.clone()
                })
                .block_task()
                .await
                .is_err()
            );
            let query = IdleRequest { session_id: native };
            let first = cx.send_request(query.clone()).block_task().await?;
            assert_eq!(
                serde_json::to_value(first).unwrap(),
                serde_json::json!({"idle":true})
            );
            assert_eq!(initialized.meta.unwrap()["acpAdapter"]["idle"], 1);
            cx.send_request(prompt(&id, "wait")).block_task().await?;
            assert!(!cx.send_request(query.clone()).block_task().await?.idle);
            finish.lock().unwrap().as_ref().unwrap().send(()).unwrap();
            tokio::time::timeout(TIMEOUT, async {
                loop {
                    if cx.send_request(query.clone()).block_task().await?.idle {
                        return Ok::<(), acp_adapter::acp::Error>(());
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap()?;
            cx.send_request(v2::CloseSessionRequest::new(id))
                .block_task()
                .await?;
            assert!(cx.send_request(query).block_task().await.is_err());
            Ok(())
        })
        .await;
    }
}

#[tokio::test]
async fn native_tui_commands_are_private_optional_and_require_retained_idle_sessions() {
    use acp_adapter::adapter::ext::TuiRequest;
    let (backend, _) = scripted();
    let behavior = backend.checkpoint_behavior.clone();
    let seen = run(backend, async move |cx| {
        let initialized = cx.send_request(initialize()).block_task().await?;
        assert_eq!(initialized.meta.unwrap()["acpAdapter"]["tui"], 1);
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        let request = TuiRequest {
            session_id: acp_adapter::acp::v1::schema::SessionId::new(id.0.to_string()),
        };
        let command = cx
            .send_request(request.clone())
            .block_task()
            .await?
            .terminal;
        assert_eq!(command.command, "native-agent");
        assert_eq!(command.args, ["resume", id.0.as_ref()]);
        assert_eq!(command.cwd.unwrap(), std::path::Path::new("/work"));
        *behavior.lock().unwrap() = CheckpointBehavior::Refuse;
        assert!(cx.send_request(request.clone()).block_task().await.is_err());
        *behavior.lock().unwrap() = CheckpointBehavior::Ready;
        cx.send_request(prompt(&id, "wait")).block_task().await?;
        assert!(cx.send_request(request).block_task().await.is_err());
        assert!(
            cx.send_request(TuiRequest {
                session_id: acp_adapter::acp::v1::schema::SessionId::new("missing")
            })
            .block_task()
            .await
            .is_err()
        );
        Ok(())
    })
    .await;
    assert!(
        !serde_json::to_string(&seen)
            .unwrap()
            .contains("native-agent")
    );
    let (backend, _) = scripted();
    *backend.checkpoint_scope.lock().unwrap() = None;
    run(backend, async move |cx| {
        let meta = cx
            .send_request(initialize())
            .block_task()
            .await?
            .meta
            .unwrap();
        assert!(meta["acpAdapter"].get("tui").is_none());
        assert!(
            cx.send_request(TuiRequest {
                session_id: acp_adapter::acp::v1::schema::SessionId::new("missing")
            })
            .block_task()
            .await
            .is_err()
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn native_tui_preparation_refuses_work_started_during_the_history_check() {
    use acp_adapter::adapter::ext::TuiRequest;
    let (backend, _) = scripted();
    let behavior = backend.checkpoint_behavior.clone();
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        let started = Arc::new(tokio::sync::Notify::new());
        let proceed = Arc::new(tokio::sync::Notify::new());
        *behavior.lock().unwrap() = CheckpointBehavior::Wait(started.clone(), proceed.clone());
        let query = tokio::spawn(
            cx.send_request(TuiRequest {
                session_id: acp_adapter::acp::v1::schema::SessionId::new(id.0.to_string()),
            })
            .block_task(),
        );
        started.notified().await;
        cx.send_request(prompt(&id, "wait")).block_task().await?;
        proceed.notify_one();
        assert!(query.await.unwrap().is_err());
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn closing_a_session_cancels_its_native_tui_preparation() {
    use acp_adapter::adapter::ext::TuiRequest;
    let (backend, _) = scripted();
    let behavior = backend.checkpoint_behavior.clone();
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        let started = Arc::new(tokio::sync::Notify::new());
        let proceed = Arc::new(tokio::sync::Notify::new());
        *behavior.lock().unwrap() = CheckpointBehavior::Wait(started.clone(), proceed.clone());
        let query = tokio::spawn(
            cx.send_request(TuiRequest {
                session_id: acp_adapter::acp::v1::schema::SessionId::new(id.0.to_string()),
            })
            .block_task(),
        );
        started.notified().await;
        cx.send_request(v2::CloseSessionRequest::new(id.clone()))
            .block_task()
            .await?;
        cx.send_request(v2::ResumeSessionRequest::new(id, "/work"))
            .block_task()
            .await?;
        proceed.notify_one();
        assert!(
            tokio::time::timeout(Duration::from_secs(1), query)
                .await
                .unwrap()
                .unwrap()
                .is_err()
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn closing_a_session_cancels_its_native_history_check_before_reopening_the_same_id() {
    use acp_adapter::adapter::ext::CheckpointRequest;
    let (backend, _) = scripted();
    let behavior = backend.checkpoint_behavior.clone();
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        let started = Arc::new(tokio::sync::Notify::new());
        let proceed = Arc::new(tokio::sync::Notify::new());
        *behavior.lock().unwrap() = CheckpointBehavior::Wait(started.clone(), proceed.clone());
        let query = tokio::spawn(
            cx.send_request(CheckpointRequest {
                session_id: acp_adapter::acp::v1::schema::SessionId::new(id.0.to_string()),
            })
            .block_task(),
        );
        started.notified().await;
        cx.send_request(v2::CloseSessionRequest::new(id.clone()))
            .block_task()
            .await?;
        cx.send_request(v2::ResumeSessionRequest::new(id, "/work"))
            .block_task()
            .await?;
        proceed.notify_one();
        assert!(
            tokio::time::timeout(Duration::from_secs(1), query)
                .await
                .unwrap()
                .unwrap()
                .is_err()
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn restoration_waits_for_initial_configuration_before_deciding_a_saved_choice_is_unsupported()
{
    use acp_adapter::adapter::ext::{CheckpointRequest, RestoreRequest};
    let (backend, _) = scripted();
    let configuration = backend.configuration.clone();
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        let saved = cx
            .send_request(CheckpointRequest {
                session_id: acp_adapter::acp::v1::schema::SessionId::new(id.0.to_string()),
            })
            .block_task()
            .await?
            .checkpoint;
        cx.send_request(v2::CloseSessionRequest::new(id.clone()))
            .block_task()
            .await?;
        let started = Arc::new(tokio::sync::Notify::new());
        let proceed = Arc::new(tokio::sync::Notify::new());
        *configuration.lock().unwrap() = Some((started.clone(), proceed.clone()));
        cx.send_request(v2::ResumeSessionRequest::new(id.clone(), "/work"))
            .block_task()
            .await?;
        started.notified().await;
        let mut restoring = Box::pin(
            cx.send_request(RestoreRequest {
                session_id: acp_adapter::acp::v1::schema::SessionId::new(id.0.to_string()),
                checkpoint: saved,
                cwd: None,
            })
            .block_task(),
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut restoring)
                .await
                .is_err(),
            "restore must wait for native metadata"
        );
        let refused = cx
            .send_request(v2::SetSessionConfigOptionRequest::new(
                id,
                "model",
                v2::SessionConfigOptionValue::id("large"),
            ))
            .block_task()
            .await
            .unwrap_err();
        assert!(
            refused
                .data
                .as_ref()
                .is_some_and(|data| data.to_string().contains("restoring"))
        );
        proceed.notify_one();
        restoring.await?;
        Ok(())
    })
    .await;
}

#[cfg(feature = "session-options")]
#[tokio::test]
async fn initial_setup_fails_promptly_if_the_agent_exits_before_reporting_its_options() {
    let (mut backend, _) = scripted();
    backend.offers_options = true;
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *backend.configuration.lock().unwrap() = Some((entered.clone(), release.clone()));
    *backend.config_behavior.lock().unwrap() = ConfigBehavior::Exit;
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let request = v2::NewSessionRequest::new("/work").config_options(vec![
            v2::InitialSessionConfigOption::new("model", v2::SessionConfigOptionValue::id("large")),
        ]);
        let mut setup = Box::pin(cx.send_request(request).block_task());
        tokio::select! {
            _ = entered.notified() => {},
            result = &mut setup => panic!("setup answered before native options: {result:?}"),
        }
        release.notify_one();
        let error = tokio::time::timeout(Duration::from_secs(1), setup)
            .await
            .expect("native exit fails setup promptly")
            .unwrap_err();
        assert!(serde_json::to_string(&error).unwrap().contains("exited"));
        Ok(())
    })
    .await;
}

#[cfg(feature = "session-options")]
#[tokio::test]
async fn cancelling_an_options_query_drops_its_work_before_the_deadline() {
    let (mut backend, _) = scripted();
    backend.offers_options = true;
    let entered = Arc::new(tokio::sync::Notify::new());
    backend.option_wait = Some(entered.clone());
    let count = backend.stalled.clone();
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let query = cx.send_request(v2::SessionOptionsRequest::new("/work"));
        let cancellation = query.cancellation_handle();
        let mut query = Box::pin(query.block_task());
        tokio::select! {
            _ = entered.notified() => {},
            result = &mut query => panic!("query answered early: {result:?}"),
        }
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
        cancellation.cancel()?;
        let error = tokio::time::timeout(Duration::from_secs(1), query)
            .await
            .expect("query cancellation releases work")
            .unwrap_err();
        assert_eq!(i32::from(error.code), -32800);
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 0);
        Ok(())
    })
    .await;
}

#[cfg(feature = "session-options")]
#[tokio::test]
async fn cancelling_an_active_turn_still_works_during_resume_initial_configuration() {
    let (mut backend, _) = scripted();
    backend.offers_options = true;
    let interrupted = backend.interrupted.clone();
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *backend.config_behavior.lock().unwrap() =
        ConfigBehavior::Wait(entered.clone(), release.clone());
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        cx.send_request(prompt(&id, "hold")).block_task().await?;
        let request = v2::ResumeSessionRequest::new(id.clone(), "/work").config_options(vec![
            v2::InitialSessionConfigOption::new("model", v2::SessionConfigOptionValue::id("large")),
        ]);
        let mut setup = Box::pin(cx.send_request(request).block_task());
        tokio::select! {
            _ = entered.notified() => {},
            result = &mut setup => panic!("setup answered early: {result:?}"),
        }
        cx.send_notification(v2::CancelSessionNotification::new(id))?;
        release.notify_one();
        setup.await?;
        tokio::time::timeout(Duration::from_secs(1), interrupted.notified())
            .await
            .expect("cancel reaches existing turn");
        Ok(())
    })
    .await;
}

#[cfg(feature = "session-options")]
#[tokio::test]
async fn many_stale_initial_values_do_not_recurse_on_the_actors_stack() {
    let (mut backend, _) = scripted();
    backend.offers_options = true;
    run(backend, async |cx| {
        cx.send_request(initialize()).block_task().await?;
        let values = (0..10_000)
            .map(|index| {
                v2::InitialSessionConfigOption::new(
                    format!("retired-{index}"),
                    v2::SessionConfigOptionValue::id("old"),
                )
            })
            .collect::<Vec<_>>();
        let started = cx
            .send_request(v2::NewSessionRequest::new("/work").config_options(values))
            .block_task()
            .await?;
        assert_eq!(
            serde_json::to_value(started).unwrap()["configOptions"][0]["currentValue"],
            "small"
        );
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn an_update_only_v2_carries_is_told_and_replayed() {
    let (backend, _) = scripted();
    let seen = run(backend, async |cx| {
        cx.send_request(initialize()).block_task().await?;
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
            .block_task()
            .await?;
        cx.send_request(prompt(&session.session_id, "timed"))
            .block_task()
            .await?;
        cx.send_request(resume(
            &session.session_id,
            Some(serde_json::json!({ "type": "start" })),
        ))
        .block_task()
        .await?;
        Ok(())
    })
    .await;
    let timed: Vec<&Value> = seen
        .iter()
        .filter(|update| update["sessionUpdate"] == "agent_message")
        .collect();
    assert_eq!(timed.len(), 2, "told, then replayed: {seen:#?}");
    assert!(
        timed
            .iter()
            .all(|update| update["_meta"]["acpAdapter"]["at"] == 1),
        "{seen:#?}"
    );
}

/// Runs each of `prompts` in a new session, waits for their turns to end,
/// resumes the session from the start, and gives what the replay told.
async fn replay_after(backend: Scripted, prompts: &'static [&'static str]) -> Vec<Value> {
    let live = Seen::default();
    let told = Arc::new(Mutex::new(0));
    let resumed = told.clone();
    let seen = run_seeing(backend, live.clone(), async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
            .block_task()
            .await?;
        for text in prompts {
            cx.send_request(prompt(&session.session_id, text))
                .block_task()
                .await?;
        }
        let idle = acp_adapter::adapter::ext::IdleRequest {
            session_id: acp_adapter::acp::v1::schema::SessionId::new(
                session.session_id.0.to_string(),
            ),
        };
        while !cx.send_request(idle.clone()).block_task().await?.idle {
            tokio::task::yield_now().await;
        }
        *resumed.lock().unwrap() = live.lock().unwrap().len();
        cx.send_request(resume(
            &session.session_id,
            Some(serde_json::json!({ "type": "start" })),
        ))
        .block_task()
        .await?;
        Ok(())
    })
    .await;
    let start = *told.lock().unwrap();
    let end = start
        + seen[start..]
            .iter()
            .position(|update| update["sessionUpdate"] == "replay_complete")
            .expect("the replay completes");
    seen[start..end].to_vec()
}

/// The `state_update`s among `updates`: each state and its stop reason.
fn states(updates: &[Value]) -> Vec<(String, String)> {
    updates
        .iter()
        .filter(|update| update["sessionUpdate"] == "state_update")
        .map(|update| {
            (
                update["state"].as_str().unwrap_or_default().to_string(),
                update["stopReason"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            )
        })
        .collect()
}

fn state(state: &str, stop: &str) -> (String, String) {
    (state.to_string(), stop.to_string())
}

#[tokio::test]
async fn a_resumed_session_replays_where_each_turn_began_and_ended() {
    let (backend, _) = scripted();
    let replayed = replay_after(backend, &["hello", "again"]).await;
    assert_eq!(
        states(&replayed),
        [
            state("running", ""),
            state("idle", "end_turn"),
            state("running", ""),
            state("idle", "end_turn"),
        ],
        "{replayed:#?}"
    );
    let first_echo = replayed
        .iter()
        .position(|update| update["content"]["text"] == "echo: hello")
        .expect("the first answer is replayed");
    assert_eq!(
        replayed[..first_echo]
            .iter()
            .filter(|update| update["state"] == "running")
            .count(),
        1
    );
    for bound in replayed
        .iter()
        .filter(|update| update["sessionUpdate"] == "state_update")
    {
        assert!(bound["_meta"]["acpAdapter"]["at"].is_u64(), "{bound:#}");
    }
}

#[tokio::test]
async fn a_replayed_state_update_carries_no_live_background() {
    let (backend, _) = scripted();
    let replayed = replay_after(backend, &["background", "background_done"]).await;
    let bounds: Vec<&Value> = replayed
        .iter()
        .filter(|update| update["sessionUpdate"] == "state_update")
        .collect();
    assert_eq!(bounds.len(), 4, "{replayed:#?}");
    assert!(
        bounds.iter().all(|bound| bound.get("background").is_none()),
        "{replayed:#?}"
    );
}

#[tokio::test]
async fn a_v2_client_is_told_the_adapter_replays_turns() {
    let (backend, _) = scripted();
    run(backend, async |cx| {
        let initialized = cx.send_request(initialize()).block_task().await?;
        assert_eq!(initialized.meta.unwrap()["acpAdapter"]["turns"], 1);
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_taken_prompt_says_when_it_was_taken() {
    let (backend, _) = scripted();
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    };
    let before = now();
    let seen = run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
            .block_task()
            .await?;
        cx.send_request(prompt(&session.session_id, "hi"))
            .block_task()
            .await?;
        cx.send_request(v2::CloseSessionRequest::new(session.session_id))
            .block_task()
            .await?;
        Ok(())
    })
    .await;
    let after = now();
    let inserted = seen
        .iter()
        .find(|update| update["sessionUpdate"] == "user_message")
        .expect("the prompt is told as inserted");
    let at = inserted["_meta"]["acpAdapter"]["at"]
        .as_u64()
        .expect("when it was taken");
    assert!((before..=after).contains(&at), "{at} in {before}..={after}");
}

/// An `initialize` from a client that offers the prompts the agent suggests.
#[cfg(feature = "prompt-suggestions")]
fn initialize_suggesting() -> v2::InitializeRequest {
    let mut request = serde_json::to_value(initialize()).unwrap();
    request["capabilities"]["session"]["promptSuggestions"] = serde_json::json!({});
    serde_json::from_value(request).unwrap()
}

/// The suggestion lists among `updates`, each by its prompts' text.
#[cfg(feature = "prompt-suggestions")]
fn suggestion_lists(updates: &[Value]) -> Vec<Vec<String>> {
    updates
        .iter()
        .filter(|update| update["sessionUpdate"] == "prompt_suggestions_update")
        .map(|update| {
            update["suggestions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|suggestion| {
                    suggestion["prompt"][0]["text"]
                        .as_str()
                        .unwrap()
                        .to_string()
                })
                .collect()
        })
        .collect()
}

#[cfg(feature = "prompt-suggestions")]
#[tokio::test]
async fn the_agent_is_asked_for_prompt_suggestions_only_for_a_client_that_offers_them() {
    for offered in [false, true] {
        let (backend, _) = scripted();
        let suggesting = backend.suggesting.clone();
        run(backend, async move |cx| {
            let initialize = if offered {
                initialize_suggesting()
            } else {
                initialize()
            };
            cx.send_request(initialize).block_task().await?;
            cx.send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
                .block_task()
                .await?;
            Ok(())
        })
        .await;
        assert_eq!(*suggesting.lock().unwrap(), [offered]);
    }
}

#[cfg(feature = "prompt-suggestions")]
#[tokio::test]
async fn a_suggested_prompt_is_offered_until_the_next_prompt_and_never_replayed() {
    let (backend, _) = scripted();
    let live = Seen::default();
    let told = Arc::new(Mutex::new(0));
    let resumed = told.clone();
    let seen = run_seeing(backend, live.clone(), async move |cx| {
        cx.send_request(initialize_suggesting())
            .block_task()
            .await?;
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
            .block_task()
            .await?;
        cx.send_request(prompt(&session.session_id, "suggest"))
            .block_task()
            .await?;
        while suggestion_lists(&live.lock().unwrap()).is_empty() {
            tokio::task::yield_now().await;
        }
        cx.send_request(prompt(&session.session_id, "hi"))
            .block_task()
            .await?;
        let idle = acp_adapter::adapter::ext::IdleRequest {
            session_id: acp_adapter::acp::v1::schema::SessionId::new(
                session.session_id.0.to_string(),
            ),
        };
        while !cx.send_request(idle.clone()).block_task().await?.idle {
            tokio::task::yield_now().await;
        }
        *resumed.lock().unwrap() = live.lock().unwrap().len();
        cx.send_request(resume(
            &session.session_id,
            Some(serde_json::json!({ "type": "start" })),
        ))
        .block_task()
        .await?;
        Ok(())
    })
    .await;
    let start = *told.lock().unwrap();
    assert_eq!(
        suggestion_lists(&seen[..start]),
        [vec!["what next".to_string()], Vec::new()],
        "offered, then withdrawn by the next prompt: {seen:#?}"
    );
    assert_eq!(
        suggestion_lists(&seen[start..]),
        Vec::<Vec<String>>::new(),
        "a resume replays no suggestion"
    );
}

#[tokio::test]
async fn a_prompt_s_context_is_read_and_one_not_a_list_of_text_is_rejected_as_invalid() {
    let (backend, _) = scripted();
    run(backend, async |cx| {
        let initialized = cx.send_request(initialize()).block_task().await?;
        assert!(
            initialized.meta.unwrap()["acpAdapter"]
                .get("context")
                .is_none(),
            "an agent that takes no context is not said to"
        );
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        let meta = |context: Value| -> v2::Meta {
            serde_json::from_value(serde_json::json!({ "acpAdapter": { "context": context } }))
                .unwrap()
        };
        let error = cx
            .send_request(prompt(&id, "hi").meta(meta(serde_json::json!([7]))))
            .block_task()
            .await
            .unwrap_err();
        assert_eq!(i32::from(error.code), -32602);
        cx.send_request(prompt(&id, "hi").meta(meta(serde_json::json!(["Plan first."]))))
            .block_task()
            .await?;
        Ok(())
    })
    .await;
}

fn ask_mcp(session: &v2::SessionId) -> acp_adapter::adapter::ext::McpRequest {
    serde_json::from_value(serde_json::json!({ "sessionId": session })).unwrap()
}

fn change_mcp(
    session: &v2::SessionId,
    mut change: serde_json::Value,
) -> acp_adapter::adapter::ext::McpChangeRequest {
    change["sessionId"] = serde_json::json!(session);
    serde_json::from_value(change).unwrap()
}

#[tokio::test]
async fn a_v2_client_sees_and_changes_the_mcp_servers_also_during_a_turn() {
    use acp_adapter::mcp::{McpAction, McpServerState, McpStatus};
    let (mut backend, _) = scripted();
    backend.mcp = Some(Some(vec![McpServerState {
        name: "docs".into(),
        status: McpStatus::NeedsSignIn,
        error: None,
        scope: Some("user".into()),
        transport: Some("http".into()),
        tools: Vec::new(),
        actions: vec![McpAction::SignIn],
    }]));
    run(backend, async move |cx| {
        let initialized = cx.send_request(initialize()).block_task().await?;
        assert_eq!(initialized.meta.unwrap()["acpAdapter"]["mcp"], 1);
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        cx.send_request(prompt(&id, "hold")).block_task().await?;
        let told = cx.send_request(ask_mcp(&id)).block_task().await?;
        assert_eq!(
            serde_json::to_value(told).unwrap(),
            serde_json::json!({ "servers": [{
                "name": "docs", "status": "needs_sign_in", "scope": "user",
                "transport": "http", "actions": ["sign_in"],
            }] })
        );
        for (change, given) in [
            (serde_json::json!({ "action": "sign_in" }), "SignIn"),
            (
                serde_json::json!({ "action": "finish_sign_in", "callbackUrl": "http://l/?code=c" }),
                "FinishSignIn { callback_url: \"http://l/?code=c\" }",
            ),
        ] {
            let mut change = change;
            change["server"] = "docs".into();
            let changed = cx.send_request(change_mcp(&id, change)).block_task().await?;
            assert_eq!(
                serde_json::to_value(changed).unwrap(),
                serde_json::json!({ "signInUrl": format!("docs: {given}") })
            );
        }
        let refused = cx
            .send_request(change_mcp(
                &id,
                serde_json::json!({ "server": "gone", "action": "enable" }),
            ))
            .block_task()
            .await
            .unwrap_err();
        assert_eq!(refused.data, Some("Server not found: gone".into()));
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn an_mcp_request_that_cannot_be_answered_is_an_error_never_a_wait() {
    // An agent that manages none is not asked, and does not say it does.
    run(scripted().0, async move |cx| {
        let initialized = cx.send_request(initialize()).block_task().await?;
        assert!(initialized.meta.unwrap()["acpAdapter"]["mcp"].is_null());
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        let error = cx
            .send_request(ask_mcp(&id))
            .block_task()
            .await
            .unwrap_err();
        assert_eq!(i32::from(error.code), -32601);
        Ok(())
    })
    .await;
    // Closing the session answers a request the agent did not.
    let (mut backend, _) = scripted();
    backend.mcp = Some(None);
    run(backend, async move |cx| {
        cx.send_request(initialize()).block_task().await?;
        let id = cx
            .send_request(v2::NewSessionRequest::new("/work"))
            .block_task()
            .await?
            .session_id;
        let asking = tokio::spawn(cx.send_request(ask_mcp(&id)).block_task());
        // The request is written before the close that follows it.
        tokio::task::yield_now().await;
        cx.send_request(v2::CloseSessionRequest::new(id.clone()))
            .block_task()
            .await?;
        assert!(asking.await.unwrap().is_err());
        assert!(cx.send_request(ask_mcp(&id)).block_task().await.is_err());
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn a_v2_client_is_told_what_the_agent_is_doing_live_and_never_on_replay() {
    use acp_adapter::adapter::ext::ActivityNotification;
    let (backend, _) = scripted();
    let seen = Seen::default();
    let (updates, activities) = (seen.clone(), seen.clone());
    let client = Client
        .v2()
        .on_receive_notification(
            async move |notification: v2::UpdateSessionNotification, _cx| {
                let update = serde_json::to_value(&notification.update).unwrap();
                if update["state"] == "idle" {
                    updates.lock().unwrap().push("idle".into());
                }
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .on_receive_notification(
            async move |notification: ActivityNotification, _cx| {
                let activity = serde_json::to_value(&notification.activity).unwrap();
                activities.lock().unwrap().push(activity);
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .connect_with(Adapter::new(backend), {
            let seen = seen.clone();
            async move |cx| {
                cx.send_request(initialize()).block_task().await?;
                let session = cx
                    .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/tmp")))
                    .block_task()
                    .await?
                    .session_id;
                // The session said it was idle as it opened.
                while seen.lock().unwrap().is_empty() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                seen.lock().unwrap().clear();
                cx.send_request(prompt(&session, "think"))
                    .block_task()
                    .await?;
                while seen.lock().unwrap().last() != Some(&"idle".into()) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                assert_eq!(
                    *seen.lock().unwrap(),
                    [
                        serde_json::json!({ "type": "thinking", "startedAt": 5 }),
                        Value::Null,
                        "idle".into(),
                    ]
                );
                seen.lock().unwrap().clear();
                cx.send_request(resume(
                    &session,
                    Some(serde_json::json!({ "type": "start" })),
                ))
                .block_task()
                .await?;
                Ok(())
            }
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    let replayed = seen.lock().unwrap().clone();
    assert!(
        replayed.iter().all(|seen| seen == "idle"),
        "the replay tells no activity: {replayed:?}"
    );
}
