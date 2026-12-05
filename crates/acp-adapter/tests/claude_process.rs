//! The adapter driving a stand-in for Claude Code (`fixtures/fake-claude`)
//! over pipes, as an in-process ACP client sees it.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_adapter::acp::Client;
use acp_adapter::acp::schema::ProtocolVersion;
use acp_adapter::acp::v1::schema::{
    ContentBlock, InitializeRequest, NewSessionRequest, PromptRequest, SessionNotification,
    SessionUpdate, StopReason,
};
use acp_adapter::claude::{ClaudeConfig, adapter};

const TIMEOUT: Duration = Duration::from_secs(20);

fn fake_claude() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude/fake-claude")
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

#[tokio::test(flavor = "multi_thread")]
async fn a_new_session_offers_claude_code_s_commands_before_claude_code_runs() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args.log");
    let config = config(&log, false);
    let skill = config
        .config_dir
        .clone()
        .unwrap()
        .join("skills/deploy/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(
        &skill,
        "---\nname: deploy\ndescription: Deploy the app\n---\n",
    )
    .unwrap();
    let offered: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let seen = offered.clone();
    let waited = offered.clone();
    let cwd = dir.path().to_path_buf();
    let client = Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                if let SessionUpdate::AvailableCommandsUpdate(update) = notification.update {
                    seen.lock().unwrap().extend(
                        update
                            .available_commands
                            .into_iter()
                            .map(|command| (command.name, command.description)),
                    );
                }
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .connect_with(adapter(config), async move |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            cx.send_request(NewSessionRequest::new(cwd))
                .block_task()
                .await?;
            while waited.lock().unwrap().is_empty() {
                tokio::task::yield_now().await;
            }
            Ok(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    let offered = offered.lock().unwrap().clone();
    assert!(
        offered
            .iter()
            .any(|(name, description)| name == "compact" && !description.is_empty()),
        "{offered:?}"
    );
    assert!(
        offered.contains(&("deploy".to_string(), "Deploy the app".to_string())),
        "{offered:?}"
    );
    assert!(!log.exists(), "Claude Code was started");
}
