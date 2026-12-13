//! `session/fork` as an ACP client sees it, in-process, with a scripted
//! agent behind the adapter that forks sessions or does not.
#![cfg(feature = "session-fork")]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_adapter::acp::schema::ProtocolVersion;
use acp_adapter::acp::v1::schema::{
    ContentBlock, ContentChunk, ForkSessionRequest, InitializeRequest, MessageId, PromptRequest,
    SessionId, SessionNotification, SessionUpdate, StopReason,
};
use acp_adapter::acp::{BoxFuture, Client};
use acp_adapter::adapter::{
    Adapter, AgentCommand, AgentEvent, AgentInfo, AgentLink, Backend, Ending, HistoryEntry, Open,
    Opened,
};
use tokio::sync::mpsc;

const TIMEOUT: Duration = Duration::from_secs(10);

/// What the backend was asked to open: the proposed id, and the session it
/// forks.
type Asked = Arc<Mutex<Vec<(SessionId, Option<SessionId>)>>>;

/// An agent that forks sessions when `forks` says so. A fork starts with a
/// copy of the session's conversation, "earlier" and its answer; each prompt
/// is answered with its text.
struct Forking {
    forks: bool,
    asked: Asked,
}

impl Backend for Forking {
    fn info(&self) -> AgentInfo {
        AgentInfo {
            name: "forking".into(),
            title: None,
            version: "0".into(),
            load_session: true,
            image: false,
            embedded_context: false,
            auth_methods: Vec::new(),
            logout: false,
            list_sessions: false,
            set_title: false,
            fork_session: self.forks,
            mcp_servers: true,
        }
    }

    fn open(&self, open: Open) -> BoxFuture<'static, Result<Opened, acp_adapter::acp::Error>> {
        self.asked
            .lock()
            .unwrap()
            .push((open.session_id.clone(), open.fork.clone()));
        let session = open.session_id.clone();
        let history = match open.fork {
            Some(_) => vec![
                HistoryEntry::TurnBegan { at: Some(5) },
                HistoryEntry::Update {
                    session: session.clone(),
                    update: Box::new(SessionUpdate::UserMessageChunk(
                        ContentChunk::new("earlier".into()).message_id(MessageId::new("m1")),
                    )),
                },
                #[cfg(feature = "v2")]
                HistoryEntry::V2Update {
                    session: session.clone(),
                    update: serde_json::from_value(serde_json::json!({
                        "sessionUpdate": "user_message", "messageId": "m1",
                        "_meta": { "acpAdapter": { "at": 1 } },
                    }))
                    .unwrap(),
                },
                HistoryEntry::Update {
                    session: session.clone(),
                    update: Box::new(SessionUpdate::AgentMessageChunk(
                        ContentChunk::new("copied answer".into()).message_id(MessageId::new("m2")),
                    )),
                },
                HistoryEntry::TurnEnded {
                    ending: Some(Ending::Stopped(StopReason::EndTurn)),
                    at: Some(9),
                },
            ],
            None => Vec::new(),
        };
        let (commands, mut commanded) = mpsc::unbounded_channel::<AgentCommand>();
        let (events, received) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Some(command) = commanded.recv().await {
                if let AgentCommand::Prompt { id, prompt, .. } = command {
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
                history,
                prompts: Vec::new(),
                session_id: None,
                config_options: Vec::new(),
            })
        })
    }
}

fn forking(forks: bool) -> (Forking, Asked) {
    let asked = Asked::default();
    (
        Forking {
            forks,
            asked: asked.clone(),
        },
        asked,
    )
}

/// The text of each message chunk, with the session it was told under.
fn said(updates: &[SessionNotification]) -> Vec<(String, String)> {
    updates
        .iter()
        .filter_map(|notification| match &notification.update {
            SessionUpdate::AgentMessageChunk(chunk) | SessionUpdate::UserMessageChunk(chunk) => {
                match &chunk.content {
                    ContentBlock::Text(text) => {
                        Some((notification.session_id.0.to_string(), text.text.clone()))
                    }
                    _ => None,
                }
            }
            _ => None,
        })
        .collect()
}

async fn run_v1(
    backend: Forking,
    body: impl AsyncFnOnce(
        acp_adapter::acp::v1::ConnectionTo<acp_adapter::acp::Agent>,
    ) -> Result<(), acp_adapter::acp::Error>
    + Send
    + 'static,
) -> Vec<SessionNotification> {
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
        .connect_with(Adapter::new(backend), body);
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    updates.lock().unwrap().clone()
}

#[tokio::test]
async fn a_v1_client_is_told_the_adapter_forks_sessions_only_for_an_agent_that_forks() {
    for forks in [true, false] {
        let (backend, _) = forking(forks);
        run_v1(backend, async move |cx| {
            let init = cx
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let capabilities = serde_json::to_value(&init.agent_capabilities).unwrap();
            assert_eq!(
                capabilities["sessionCapabilities"]["fork"].is_object(),
                forks,
                "{capabilities:#}"
            );
            Ok(())
        })
        .await;
    }
}

#[tokio::test]
async fn a_forked_session_gets_an_id_of_its_own_and_the_copy_s_history() {
    let (backend, asked) = forking(true);
    let forked = Arc::new(Mutex::new(String::new()));
    let named = forked.clone();
    let updates = run_v1(backend, async move |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let response = cx
            .send_request(ForkSessionRequest::new("running-elsewhere", "/work"))
            .block_task()
            .await?;
        *named.lock().unwrap() = response.session_id.0.to_string();
        // A prompt after the fork comes back after the history.
        cx.send_request(PromptRequest::new(
            response.session_id.clone(),
            vec!["go on".into()],
        ))
        .block_task()
        .await?;
        Ok(())
    })
    .await;
    let forked = forked.lock().unwrap().clone();
    assert_ne!(forked, "running-elsewhere");
    assert_eq!(
        *asked.lock().unwrap(),
        [(
            SessionId::new(forked.clone()),
            Some(SessionId::new("running-elsewhere"))
        )]
    );
    assert_eq!(
        said(&updates),
        [
            (forked.clone(), "earlier".to_string()),
            (forked.clone(), "copied answer".to_string()),
            (forked, "echo: go on".to_string()),
        ]
    );
}

#[tokio::test]
async fn an_agent_that_does_not_fork_refuses_session_fork_as_not_found() {
    let (backend, asked) = forking(false);
    run_v1(backend, async |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let refused = cx
            .send_request(ForkSessionRequest::new("s1", "/work"))
            .block_task()
            .await
            .expect_err("refused");
        assert_eq!(
            refused.code,
            acp_adapter::acp::Error::method_not_found().code
        );
        Ok(())
    })
    .await;
    assert!(asked.lock().unwrap().is_empty());
}

#[cfg(feature = "v2")]
mod v2 {
    use super::*;
    use acp_adapter::acp::v2::schema as v2;
    use serde_json::Value;

    async fn run_v2(
        backend: Forking,
        body: impl AsyncFnOnce(
            acp_adapter::acp::v2::ConnectionTo<acp_adapter::acp::Agent>,
        ) -> Result<(), acp_adapter::acp::Error>
        + Send
        + 'static,
    ) -> Vec<(String, Value)> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let saw = seen.clone();
        let client = Client
            .v2()
            .on_receive_notification(
                async move |notification: v2::UpdateSessionNotification, _cx| {
                    saw.lock().unwrap().push((
                        notification.session_id.0.to_string(),
                        serde_json::to_value(&notification.update).unwrap(),
                    ));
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

    fn initialize() -> v2::InitializeRequest {
        v2::InitializeRequest::new(ProtocolVersion::V2, v2::Implementation::new("test", "0"))
    }

    fn fork(session: &str) -> v2::ForkSessionRequest {
        v2::ForkSessionRequest::new(v2::SessionId::new(session), v2::AbsolutePath::new("/work"))
    }

    #[tokio::test]
    async fn a_v2_client_is_told_the_adapter_forks_sessions_only_for_an_agent_that_forks() {
        for forks in [true, false] {
            let (backend, _) = forking(forks);
            run_v2(backend, async move |cx| {
                let init = cx.send_request(initialize()).block_task().await?;
                let capabilities = serde_json::to_value(&init.capabilities).unwrap();
                assert_eq!(
                    capabilities["session"]["fork"].is_object(),
                    forks,
                    "{capabilities:#}"
                );
                Ok(())
            })
            .await;
        }
    }

    #[tokio::test]
    async fn a_forked_session_replays_the_copy_s_history_then_is_told_idle() {
        let (backend, asked) = forking(true);
        let forked = Arc::new(Mutex::new(String::new()));
        let named = forked.clone();
        let seen = run_v2(backend, async move |cx| {
            cx.send_request(initialize()).block_task().await?;
            let response = cx
                .send_request(fork("running-elsewhere"))
                .block_task()
                .await?;
            *named.lock().unwrap() = response.session_id.0.to_string();
            cx.send_request(v2::CloseSessionRequest::new(response.session_id))
                .block_task()
                .await?;
            Ok(())
        })
        .await;
        let forked = forked.lock().unwrap().clone();
        assert_ne!(forked, "running-elsewhere");
        assert_eq!(
            asked.lock().unwrap()[0].1,
            Some(SessionId::new("running-elsewhere"))
        );
        let kinds: Vec<(&str, &str)> = seen
            .iter()
            .map(|(session, update)| {
                (
                    session.as_str(),
                    update["sessionUpdate"].as_str().unwrap_or_default(),
                )
            })
            .collect();
        assert_eq!(
            kinds,
            [
                (forked.as_str(), "state_update"),
                (forked.as_str(), "user_message_chunk"),
                (forked.as_str(), "user_message"),
                (forked.as_str(), "agent_message_chunk"),
                (forked.as_str(), "state_update"),
                (forked.as_str(), "replay_complete"),
                (forked.as_str(), "state_update"),
            ],
            "{seen:#?}"
        );
        assert_eq!(
            seen[0].1,
            serde_json::json!({
                "sessionUpdate": "state_update", "state": "running",
                "_meta": { "acpAdapter": { "at": 5 } },
            })
        );
        assert_eq!(seen[2].1["_meta"]["acpAdapter"]["at"], 1);
        assert_eq!(
            seen[4].1,
            serde_json::json!({
                "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn",
                "_meta": { "acpAdapter": { "at": 9 } },
            })
        );
        assert_eq!(seen[6].1["state"], "idle");
    }

    #[tokio::test]
    async fn an_agent_that_does_not_fork_refuses_session_fork_as_not_found_on_v2() {
        let (backend, asked) = forking(false);
        run_v2(backend, async |cx| {
            cx.send_request(initialize()).block_task().await?;
            let refused = cx
                .send_request(fork("s1"))
                .block_task()
                .await
                .expect_err("refused");
            assert_eq!(
                refused.code,
                acp_adapter::acp::Error::method_not_found().code
            );
            Ok(())
        })
        .await;
        assert!(asked.lock().unwrap().is_empty());
    }
}
