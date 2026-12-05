//! `acp-adapter claude` against the real, signed-in Claude Code on `PATH`.
//! Ignored by default, as it makes model calls on the user's account; run it
//! with `cargo test -p acp-adapter-cli --test real_claude -- --ignored`.
#![cfg(unix)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    InitializeRequest, NewSessionRequest, PermissionOptionKind, PromptRequest,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SelectedPermissionOutcome, SessionNotification, SessionUpdate, StopReason,
};
use agent_client_protocol::{AcpAgent, AcpAgentConfig, Client};

#[tokio::test(flavor = "multi_thread")]
#[ignore = "makes model calls with the user's Claude Code"]
async fn a_write_claude_code_asks_permission_for_is_allowed_through_the_client() {
    let dir = tempfile_dir();
    let asked = Arc::new(Mutex::new(Vec::<String>::new()));
    let updates = Arc::new(Mutex::new(Vec::<String>::new()));
    let (asked_seen, updates_seen) = (asked.clone(), updates.clone());
    let agent = AcpAgent::new(
        AcpAgentConfig::new(env!("CARGO_BIN_EXE_acp-adapter")).args([
            "claude",
            "--permission-mode",
            "default",
        ]),
    );
    let cwd = dir.clone();
    let client = Client
        .v1()
        .on_receive_request(
            async move |request: RequestPermissionRequest, responder, _cx| {
                asked_seen
                    .lock()
                    .unwrap()
                    .push(request.tool_call.fields.title.clone().unwrap_or_default());
                let allow = request
                    .options
                    .iter()
                    .find(|option| option.kind == PermissionOptionKind::AllowOnce)
                    .map(|option| option.option_id.clone())
                    .expect("an allow option");
                responder.respond(RequestPermissionResponse::new(
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(allow)),
                ))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                let kind = match notification.update {
                    SessionUpdate::ToolCall(call) => format!("tool_call {}", call.title),
                    SessionUpdate::AgentMessageChunk(_) => "text".into(),
                    other => format!("{other:?}").chars().take(40).collect(),
                };
                updates_seen.lock().unwrap().push(kind);
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .connect_with(agent, async move |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = cx
                .send_request(NewSessionRequest::new(cwd))
                .block_task()
                .await?;
            let response = cx
                .send_request(PromptRequest::new(
                    session.session_id,
                    vec![
                        "Use the Write tool to create hello.txt in the current directory \
                         containing exactly the word hi. Do nothing else."
                            .into(),
                    ],
                ))
                .block_task()
                .await?;
            assert_eq!(response.stop_reason, StopReason::EndTurn);
            Ok(())
        });
    tokio::time::timeout(Duration::from_secs(300), client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    eprintln!("asked: {:?}", asked.lock().unwrap());
    eprintln!("updates: {:?}", updates.lock().unwrap());
    assert!(!asked.lock().unwrap().is_empty(), "Claude Code asked");
    assert_eq!(
        std::fs::read_to_string(dir.join("hello.txt"))
            .unwrap()
            .trim(),
        "hi"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

fn tempfile_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("acp-adapter-real-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}
