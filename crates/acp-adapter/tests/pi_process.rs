//! The adapter driving a stand-in for Pi's RPC mode (`fixtures/pi/fake-pi`)
//! over pipes, as an in-process ACP client sees it.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_adapter::acp::Client;
use acp_adapter::acp::schema::ProtocolVersion;
use acp_adapter::acp::v1::schema::{
    CancelNotification, ContentBlock, InitializeRequest, NewSessionRequest, PromptRequest,
    ResourceLink, SessionNotification, SessionUpdate, StopReason,
};
use acp_adapter::pi::{PiConfig, adapter};

const TIMEOUT: Duration = Duration::from_secs(20);

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/pi")
        .join(name)
}

fn config(log: &Path, sessions: &Path) -> PiConfig {
    let mut config = PiConfig::new();
    config.program = fixture("fake-pi");
    config.session_dir = Some(sessions.to_path_buf());
    config.args = vec!["--log".into(), log.as_os_str().to_owned()];
    config
}

/// What the client was told: the text of every message, the user's and the
/// agent's, in order.
type Told = Arc<Mutex<Vec<String>>>;

/// A client that keeps what it was told in `told`. A macro, as the
/// client's builder type cannot be named.
macro_rules! client {
    ($told:expr) => {{
        let seen = $told.clone();
        Client.v1().on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                let text = match notification.update {
                    SessionUpdate::AgentMessageChunk(chunk)
                    | SessionUpdate::UserMessageChunk(chunk) => match chunk.content {
                        ContentBlock::Text(text) => Some(text.text),
                        _ => None,
                    },
                    _ => None,
                };
                seen.lock().unwrap().extend(text);
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
    }};
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_session_is_a_pi_session_of_the_same_id_and_each_prompt_a_run() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("pi.log");
    let told = Told::default();
    let cwd = dir.path().to_path_buf();
    let session = Arc::new(Mutex::new(String::new()));
    let named = session.clone();
    let client = client!(told).connect_with(adapter(config(&log, dir.path())), async move |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let session = cx
            .send_request(NewSessionRequest::new(cwd))
            .block_task()
            .await?;
        *named.lock().unwrap() = session.session_id.0.to_string();
        for text in ["one", "two"] {
            let response = cx
                .send_request(PromptRequest::new(
                    session.session_id.clone(),
                    vec![text.into()],
                ))
                .block_task()
                .await?;
            assert_eq!(response.stop_reason, StopReason::EndTurn);
        }
        Ok(())
    });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    assert_eq!(*told.lock().unwrap(), ["echo: one", "echo: two"]);
    let log = std::fs::read_to_string(&log).unwrap();
    let started: Vec<&str> = log
        .lines()
        .filter(|line| line.contains("--mode rpc"))
        .collect();
    assert_eq!(started.len(), 1, "{log}");
    let session = session.lock().unwrap().clone();
    assert!(
        started[0].contains(&format!("--session-id {session}")),
        "{log}"
    );
    assert_eq!(log.lines().filter(|line| *line == "prompt").count(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn pi_is_given_the_image_a_prompt_links_to_and_the_path_of_a_missing_one() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("pi.log");
    let shot = dir.path().join("shot.png");
    std::fs::write(&shot, b"\x89PNG\r\n\x1a\n").unwrap();
    let gone = dir.path().join("gone.png");
    let link = |path: &Path| {
        ContentBlock::ResourceLink(
            ResourceLink::new("shot.png", format!("file://{}", path.display()))
                .mime_type("image/png".to_string()),
        )
    };
    let prompts = vec![
        vec!["look".into(), link(&shot)],
        vec!["look".into(), link(&gone)],
    ];
    let told = Told::default();
    let cwd = dir.path().to_path_buf();
    let client = client!(told).connect_with(adapter(config(&log, dir.path())), async move |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let session = cx
            .send_request(NewSessionRequest::new(cwd))
            .block_task()
            .await?;
        for prompt in prompts {
            cx.send_request(PromptRequest::new(session.session_id.clone(), prompt))
                .block_task()
                .await?;
        }
        Ok(())
    });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    assert_eq!(
        *told.lock().unwrap(),
        [
            "echo: look [image image/png iVBORw0KGgo=]".to_string(),
            format!("echo: look\n{}", gone.display()),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_prompt_aborts_pi_s_run_and_ends_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("pi.log");
    let cwd = dir.path().to_path_buf();
    let client =
        client!(Told::default()).connect_with(adapter(config(&log, dir.path())), async move |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = cx
                .send_request(NewSessionRequest::new(cwd))
                .block_task()
                .await?;
            let waiting = cx.send_request(PromptRequest::new(
                session.session_id.clone(),
                vec!["wait".into()],
            ));
            cx.send_notification(CancelNotification::new(session.session_id))?;
            assert_eq!(
                waiting.block_task().await?.stop_reason,
                StopReason::Cancelled
            );
            Ok(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    let log = std::fs::read_to_string(&log).unwrap();
    assert!(log.lines().any(|line| line == "abort"), "{log}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_permission_gate_s_question_reaches_the_client_and_its_answer_pi() {
    use acp_adapter::acp::v1::schema::{
        RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
        SelectedPermissionOutcome,
    };
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("pi.log");
    let told = Told::default();
    let cwd = dir.path().to_path_buf();
    let client = client!(told)
        .on_receive_request(
            async move |request: RequestPermissionRequest, responder, _cx| {
                assert_eq!(request.tool_call.fields.title.as_deref(), Some("ls"));
                responder.respond(RequestPermissionResponse::new(
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new("reject")),
                ))
            },
            acp_adapter::acp::on_receive_request!(),
        )
        .connect_with(adapter(config(&log, dir.path())), async move |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = cx
                .send_request(NewSessionRequest::new(cwd))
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
    assert_eq!(*told.lock().unwrap(), ["echo: rejected"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_loaded_session_opens_its_file_replays_its_history_and_is_listed() {
    use acp_adapter::acp::v1::schema::{ListSessionsRequest, LoadSessionRequest};
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("pi.log");
    let sessions = dir.path().join("sessions");
    let folder = sessions.join("--work--");
    std::fs::create_dir_all(&folder).unwrap();
    let cwd = dir.path().to_path_buf();
    let file = folder.join("2026-12-06T00-00-00-000Z_s-old.jsonl");
    let lines = [
        serde_json::json!({ "type": "session", "version": 3, "id": "s-old",
            "timestamp": "2026-12-06T00:00:00.000Z", "cwd": cwd }),
        serde_json::json!({ "type": "message", "id": "a", "parentId": null,
            "timestamp": "2026-12-06T00:00:01.000Z",
            "message": { "role": "user", "content": [{ "type": "text", "text": "before" }] } }),
        serde_json::json!({ "type": "message", "id": "b", "parentId": "a",
            "timestamp": "2026-12-06T00:00:02.000Z",
            "message": { "role": "assistant", "content": [{ "type": "text", "text": "echo: before" }],
                "stopReason": "stop" } }),
    ];
    std::fs::write(
        &file,
        lines
            .iter()
            .map(|line| format!("{line}\n"))
            .collect::<String>(),
    )
    .unwrap();
    let told = Told::default();
    let client = client!(told).connect_with(adapter(config(&log, &sessions)), async move |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let listed = cx
            .send_request(ListSessionsRequest::new().cwd(cwd.clone()))
            .block_task()
            .await?;
        let ids: Vec<String> = listed
            .sessions
            .iter()
            .map(|info| info.session_id.0.to_string())
            .collect();
        assert_eq!(ids, ["s-old"]);
        assert_eq!(listed.sessions[0].title.as_deref(), Some("before"));
        cx.send_request(LoadSessionRequest::new("s-old", cwd.clone()))
            .block_task()
            .await?;
        let response = cx
            .send_request(PromptRequest::new("s-old", vec!["after".into()]))
            .block_task()
            .await?;
        assert_eq!(response.stop_reason, StopReason::EndTurn);
        let missing = cx
            .send_request(LoadSessionRequest::new("s-none", cwd))
            .block_task()
            .await;
        assert!(missing.is_err(), "Pi has no such session");
        Ok(())
    });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    assert_eq!(
        *told.lock().unwrap(),
        ["before", "echo: before", "echo: after"]
    );
    let log = std::fs::read_to_string(&log).unwrap();
    assert!(
        log.contains(&format!("--session {}", file.display())),
        "{log}"
    );
}

#[cfg(feature = "session-fork")]
#[tokio::test(flavor = "multi_thread")]
async fn a_fork_replays_the_session_and_runs_pi_on_a_copy_under_its_own_id() {
    use acp_adapter::acp::v1::schema::ForkSessionRequest;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("pi.log");
    let sessions = dir.path().join("sessions");
    let folder = sessions.join("--work--");
    std::fs::create_dir_all(&folder).unwrap();
    let cwd = dir.path().to_path_buf();
    let file = folder.join("2026-12-06T00-00-00-000Z_s-old.jsonl");
    let recorded = [
        serde_json::json!({ "type": "session", "version": 3, "id": "s-old",
            "timestamp": "2026-12-06T00:00:00.000Z", "cwd": cwd }),
        serde_json::json!({ "type": "message", "id": "a", "parentId": null,
            "timestamp": "2026-12-06T00:00:01.000Z",
            "message": { "role": "user", "content": [{ "type": "text", "text": "before" }] } }),
    ]
    .iter()
    .map(|line| format!("{line}\n"))
    .collect::<String>();
    std::fs::write(&file, &recorded).unwrap();
    let told = Told::default();
    let forked = Arc::new(Mutex::new(String::new()));
    let named = forked.clone();
    let client = client!(told).connect_with(adapter(config(&log, &sessions)), async move |cx| {
        let init = cx
            .send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        assert!(init.agent_capabilities.session_capabilities.fork.is_some());
        let fork = cx
            .send_request(ForkSessionRequest::new("s-old", cwd.clone()))
            .block_task()
            .await?;
        *named.lock().unwrap() = fork.session_id.0.to_string();
        cx.send_request(PromptRequest::new(fork.session_id, vec!["after".into()]))
            .block_task()
            .await?;
        let missing = cx
            .send_request(ForkSessionRequest::new("s-none", cwd))
            .block_task()
            .await;
        assert!(missing.is_err(), "Pi has no such session");
        Ok(())
    });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    let forked = forked.lock().unwrap().clone();
    assert_ne!(forked, "s-old");
    assert_eq!(*told.lock().unwrap(), ["before", "echo: after"]);
    let log = std::fs::read_to_string(&log).unwrap();
    assert!(
        log.contains(&format!("--fork {} --session-id {forked}", file.display())),
        "{log}"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), recorded);
}
