//! The adapter as an ACP v2 client sees it, in-process, with a scripted
//! agent behind it.
#![cfg(feature = "v2")]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_adapter::acp::schema::ProtocolVersion;
use acp_adapter::acp::v1::schema::{
    ContentBlock, ContentChunk, MessageId, SessionUpdate, StopReason,
};
use acp_adapter::acp::v2::schema as v2;
use acp_adapter::acp::{BoxFuture, Client};
use acp_adapter::adapter::{
    Adapter, AgentCommand, AgentEvent, AgentInfo, AgentLink, Backend, Open, Opened,
};
use serde_json::Value;
use tokio::sync::mpsc;

const TIMEOUT: Duration = Duration::from_secs(10);

/// An agent that takes each prompt at once and answers with its text. A
/// prompt saying "wait" ends its turn only when `finish` is told.
struct Scripted {
    finish: Arc<Mutex<Option<mpsc::UnboundedSender<()>>>>,
    /// The id the agent gives every session it opens, when it names them
    /// itself.
    names: Option<&'static str>,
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
            auth_methods: Vec::new(),
            logout: false,
            list_sessions: true,
            set_title: true,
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
        tokio::spawn(async move {
            while let Some(command) = commanded.recv().await {
                if let AgentCommand::Prompt { id, prompt } = command {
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
                    if text == "wait" {
                        let _ = finished.recv().await;
                    }
                    let _ = events.send(AgentEvent::TurnEnded {
                        stop: StopReason::EndTurn,
                    });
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
                session_id: named,
            })
        })
    }
}

fn scripted() -> (Scripted, Arc<Mutex<Option<mpsc::UnboundedSender<()>>>>) {
    let finish = Arc::new(Mutex::new(None));
    (
        Scripted {
            finish: finish.clone(),
            names: None,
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
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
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
