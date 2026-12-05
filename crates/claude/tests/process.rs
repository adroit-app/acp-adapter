//! The adapter driving a stand-in for Claude Code (`fixtures/fake-claude`)
//! over pipes, as an in-process ACP client sees it.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_adapter_claude::{ClaudeConfig, adapter};
use acp_adapter_core::acp::Client;
use acp_adapter_core::acp::schema::ProtocolVersion;
use acp_adapter_core::acp::v1::schema::{
    ContentBlock, InitializeRequest, NewSessionRequest, PromptRequest, SessionNotification,
    SessionUpdate, StopReason,
};

const TIMEOUT: Duration = Duration::from_secs(20);

fn fake_claude() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-claude")
}

fn config(log: &Path, exit_after_turn: bool) -> ClaudeConfig {
    let mut config = ClaudeConfig::new(vec!["true".into()]);
    config.program = fake_claude();
    config.args = vec!["--log".into(), log.as_os_str().to_owned()];
    if exit_after_turn {
        config.args.push("--exit-after-turn".into());
    }
    // No transcripts here: every session is new to the stand-in.
    config.config_dir = Some(log.parent().unwrap().join("claude-config"));
    config
}

async fn two_prompts(config: ClaudeConfig, cwd: &Path) -> Vec<String> {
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
                    seen.lock().unwrap().push(text.text);
                }
                Ok(())
            },
            acp_adapter_core::acp::on_receive_notification!(),
        )
        .connect_with(adapter(config), async move |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = cx
                .send_request(NewSessionRequest::new(cwd))
                .block_task()
                .await?;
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
    said.lock().unwrap().clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_code_is_started_once_for_a_session_and_answers_each_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args.log");
    let said = two_prompts(config(&log, false), dir.path()).await;
    assert_eq!(said, ["echo: one", "echo: two"]);
    let starts = std::fs::read_to_string(&log).unwrap();
    assert_eq!(starts.lines().count(), 1, "{starts}");
    assert!(starts.contains("--session-id"), "{starts}");
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_code_that_ended_is_resumed_for_the_next_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args.log");
    let said = two_prompts(config(&log, true), dir.path()).await;
    assert_eq!(said, ["echo: one", "echo: two"]);
    let starts: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(starts.len(), 2, "{starts:?}");
    assert!(starts[0].contains("--session-id"));
    assert!(starts[1].contains("--resume"));
}
