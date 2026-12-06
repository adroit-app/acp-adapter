//! The adapter driving a stand-in for Claude Code (`fixtures/fake-claude`)
//! over pipes, as an in-process ACP client sees it.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_adapter::acp::Client;
use acp_adapter::acp::schema::ProtocolVersion;
use acp_adapter::acp::v1::schema::{
    ContentBlock, InitializeRequest, NewSessionRequest, PromptRequest, ResourceLink,
    SessionNotification, SessionUpdate, StopReason,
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
    answers(config, cwd, vec![vec!["one".into()], vec!["two".into()]]).await
}

/// What Claude Code says to each of `prompts`, sent in turn on one session.
async fn answers(config: ClaudeConfig, cwd: &Path, prompts: Vec<Vec<ContentBlock>>) -> Vec<String> {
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
            for prompt in prompts {
                let response = cx
                    .send_request(PromptRequest::new(session.session_id.clone(), prompt))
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
async fn claude_code_is_given_the_image_a_prompt_links_to_and_a_path_for_an_unreadable_one() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args.log");
    let shot = dir.path().join("shot.png");
    std::fs::write(&shot, b"\x89PNG\r\n\x1a\n").unwrap();
    let link = |path: &Path| {
        ContentBlock::ResourceLink(
            ResourceLink::new("shot.png", format!("file://{}", path.display()))
                .mime_type("image/png".to_string()),
        )
    };
    let gone = dir.path().join("gone.png");

    let said = answers(
        config(&log, false),
        dir.path(),
        vec![
            vec!["look".into(), link(&shot)],
            vec!["look".into(), link(&gone)],
        ],
    )
    .await;

    assert_eq!(said, ["echo: look [image iVBORw0KGgo=]", "echo: look"]);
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

#[cfg(feature = "session-title")]
#[tokio::test(flavor = "multi_thread")]
async fn a_session_takes_claude_code_s_title_after_a_turn_and_keeps_one_the_user_sets() {
    use acp_adapter::acp::v1::schema::SetSessionTitleRequest;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args.log");
    let mut config = config(&log, false);
    config.resume = Some("0b6f3c1e-8d2a-4c57-9a41-5e2f7d90c3ab".into());
    let cwd = dir.path().join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    let transcript = config
        .config_dir
        .clone()
        .unwrap()
        .join("projects")
        .join(acp_adapter::claude::transcript::escape(&cwd))
        .join("0b6f3c1e-8d2a-4c57-9a41-5e2f7d90c3ab.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(
        &transcript,
        "{\"type\":\"ai-title\",\"aiTitle\":\"Claude's title\",\"sessionId\":\"0b6f3c1e-8d2a-4c57-9a41-5e2f7d90c3ab\"}\n",
    )
    .unwrap();
    let titles = Arc::new(Mutex::new(Vec::new()));
    let seen = titles.clone();
    let waited = titles.clone();
    let client = Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                if let SessionUpdate::SessionInfoUpdate(info) = notification.update
                    && let acp_adapter::acp::schema::MaybeUndefined::Value(title) = info.title
                {
                    seen.lock().unwrap().push(title);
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
            cx.send_request(PromptRequest::new(
                session.session_id.clone(),
                vec!["one".into()],
            ))
            .block_task()
            .await?;
            while !waited
                .lock()
                .unwrap()
                .contains(&"Claude's title".to_string())
            {
                tokio::task::yield_now().await;
            }
            let set = cx
                .send_request(SetSessionTitleRequest::new(session.session_id, "Mine"))
                .block_task()
                .await?;
            assert_eq!(set.title, "Mine");
            while !waited.lock().unwrap().contains(&"Mine".to_string()) {
                tokio::task::yield_now().await;
            }
            Ok(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    assert_eq!(*titles.lock().unwrap(), ["one", "Claude's title", "Mine"]);
    let recorded = std::fs::read_to_string(&transcript).unwrap();
    assert_eq!(
        acp_adapter::claude::transcript::title(&recorded),
        Some(("Mine".to_string(), true))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn session_list_lists_the_conversations_claude_code_had_in_a_folder() {
    use acp_adapter::acp::v1::schema::ListSessionsRequest;
    let dir = tempfile::tempdir().unwrap();
    let config = config(&dir.path().join("args.log"), false);
    let cwd = dir.path().join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    let project = config
        .config_dir
        .clone()
        .unwrap()
        .join("projects")
        .join(acp_adapter::claude::transcript::escape(&cwd));
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("0b6f3c1e-8d2a-4c57-9a41-5e2f7d90c3ab.jsonl"),
        "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n\
         {\"type\":\"ai-title\",\"aiTitle\":\"Greeting\",\"sessionId\":\"0b6f3c1e-8d2a-4c57-9a41-5e2f7d90c3ab\"}\n",
    )
    .unwrap();
    let client = Client.v1().connect_with(adapter(config), async move |cx| {
        let init = cx
            .send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        assert!(init.agent_capabilities.session_capabilities.list.is_some());
        let listed = cx
            .send_request(ListSessionsRequest::new().cwd(cwd.clone()))
            .block_task()
            .await?;
        assert_eq!(listed.sessions.len(), 1);
        assert_eq!(
            listed.sessions[0].session_id.0.as_ref(),
            "0b6f3c1e-8d2a-4c57-9a41-5e2f7d90c3ab"
        );
        assert_eq!(listed.sessions[0].title.as_deref(), Some("Greeting"));
        assert_eq!(listed.sessions[0].cwd, cwd);
        assert!(listed.sessions[0].updated_at.is_some());
        Ok(())
    });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
}
