//! What the client does for the agent on its side — its files and
//! terminals — reaches a backend through the session it opens.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_adapter::acp::v1::schema::{
    InitializeRequest, NewSessionRequest, ReadTextFileRequest, ReadTextFileResponse,
};
use acp_adapter::acp::{BoxFuture, Client};
use acp_adapter::adapter::{Adapter, AgentInfo, AgentLink, Backend, ClientSide, Open, Opened};
use serde_json::json;
use tokio::sync::mpsc;

const TIMEOUT: Duration = Duration::from_secs(10);

/// A backend that keeps the client side each session opens with.
#[derive(Default)]
struct Keeping(Arc<Mutex<Option<ClientSide>>>);

impl Backend for Keeping {
    fn info(&self) -> AgentInfo {
        AgentInfo {
            name: "keeping".into(),
            title: None,
            version: "0".into(),
            load_session: false,
            image: false,
            embedded_context: false,
            auth_methods: Vec::new(),
            logout: false,
            list_sessions: false,
            set_title: false,
            fork_session: false,
            mcp_servers: true,
        }
    }

    fn open(&self, open: Open) -> BoxFuture<'static, Result<Opened, acp_adapter::acp::Error>> {
        *self.0.lock().unwrap() = Some(open.client);
        // No prompt is sent, so the agent's ends of the link go unused.
        let (commands, _) = mpsc::unbounded_channel();
        let (_, received) = mpsc::unbounded_channel();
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

fn initialize(capabilities: serde_json::Value) -> InitializeRequest {
    serde_json::from_value(json!({ "protocolVersion": 1, "clientCapabilities": capabilities }))
        .unwrap()
}

#[tokio::test]
async fn a_v1_client_reads_a_file_for_the_agent_when_it_offered_to() {
    let kept = Arc::new(Mutex::new(None));
    let backend = Keeping(kept.clone());
    let read = Arc::new(Mutex::new(Vec::new()));
    let reads = read.clone();
    let client = Client
        .v1()
        .on_receive_request(
            async move |request: ReadTextFileRequest, responder, _cx| {
                reads.lock().unwrap().push(request.path.clone());
                responder.respond(ReadTextFileResponse::new("fn main() {}"))
            },
            acp_adapter::acp::on_receive_request!(),
        )
        .connect_with(Adapter::new(backend), async |cx| {
            cx.send_request(initialize(json!({
                "fs": { "readTextFile": true, "writeTextFile": false },
                "terminal": true,
            })))
            .block_task()
            .await?;
            cx.send_request(NewSessionRequest::new("/work"))
                .block_task()
                .await?;
            let side = kept.lock().unwrap().clone().expect("opened");
            assert!(side.read_text_file && !side.write_text_file && side.terminal);
            let result = side
                .call(
                    "fs/read_text_file",
                    json!({ "sessionId": "s1", "path": "/work/main.rs" }),
                )
                .await?;
            assert_eq!(result["content"], "fn main() {}");
            let refused = side
                .call(
                    "fs/write_text_file",
                    json!({ "sessionId": "s1", "path": "/work/main.rs", "content": "" }),
                )
                .await;
            assert!(refused.is_err(), "the client did not offer to write");
            Ok(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    assert_eq!(
        *read.lock().unwrap(),
        [std::path::PathBuf::from("/work/main.rs")]
    );
}

#[cfg(feature = "v2")]
#[tokio::test]
async fn a_v2_client_offers_the_agent_neither_files_nor_terminals() {
    use acp_adapter::acp::schema::ProtocolVersion;
    use acp_adapter::acp::v2::schema as v2;
    let kept = Arc::new(Mutex::new(None));
    let backend = Keeping(kept.clone());
    let client = Client.v2().connect_with(Adapter::new(backend), async |cx| {
        cx.send_request(v2::InitializeRequest::new(
            ProtocolVersion::V2,
            v2::Implementation::new("test", "0"),
        ))
        .block_task()
        .await?;
        cx.send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new("/work")))
            .block_task()
            .await?;
        Ok(())
    });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    let side = kept.lock().unwrap().clone().expect("opened");
    assert!(!side.read_text_file && !side.write_text_file && !side.terminal);
}
