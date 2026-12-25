//! The adapter driving a stand-in for Codex (`fixtures/codex/fake-codex`)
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
use acp_adapter::codex::{CodexConfig, adapter};

const TIMEOUT: Duration = Duration::from_secs(20);

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/codex")
        .join(name)
}

fn config(log: &Path) -> CodexConfig {
    let mut config = CodexConfig::new();
    config.program = fixture("fake-codex");
    config.args = vec!["--log".into(), log.as_os_str().to_owned()];
    config
}

/// Opens a session in `cwd`, runs `body` on it, and gives the agent's words
/// the client was told with the session each was on.
async fn session_with(
    config: CodexConfig,
    cwd: &Path,
    body: impl AsyncFnOnce(
        &acp_adapter::acp::v1::ConnectionTo<acp_adapter::acp::Agent>,
        acp_adapter::acp::v1::schema::SessionId,
    ) -> Result<(), acp_adapter::acp::Error>
    + Send
    + 'static,
) -> Vec<(String, String)> {
    let said = Arc::new(Mutex::new(Vec::new()));
    let seen = said.clone();
    let cwd = cwd.to_path_buf();
    let client = Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                if let SessionUpdate::AgentMessageChunk(chunk) = notification.update
                    && let ContentBlock::Text(text) = chunk.content
                {
                    seen.lock()
                        .unwrap()
                        .push((notification.session_id.0.to_string(), text.text));
                }
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .connect_with(adapter(config), async move |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = cx
                .send_request(NewSessionRequest::new(cwd))
                .block_task()
                .await?;
            body(&cx, session.session_id).await
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    said.lock().unwrap().clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_is_its_codex_thread_and_each_prompt_is_a_turn_of_one_app_server() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("codex.log");
    let said = session_with(config(&log), dir.path(), async |cx, session| {
        assert_eq!(session.0.as_ref(), "thr-fake-1");
        for text in ["one", "two"] {
            let response = cx
                .send_request(PromptRequest::new(session.clone(), vec![text.into()]))
                .block_task()
                .await?;
            assert_eq!(response.stop_reason, StopReason::EndTurn);
        }
        Ok(())
    })
    .await;
    assert_eq!(
        said,
        [
            ("thr-fake-1".to_string(), "echo: one".to_string()),
            ("thr-fake-1".to_string(), "echo: two".to_string()),
        ]
    );
    let log = std::fs::read_to_string(&log).unwrap();
    let starts = log
        .lines()
        .filter(|line| line.ends_with("app-server"))
        .count();
    assert_eq!(starts, 1, "{log}");
    assert_eq!(
        log.lines().filter(|line| *line == "turn/start").count(),
        2,
        "{log}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn codex_is_given_the_image_a_prompt_links_to_by_its_path_and_a_mention_for_a_missing_one() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("codex.log");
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
    let said = session_with(config(&log), dir.path(), async move |cx, session| {
        for prompt in prompts {
            cx.send_request(PromptRequest::new(session.clone(), prompt))
                .block_task()
                .await?;
        }
        Ok(())
    })
    .await;
    let said: Vec<String> = said.into_iter().map(|(_, text)| text).collect();
    assert_eq!(
        said,
        [
            format!("echo: look [localImage {}]", shot.display()),
            format!("echo: look@{}", gone.display()),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_turn_is_interrupted_and_ends_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("codex.log");
    session_with(config(&log), dir.path(), async |cx, session| {
        // The adapter takes the cancel after the prompt, as the client sent
        // them; the interrupt waits for Codex to name the turn.
        let waiting = cx.send_request(PromptRequest::new(session.clone(), vec!["wait".into()]));
        cx.send_notification(CancelNotification::new(session))?;
        let response = waiting.block_task().await?;
        assert_eq!(response.stop_reason, StopReason::Cancelled);
        Ok(())
    })
    .await;
    let log = std::fs::read_to_string(&log).unwrap();
    assert!(log.lines().any(|line| line == "turn/interrupt"), "{log}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_codex_older_than_acp_adapter_drives_is_refused_with_the_release_it_needs() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = CodexConfig::new();
    config.program = fixture("fake-codex-old");
    let cwd = dir.path().to_path_buf();
    let client = Client.v1().connect_with(adapter(config), async move |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let error = cx
            .send_request(NewSessionRequest::new(cwd))
            .block_task()
            .await
            .expect_err("an old Codex is refused");
        let data = error.data.map(|data| data.to_string()).unwrap_or_default();
        assert!(data.contains("0.150.0"), "{data}");
        assert!(data.contains("0.163.0"), "{data}");
        Ok(())
    });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_next_or_now_prompt_is_steered_into_codex_s_turn_and_interrupts_nothing() {
    for delivery in ["next", "now"] {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("codex.log");
        let said = session_with(config(&log), dir.path(), async move |cx, session| {
            let waiting = cx.send_request(PromptRequest::new(session.clone(), vec!["wait".into()]));
            let meta: acp_adapter::acp::v1::schema::Meta = serde_json::from_value(
                serde_json::json!({ "acpAdapter": { "delivery": delivery } }),
            )
            .unwrap();
            let steered = cx
                .send_request(PromptRequest::new(session, vec!["also".into()]).meta(meta))
                .block_task();
            let (waited, steered) = futures::join!(waiting.block_task(), steered);
            assert_eq!(waited?.stop_reason, StopReason::EndTurn);
            assert_eq!(
                steered?.stop_reason,
                StopReason::EndTurn,
                "one turn took both"
            );
            Ok(())
        })
        .await;
        assert_eq!(said.len(), 1, "{delivery}");
        assert_eq!(said[0].1, "echo: also", "{delivery}");
        let log = std::fs::read_to_string(&log).unwrap();
        let methods: Vec<&str> = log
            .lines()
            .filter(|line| line.starts_with("turn/"))
            .collect();
        assert_eq!(methods, ["turn/start", "turn/steer"], "{delivery}: {log}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn codex_s_approval_reaches_the_client_and_its_answer_codex() {
    use acp_adapter::acp::v1::schema::{
        RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
        SelectedPermissionOutcome,
    };
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("codex.log");
    let said = Arc::new(Mutex::new(Vec::new()));
    let seen = said.clone();
    let cwd = dir.path().to_path_buf();
    let client = Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                if let SessionUpdate::AgentMessageChunk(chunk) = notification.update
                    && let ContentBlock::Text(text) = chunk.content
                {
                    seen.lock().unwrap().push(text.text);
                }
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: RequestPermissionRequest, responder, _cx| {
                assert_eq!(request.tool_call.fields.title.as_deref(), Some("ls"));
                responder.respond(RequestPermissionResponse::new(
                    RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                        "allow-always",
                    )),
                ))
            },
            acp_adapter::acp::on_receive_request!(),
        )
        .connect_with(adapter(config(&log)), async move |cx| {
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
    assert_eq!(*said.lock().unwrap(), ["answered: acceptForSession"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_loaded_thread_replays_its_history_and_codex_s_threads_are_listed() {
    use acp_adapter::acp::v1::schema::{ListSessionsRequest, LoadSessionRequest};
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("codex.log");
    let told = Arc::new(Mutex::new(Vec::new()));
    let seen = told.clone();
    let cwd = dir.path().to_path_buf();
    let client = Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                let kind = serde_json::to_value(&notification.update).unwrap()["sessionUpdate"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                seen.lock().unwrap().push(kind);
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .connect_with(adapter(config(&log)), async move |cx| {
            let init = cx
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            assert!(init.agent_capabilities.load_session);
            let listed = cx
                .send_request(ListSessionsRequest::new())
                .block_task()
                .await?;
            assert_eq!(listed.sessions[0].session_id.0.as_ref(), "thr-listed");
            assert_eq!(listed.sessions[0].title.as_deref(), Some("Fix the test"));
            cx.send_request(LoadSessionRequest::new("thr-listed", cwd))
                .block_task()
                .await?;
            Ok(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    let told = told.lock().unwrap().clone();
    assert_eq!(
        told[..2],
        ["user_message_chunk", "agent_message_chunk"],
        "{told:?}"
    );
    let log = std::fs::read_to_string(&log).unwrap();
    assert!(log.lines().any(|line| line == "thread/list"), "{log}");
    assert!(log.lines().any(|line| line == "thread/items/list"), "{log}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_signed_out_codex_refuses_the_session_with_auth_required_and_logout_signs_out() {
    use acp_adapter::acp::v1::schema::LogoutRequest;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("codex.log");
    let mut config = config(&log);
    config.args.push("--signed-out".into());
    let cwd = dir.path().to_path_buf();
    let client = Client.v1().connect_with(adapter(config), async move |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let error = cx
            .send_request(NewSessionRequest::new(cwd))
            .block_task()
            .await
            .expect_err("a signed-out Codex opens no session");
        assert_eq!(error.code, acp_adapter::acp::Error::auth_required().code);
        cx.send_request(LogoutRequest::new()).block_task().await?;
        Ok(())
    });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    let log = std::fs::read_to_string(&log).unwrap();
    assert!(!log.lines().any(|line| line == "thread/start"), "{log}");
    assert!(log.lines().any(|line| line == "account/logout"), "{log}");
}

#[cfg(feature = "session-title")]
#[tokio::test(flavor = "multi_thread")]
async fn a_title_the_client_sets_becomes_the_codex_thread_s_name() {
    use acp_adapter::acp::v1::schema::SetSessionTitleRequest;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("codex.log");
    session_with(config(&log), dir.path(), async |cx, session| {
        let set = cx
            .send_request(SetSessionTitleRequest::new(session, "Release prep"))
            .block_task()
            .await?;
        assert_eq!(set.title, "Release prep");
        Ok(())
    })
    .await;
    let log = std::fs::read_to_string(&log).unwrap();
    assert!(log.lines().any(|line| line == "thread/name/set"), "{log}");
}

#[cfg(feature = "session-title")]
#[tokio::test(flavor = "multi_thread")]
async fn a_title_codex_cannot_keep_yet_does_not_say_the_open_session_is_missing() {
    use acp_adapter::acp::v1::schema::SetSessionTitleRequest;
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(&dir.path().join("codex.log"));
    config.args.push("--unrecorded".into());
    session_with(config, dir.path(), async |cx, session| {
        let refused = cx
            .send_request(SetSessionTitleRequest::new(session, "Release prep"))
            .block_task()
            .await
            .expect_err("Codex has no record of the thread yet");
        assert_eq!(i32::from(refused.code), -32603);
        Ok(())
    })
    .await;
}

#[cfg(feature = "session-title")]
#[tokio::test(flavor = "multi_thread")]
async fn a_title_for_a_thread_codex_does_not_have_is_refused_as_not_found() {
    use acp_adapter::acp::v1::schema::SetSessionTitleRequest;
    let dir = tempfile::tempdir().unwrap();
    session_with(
        config(&dir.path().join("codex.log")),
        dir.path(),
        async |cx, _| {
            let refused = cx
                .send_request(SetSessionTitleRequest::new("thr-gone", "Release prep"))
                .block_task()
                .await
                .expect_err("Codex has no such thread");
            assert_eq!(i32::from(refused.code), -32002);
            assert_eq!(
                refused.data,
                Some(serde_json::json!({ "sessionId": "thr-gone" }))
            );
            Ok(())
        },
    )
    .await;
}

#[cfg(feature = "session-fork")]
#[tokio::test(flavor = "multi_thread")]
async fn a_forked_thread_replays_its_history_and_runs_turns_on_codex_s_copy() {
    use acp_adapter::acp::v1::schema::ForkSessionRequest;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("codex.log");
    let told = Arc::new(Mutex::new(Vec::new()));
    let seen = told.clone();
    let cwd = dir.path().to_path_buf();
    let client = Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                let text = match notification.update {
                    SessionUpdate::UserMessageChunk(chunk)
                    | SessionUpdate::AgentMessageChunk(chunk) => match chunk.content {
                        ContentBlock::Text(text) => text.text,
                        _ => return Ok(()),
                    },
                    _ => return Ok(()),
                };
                seen.lock()
                    .unwrap()
                    .push((notification.session_id.0.to_string(), text));
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .connect_with(adapter(config(&log)), async move |cx| {
            let init = cx
                .send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            assert!(init.agent_capabilities.session_capabilities.fork.is_some());
            let fork = cx
                .send_request(ForkSessionRequest::new("thr-listed", cwd))
                .block_task()
                .await?;
            assert_eq!(fork.session_id.0.as_ref(), "thr-fork-1");
            cx.send_request(PromptRequest::new(fork.session_id, vec!["more".into()]))
                .block_task()
                .await?;
            Ok(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    let fork = "thr-fork-1".to_string();
    assert_eq!(
        *told.lock().unwrap(),
        [
            (fork.clone(), "earlier".to_string()),
            (fork.clone(), "echo: earlier".to_string()),
            (fork.clone(), "echo: more".to_string()),
        ]
    );
    let log = std::fs::read_to_string(&log).unwrap();
    assert!(
        log.lines()
            .any(|line| line == "forked thr-listed into thr-fork-1"),
        "{log}"
    );
    assert!(!log.lines().any(|line| line == "thread/resume"), "{log}");
}

/// Each select option of `options` as `(id, current value)`.
fn currents(
    options: &[acp_adapter::acp::v1::schema::SessionConfigOption],
) -> Vec<(String, String)> {
    options
        .iter()
        .map(|option| {
            let value = serde_json::to_value(option).unwrap();
            (
                value["id"].as_str().unwrap().to_string(),
                value["currentValue"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_offers_the_thread_s_model_and_effort_and_the_next_turn_sets_the_client_s_choice()
{
    use acp_adapter::acp::v1::schema::SetSessionConfigOptionRequest;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("codex.log");
    let updates = Arc::new(Mutex::new(Vec::new()));
    let seen = updates.clone();
    let waited = updates.clone();
    let cwd = dir.path().to_path_buf();
    let client = Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                if let SessionUpdate::ConfigOptionUpdate(update) = notification.update {
                    seen.lock().unwrap().push(update.config_options);
                }
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .connect_with(adapter(config(&log)), async move |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = cx
                .send_request(NewSessionRequest::new(cwd))
                .block_task()
                .await?;
            let opened = session.config_options.expect("config options");
            let expected = |model: &str, effort: &str| {
                vec![
                    ("model".to_string(), model.to_string()),
                    ("thought_level".to_string(), effort.to_string()),
                ]
            };
            assert_eq!(currents(&opened), expected("gpt-5.5", "high"));
            // Once Codex lists its models, they are offered.
            while waited.lock().unwrap().is_empty() {
                tokio::task::yield_now().await;
            }
            let listed = serde_json::to_value(&waited.lock().unwrap()[0]).unwrap();
            assert_eq!(
                listed[0]["options"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|choice| choice["value"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                ["gpt-5.5", "gpt-5.5-mini"]
            );

            let id = session.session_id.clone();
            let set = cx
                .send_request(SetSessionConfigOptionRequest::new(
                    id.clone(),
                    "model",
                    "gpt-5.5-mini",
                ))
                .block_task()
                .await?;
            assert_eq!(
                currents(&set.config_options),
                expected("gpt-5.5-mini", "medium")
            );
            let refused = cx
                .send_request(SetSessionConfigOptionRequest::new(
                    id.clone(),
                    "thought_level",
                    "xhigh",
                ))
                .block_task()
                .await
                .expect_err("gpt-5.5-mini takes no xhigh effort");
            assert_eq!(refused.code, acp_adapter::acp::Error::invalid_params().code);
            cx.send_request(PromptRequest::new(id, vec!["hi".into()]))
                .block_task()
                .await?;
            Ok(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    let log = std::fs::read_to_string(&log).unwrap();
    assert!(
        log.lines().any(|line| line == "chose gpt-5.5-mini medium"),
        "{log}"
    );
}

#[tokio::test]
async fn checkpoint_readiness_reads_retained_threads_without_starting_or_resuming_them() {
    use acp_adapter::acp::v1::schema::SessionId;
    use acp_adapter::adapter::Backend;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls");
    let backend = acp_adapter::codex::CodexBackend::new(config(&log));
    for (id, retained) in [
        ("retained-thread", true),
        ("missing-thread", false),
        ("wrong-thread", false),
        ("metadata-only", false),
    ] {
        assert_eq!(
            backend
                .checkpoint_ready(SessionId::new(id), dir.path().into())
                .await
                .is_ok(),
            retained,
            "{id}"
        );
    }
    let calls = std::fs::read_to_string(log).unwrap();
    assert!(calls.contains("thread/read"));
    assert!(!calls.contains("thread/start"));
    assert!(!calls.contains("thread/resume"));
}
