//! A session's standing instructions: what the client asks, and what the
//! adapter hands the backend, whatever the agent.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_adapter::acp::schema::ProtocolVersion;
use acp_adapter::acp::v1::schema::{
    InitializeRequest, LoadSessionRequest, Meta, NewSessionRequest,
};
use acp_adapter::acp::{BoxFuture, Client};
use acp_adapter::adapter::instructions::Placement;
use acp_adapter::adapter::{Adapter, AgentInfo, AgentLink, Backend, Open, Opened};
use serde_json::{Value, json};
use tokio::sync::mpsc;

const TIMEOUT: Duration = Duration::from_secs(10);

/// An agent that opens every session at once and remembers the instructions
/// each was opened with.
#[derive(Clone, Default)]
struct Recording {
    placement: Option<Placement>,
    opened: Arc<Mutex<Vec<Option<String>>>>,
    links: Arc<Mutex<Vec<mpsc::UnboundedSender<acp_adapter::adapter::AgentEvent>>>>,
}

impl Recording {
    fn taking(placement: Placement) -> Self {
        Self {
            placement: Some(placement),
            ..Self::default()
        }
    }
}

impl Backend for Recording {
    fn info(&self) -> AgentInfo {
        AgentInfo {
            name: "recording".into(),
            title: None,
            version: "0".into(),
            load_session: true,
            image: false,
            embedded_context: false,
            auth_methods: Vec::new(),
            logout: false,
            list_sessions: false,
            set_title: false,
            fork_session: false,
            mcp_servers: false,
        }
    }

    fn instructions(&self) -> Option<Placement> {
        self.placement
    }

    fn open(&self, open: Open) -> BoxFuture<'static, Result<Opened, acp_adapter::acp::Error>> {
        self.opened.lock().unwrap().push(open.instructions.clone());
        let (commands, _commanded) = mpsc::unbounded_channel();
        let (events, received) = mpsc::unbounded_channel();
        self.links.lock().unwrap().push(events);
        Box::pin(async move {
            Ok(Opened {
                link: AgentLink {
                    commands,
                    events: received,
                },
                history: Vec::new(),
                prompts: Vec::new(),
                session_id: None,
                config_options: Vec::new(),
            })
        })
    }
}

fn meta(instructions: Value) -> Meta {
    serde_json::from_value(json!({ "acpAdapter": { "instructions": instructions } })).unwrap()
}

async fn v1(
    backend: Recording,
    body: impl AsyncFnOnce(
        acp_adapter::acp::v1::ConnectionTo<acp_adapter::acp::Agent>,
    ) -> Result<(), acp_adapter::acp::Error>
    + Send
    + 'static,
) {
    let client = Client.v1().connect_with(Adapter::new(backend), body);
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
}

#[tokio::test]
async fn initialize_tells_where_an_agent_puts_the_instructions_it_takes() {
    for (placement, told) in [
        (Placement::SystemPrompt, "system_prompt"),
        (Placement::DeveloperMessage, "developer_message"),
    ] {
        v1(Recording::taking(placement), async move |cx| {
            let initialized = cx
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            assert_eq!(
                serde_json::to_value(initialized).unwrap()["_meta"]["acpAdapter"]["instructions"],
                told
            );
            Ok(())
        })
        .await;
    }
}

#[tokio::test]
async fn a_session_s_instructions_reach_the_agent_when_it_is_created_and_loaded() {
    let backend = Recording::taking(Placement::SystemPrompt);
    let opened = backend.opened.clone();
    v1(backend, async |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        cx.send_request(NewSessionRequest::new("/work").meta(meta(json!("Keep a plan."))))
            .block_task()
            .await?;
        cx.send_request(
            LoadSessionRequest::new("loaded", "/work").meta(meta(json!("Keep it current."))),
        )
        .block_task()
        .await?;
        cx.send_request(NewSessionRequest::new("/work"))
            .block_task()
            .await?;
        Ok(())
    })
    .await;
    assert_eq!(
        *opened.lock().unwrap(),
        [
            Some("Keep a plan.".to_string()),
            Some("Keep it current.".to_string()),
            None
        ]
    );
}

#[tokio::test]
async fn null_empty_or_blank_instructions_are_no_instructions() {
    let backend = Recording::taking(Placement::SystemPrompt);
    let opened = backend.opened.clone();
    v1(backend, async |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        for instructions in [json!(null), json!(""), json!(" \n\t")] {
            cx.send_request(NewSessionRequest::new("/work").meta(meta(instructions)))
                .block_task()
                .await?;
        }
        Ok(())
    })
    .await;
    assert_eq!(*opened.lock().unwrap(), [None, None, None]);
}

#[tokio::test]
async fn instructions_that_are_not_text_are_rejected_before_a_session_opens() {
    let backend = Recording::taking(Placement::SystemPrompt);
    let opened = backend.opened.clone();
    v1(backend, async |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        for instructions in [json!(17), json!(["Keep a plan."]), json!({ "text": "x" })] {
            let error = cx
                .send_request(NewSessionRequest::new("/work").meta(meta(instructions)))
                .block_task()
                .await
                .unwrap_err();
            assert_eq!(i32::from(error.code), -32602);
        }
        Ok(())
    })
    .await;
    assert!(opened.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_agent_that_takes_no_instructions_does_not_advertise_them_and_refuses_them() {
    let backend = Recording::default();
    let opened = backend.opened.clone();
    v1(backend, async |cx| {
        let initialized = cx
            .send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        assert!(
            serde_json::to_value(initialized).unwrap()["_meta"]["acpAdapter"]["instructions"]
                .is_null()
        );
        let error = cx
            .send_request(NewSessionRequest::new("/work").meta(meta(json!("Keep a plan."))))
            .block_task()
            .await
            .unwrap_err();
        assert_eq!(i32::from(error.code), -32602);
        cx.send_request(NewSessionRequest::new("/work"))
            .block_task()
            .await?;
        Ok(())
    })
    .await;
    assert_eq!(*opened.lock().unwrap(), [None]);
}

#[cfg(feature = "v2")]
mod v2 {
    use super::*;
    use acp_adapter::acp::v2::schema as v2;

    async fn v2(
        backend: Recording,
        body: impl AsyncFnOnce(
            acp_adapter::acp::v2::ConnectionTo<acp_adapter::acp::Agent>,
        ) -> Result<(), acp_adapter::acp::Error>
        + Send
        + 'static,
    ) {
        let client = Client.v2().connect_with(Adapter::new(backend), body);
        tokio::time::timeout(TIMEOUT, client)
            .await
            .expect("timed out")
            .expect("the connection failed");
    }

    fn initialize() -> v2::InitializeRequest {
        v2::InitializeRequest::new(
            ProtocolVersion::V2,
            v2::Implementation::new("instructions-test", "0"),
        )
    }

    #[tokio::test]
    async fn v2_tells_the_placement_and_hands_instructions_on_creation_and_resumption() {
        let backend = Recording::taking(Placement::DeveloperMessage);
        let opened = backend.opened.clone();
        v2(backend, async |cx| {
            let initialized = cx.send_request(initialize()).block_task().await?;
            assert_eq!(
                serde_json::to_value(initialized).unwrap()["_meta"]["acpAdapter"]["instructions"],
                "developer_message"
            );
            cx.send_request(v2::NewSessionRequest::new("/work").meta(meta(json!("Keep a plan."))))
                .block_task()
                .await?;
            cx.send_request(
                v2::ResumeSessionRequest::new(v2::SessionId::new("earlier"), "/work")
                    .meta(meta(json!("Keep it current."))),
            )
            .block_task()
            .await?;
            Ok(())
        })
        .await;
        assert_eq!(
            *opened.lock().unwrap(),
            [
                Some("Keep a plan.".to_string()),
                Some("Keep it current.".to_string())
            ]
        );
    }

    #[tokio::test]
    async fn an_open_session_keeps_its_instructions_and_refuses_others_on_resumption() {
        let backend = Recording::taking(Placement::SystemPrompt);
        let opened = backend.opened.clone();
        v2(backend, async |cx| {
            cx.send_request(initialize()).block_task().await?;
            let created = cx
                .send_request(v2::NewSessionRequest::new("/work").meta(meta(json!("Keep a plan."))))
                .block_task()
                .await?;
            let id = created.session_id;
            cx.send_request(
                v2::ResumeSessionRequest::new(id.clone(), "/work")
                    .meta(meta(json!("Keep a plan."))),
            )
            .block_task()
            .await?;
            cx.send_request(v2::ResumeSessionRequest::new(id.clone(), "/work"))
                .block_task()
                .await?;
            let error = cx
                .send_request(
                    v2::ResumeSessionRequest::new(id, "/work").meta(meta(json!("Forget it."))),
                )
                .block_task()
                .await
                .unwrap_err();
            assert_eq!(i32::from(error.code), -32602);
            Ok(())
        })
        .await;
        assert_eq!(*opened.lock().unwrap(), [Some("Keep a plan.".to_string())]);
    }

    #[tokio::test]
    async fn a_v2_agent_that_takes_no_instructions_refuses_them() {
        let backend = Recording::default();
        let opened = backend.opened.clone();
        v2(backend, async |cx| {
            let initialized = cx.send_request(initialize()).block_task().await?;
            assert!(
                serde_json::to_value(initialized).unwrap()["_meta"]["acpAdapter"]["instructions"]
                    .is_null()
            );
            let error = cx
                .send_request(v2::NewSessionRequest::new("/work").meta(meta(json!("Keep a plan."))))
                .block_task()
                .await
                .unwrap_err();
            assert_eq!(i32::from(error.code), -32602);
            Ok(())
        })
        .await;
        assert!(opened.lock().unwrap().is_empty());
    }
}
