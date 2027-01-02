//! The adapter driving a stand-in for Claude Code (`fixtures/fake-claude`)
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

/// The arguments of each start of Claude Code `version` for a session with
/// `instructions`: its first, and the one that resumes it.
async fn starts_instructed(version: &str, instructions: Option<&str>) -> Vec<String> {
    starts_run_as(version, instructions, |_, _| ()).await
}

/// [`starts_instructed`], of a Claude Code run as `configure` changes it for the
/// session's folder.
async fn starts_run_as(
    version: &str,
    instructions: Option<&str>,
    configure: impl FnOnce(&mut ClaudeConfig, &Path),
) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args.log");
    let mut config = config(&log, true);
    configure(&mut config, dir.path());
    config.env = acp_adapter::command::env([("FAKE_VERSION", version)]);
    let session = NewSessionRequest::new(dir.path()).meta(instructions.map(|text| {
        serde_json::from_value(serde_json::json!({ "acpAdapter": { "instructions": text } }))
            .unwrap()
    }));
    answers_on(
        config,
        session,
        vec![vec!["one".into()], vec!["two".into()]],
    )
    .await;
    let starts: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(starts.len(), 2, "{starts:?}");
    starts
}

/// What Claude Code says to each of `prompts`, sent in turn on one session.
async fn answers(config: ClaudeConfig, cwd: &Path, prompts: Vec<Vec<ContentBlock>>) -> Vec<String> {
    answers_on(config, NewSessionRequest::new(cwd), prompts).await
}

/// [`answers`], on the session `session` asks for.
async fn answers_on(
    config: ClaudeConfig,
    session: NewSessionRequest,
    prompts: Vec<Vec<ContentBlock>>,
) -> Vec<String> {
    let said = Arc::new(Mutex::new(Vec::new()));
    let seen = said.clone();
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
            let session = cx.send_request(session).block_task().await?;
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

const UNRECORDED: &str = "--system-prompt-snapshot off";

#[tokio::test(flavor = "multi_thread")]
async fn claude_code_given_instructions_is_kept_from_recording_them_on_every_start() {
    for version in ["2.1.257 (Claude Code)", "2.1.358 (Claude Code)"] {
        for start in starts_instructed(version, Some("Keep your plan.")).await {
            assert!(
                start.contains("--append-system-prompt Keep your plan."),
                "{version}: {start}"
            );
            assert!(start.contains(UNRECORDED), "{version}: {start}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_code_another_program_finds_in_the_session_s_folder_is_kept_from_recording_too() {
    let through_env = |config: &mut ClaudeConfig, cwd: &Path| {
        std::os::unix::fs::symlink(&config.program, cwd.join("claude")).unwrap();
        config.program = "/usr/bin/env".into();
        config.args.insert(0, "./claude".into());
    };
    let starts = starts_run_as(
        "2.1.358 (Claude Code)",
        Some("Keep your plan."),
        through_env,
    );
    for start in starts.await {
        assert!(start.contains(UNRECORDED), "{start}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_code_that_may_not_know_the_record_is_given_the_instructions_alone() {
    for version in ["2.1.252 (Claude Code)", "some wrapper"] {
        for start in starts_instructed(version, Some("Keep your plan.")).await {
            assert!(
                start.contains("--append-system-prompt Keep your plan."),
                "{version}: {start}"
            );
            assert!(!start.contains(UNRECORDED), "{version}: {start}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_code_without_instructions_keeps_its_own_record() {
    for start in starts_instructed("2.1.358 (Claude Code)", None).await {
        assert!(!start.contains("--system-prompt-snapshot"), "{start}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_session_offers_the_commands_found_on_disk_before_claude_code_lists_its_own() {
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

fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(id, value)| (id.to_string(), value.to_string()))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_offers_the_model_claude_code_runs_and_sets_it_and_the_mode_through_claude_code()
{
    use acp_adapter::acp::v1::schema::SetSessionConfigOptionRequest;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args.log");
    let mut config = config(&log, true);
    config.model = Some("opus".into());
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
        .connect_with(adapter(config), async move |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = cx
                .send_request(NewSessionRequest::new(cwd))
                .block_task()
                .await?;
            // As the session opens: what Claude Code is started with.
            let opened = session.config_options.expect("config options");
            assert_eq!(
                currents(&opened),
                pairs(&[("model", "opus"), ("mode", "default")])
            );
            // Once Claude Code answers: the models it lists.
            while waited.lock().unwrap().is_empty() {
                tokio::task::yield_now().await;
            }
            let listed = serde_json::to_value(&waited.lock().unwrap()[0]).unwrap();
            let values: Vec<&str> = listed[0]["options"]
                .as_array()
                .unwrap()
                .iter()
                .map(|choice| choice["value"].as_str().unwrap())
                .collect();
            assert_eq!(
                values,
                ["default", "opus", "sonnet", "haiku", "claude-opus-5-5"]
            );
            assert_eq!(listed[0]["options"][0]["name"], "Default (Opus 5.5)");

            while !waited.lock().unwrap().iter().any(|options| {
                options
                    .iter()
                    .any(|option| option.id.0.as_ref() == "thought_level")
            }) {
                tokio::task::yield_now().await;
            }
            let id = session.session_id.clone();
            let set = cx
                .send_request(SetSessionConfigOptionRequest::new(
                    id.clone(),
                    "thought_level",
                    "max",
                ))
                .block_task()
                .await?;
            assert_eq!(
                currents(&set.config_options),
                pairs(&[
                    ("model", "opus"),
                    ("thought_level", "max"),
                    ("mode", "default")
                ])
            );
            let set = cx
                .send_request(SetSessionConfigOptionRequest::new(
                    id.clone(),
                    "model",
                    "sonnet",
                ))
                .block_task()
                .await?;
            assert_eq!(
                currents(&set.config_options)[0],
                pairs(&[("model", "sonnet")])[0]
            );
            // Sonnet takes no more than high: Claude Code moved the effort,
            // and the session says so once it has asked.
            let moved = pairs(&[
                ("model", "sonnet"),
                ("thought_level", "high"),
                ("mode", "default"),
            ]);
            while !waited
                .lock()
                .unwrap()
                .iter()
                .any(|options| currents(options) == moved)
            {
                tokio::task::yield_now().await;
            }
            let set = cx
                .send_request(SetSessionConfigOptionRequest::new(
                    id.clone(),
                    "mode",
                    "plan",
                ))
                .block_task()
                .await?;
            assert_eq!(
                currents(&set.config_options),
                pairs(&[
                    ("model", "sonnet"),
                    ("thought_level", "high"),
                    ("mode", "plan")
                ])
            );
            let refused = cx
                .send_request(SetSessionConfigOptionRequest::new(
                    id.clone(),
                    "mode",
                    "auto",
                ))
                .block_task()
                .await
                .expect_err("Claude Code refuses auto mode");
            assert_eq!(refused.code, acp_adapter::acp::Error::invalid_params().code);
            assert_eq!(
                refused.data,
                Some(serde_json::json!("Auto mode is unavailable for your plan"))
            );

            // Claude Code ends after this turn; the next starts with the
            // choices made.
            cx.send_request(PromptRequest::new(id.clone(), vec!["one".into()]))
                .block_task()
                .await?;
            cx.send_request(PromptRequest::new(id, vec!["two".into()]))
                .block_task()
                .await?;
            Ok(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    let starts: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(starts.len(), 2, "{starts:?}");
    assert!(starts[0].contains("--model opus"), "{starts:?}");
    assert!(
        starts[1].contains("--effort high")
            && starts[1].contains("--model sonnet --permission-mode plan"),
        "{starts:?}"
    );
}

#[cfg(feature = "v2")]
#[tokio::test(flavor = "multi_thread")]
async fn a_v2_client_reads_what_fills_claude_code_s_context_before_and_after_a_turn() {
    use acp_adapter::acp::v2::schema as v2;
    use acp_adapter::adapter::ext::ContextRequest;
    let dir = tempfile::tempdir().unwrap();
    // Claude Code ends after its turn: the reading after it starts one again.
    let config = config(&dir.path().join("args.log"), true);
    let cwd = dir.path().to_path_buf();
    let client = Client.v2().connect_with(adapter(config), async move |cx| {
        let initialize = serde_json::json!({
            "protocolVersion": 2, "info": { "name": "test", "version": "0" }, "capabilities": {},
        });
        let initialize: v2::InitializeRequest = serde_json::from_value(initialize).unwrap();
        cx.send_request(initialize).block_task().await?;
        let id = cx
            .send_request(v2::NewSessionRequest::new(cwd))
            .block_task()
            .await?
            .session_id;
        let request = ContextRequest {
            session_id: acp_adapter::acp::v1::schema::SessionId::new(id.0.to_string()),
        };
        let before = cx.send_request(request.clone()).block_task().await?.0;
        assert_eq!((before.used, before.size), (0, 1000));
        let names: Vec<&str> = before.parts.iter().map(|part| part.name.as_str()).collect();
        assert_eq!(names, ["Messages", "Free space"]);
        cx.send_request(v2::PromptRequest::new(id, vec!["hi".into()]))
            .block_task()
            .await?;
        assert_eq!(
            cx.send_request(request).block_task().await?.0.size,
            1000,
            "read again after the turn"
        );
        Ok(())
    });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
}

#[cfg(feature = "v2")]
#[tokio::test(flavor = "multi_thread")]
async fn a_v2_client_turns_one_of_claude_code_s_mcp_servers_off() {
    use acp_adapter::acp::v2::schema as v2;
    use acp_adapter::adapter::ext::{McpChangeRequest, McpRequest};
    use acp_adapter::mcp::{McpChange, McpStatus};
    let dir = tempfile::tempdir().unwrap();
    let config = config(&dir.path().join("args.log"), false);
    let cwd = dir.path().to_path_buf();
    let client = Client.v2().connect_with(adapter(config), async move |cx| {
        let initialize = serde_json::json!({
            "protocolVersion": 2, "info": { "name": "test", "version": "0" }, "capabilities": {},
        });
        let initialize: v2::InitializeRequest = serde_json::from_value(initialize).unwrap();
        cx.send_request(initialize).block_task().await?;
        let id = cx
            .send_request(v2::NewSessionRequest::new(cwd))
            .block_task()
            .await?
            .session_id;
        let session_id = acp_adapter::acp::v1::schema::SessionId::new(id.0.to_string());
        let list = McpRequest {
            session_id: session_id.clone(),
        };
        let before = cx.send_request(list.clone()).block_task().await?.servers;
        assert_eq!(before[0].status, McpStatus::Connected);
        cx.send_request(McpChangeRequest {
            session_id,
            server: "docs".into(),
            change: McpChange::Disable,
        })
        .block_task()
        .await?;
        let after = cx.send_request(list).block_task().await?.servers;
        assert_eq!(after[0].status, McpStatus::Disabled);
        Ok(())
    });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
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

#[cfg(feature = "session-title")]
#[tokio::test(flavor = "multi_thread")]
async fn a_title_is_kept_for_a_session_not_prompted_yet_and_refused_for_one_that_does_not_exist() {
    use acp_adapter::acp::v1::schema::SetSessionTitleRequest;
    let dir = tempfile::tempdir().unwrap();
    let config = config(&dir.path().join("args.log"), false);
    let cwd = dir.path().to_path_buf();
    let client = Client.v1().connect_with(adapter(config), async move |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let session = cx
            .send_request(NewSessionRequest::new(cwd))
            .block_task()
            .await?;
        let set = cx
            .send_request(SetSessionTitleRequest::new(session.session_id, "Mine"))
            .block_task()
            .await?;
        assert_eq!(set.title, "Mine");
        let gone = "7a1d5c02-3f7e-4f0b-8a55-1c9be0d2e613";
        let refused = cx
            .send_request(SetSessionTitleRequest::new(gone, "Mine"))
            .block_task()
            .await
            .expect_err("there is no such session");
        assert_eq!(i32::from(refused.code), -32002);
        assert_eq!(refused.data, Some(serde_json::json!({ "sessionId": gone })));
        Ok(())
    });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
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

#[cfg(feature = "session-fork")]
mod fork {
    use super::*;

    pub const ORIGINAL: &str = "0b6f3c1e-8d2a-4c57-9a41-5e2f7d90c3ab";

    /// Where Claude Code keeps the transcripts of conversations in `cwd`.
    pub fn transcripts(config: &ClaudeConfig, cwd: &Path) -> PathBuf {
        config
            .config_dir
            .clone()
            .unwrap()
            .join("projects")
            .join(acp_adapter::claude::transcript::escape(cwd))
    }

    /// Records the conversation [`ORIGINAL`] in `cwd`, a prompt and its
    /// answer; gives its transcript and what it holds.
    pub fn original(config: &ClaudeConfig, cwd: &Path) -> (PathBuf, String) {
        let transcript = transcripts(config, cwd).join(format!("{ORIGINAL}.jsonl"));
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        let recorded = format!(
            "{{\"type\":\"user\",\"uuid\":\"p1\",\"sessionId\":\"{ORIGINAL}\",\"message\":{{\"role\":\"user\",\"content\":\"hi\"}}}}\n\
             {{\"type\":\"assistant\",\"uuid\":\"x1\",\"sessionId\":\"{ORIGINAL}\",\"message\":{{\"id\":\"msg_1\",\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"hello\"}}]}}}}\n"
        );
        std::fs::write(&transcript, &recorded).unwrap();
        (transcript, recorded)
    }

    /// Forks [`ORIGINAL`] and sends `prompts` to the fork: gives the fork's
    /// id and every message the client was told, with its session.
    pub async fn fork_and_prompt(
        config: ClaudeConfig,
        cwd: &Path,
        prompts: &[&str],
    ) -> (String, Vec<(String, String)>) {
        use acp_adapter::acp::v1::schema::ForkSessionRequest;
        let said = Arc::new(Mutex::new(Vec::new()));
        let seen = said.clone();
        let forked = Arc::new(Mutex::new(String::new()));
        let named = forked.clone();
        let cwd = cwd.to_path_buf();
        let prompts: Vec<String> = prompts.iter().map(|prompt| prompt.to_string()).collect();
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
            .connect_with(adapter(config), async move |cx| {
                let init = cx
                    .send_request(InitializeRequest::new(ProtocolVersion::V1))
                    .block_task()
                    .await?;
                assert!(init.agent_capabilities.session_capabilities.fork.is_some());
                let fork = cx
                    .send_request(ForkSessionRequest::new(ORIGINAL, cwd))
                    .block_task()
                    .await?;
                *named.lock().unwrap() = fork.session_id.0.to_string();
                for prompt in prompts {
                    cx.send_request(PromptRequest::new(
                        fork.session_id.clone(),
                        vec![prompt.into()],
                    ))
                    .block_task()
                    .await?;
                }
                Ok(())
            });
        tokio::time::timeout(TIMEOUT, client)
            .await
            .expect("timed out")
            .expect("the connection failed");
        let forked = forked.lock().unwrap().clone();
        let said = said.lock().unwrap().clone();
        (forked, said)
    }

    /// The arguments Claude Code was started with, one start a line.
    pub fn starts(log: &Path) -> Vec<String> {
        std::fs::read_to_string(log)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    }

    pub fn copying(forked: &str) -> String {
        format!("--resume {ORIGINAL} --fork-session --session-id {forked}")
    }
}

#[cfg(feature = "session-fork")]
#[tokio::test(flavor = "multi_thread")]
async fn a_fork_replays_the_conversation_and_runs_claude_code_on_a_copy_under_its_own_id() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args.log");
    let config = config(&log, false);
    let cwd = dir.path().join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    let (transcript, recorded) = fork::original(&config, &cwd);

    let (forked, said) = fork::fork_and_prompt(config, &cwd, &["two"]).await;

    assert_ne!(forked, fork::ORIGINAL);
    assert_eq!(
        said,
        [
            (forked.clone(), "hi".to_string()),
            (forked.clone(), "hello".to_string()),
            (forked.clone(), "echo: two".to_string()),
        ]
    );
    let starts = fork::starts(&log);
    assert_eq!(starts.len(), 1, "{starts:?}");
    assert!(starts[0].ends_with(&fork::copying(&forked)), "{starts:?}");
    assert_eq!(std::fs::read_to_string(&transcript).unwrap(), recorded);
}

#[cfg(feature = "session-fork")]
#[tokio::test(flavor = "multi_thread")]
async fn a_fork_restarted_before_claude_code_wrote_its_copy_copies_the_conversation_again() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args.log");
    // Claude Code ends after each turn and writes no transcript.
    let config = config(&log, true);
    let cwd = dir.path().join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    fork::original(&config, &cwd);

    let (forked, said) = fork::fork_and_prompt(config, &cwd, &["one", "two"]).await;

    let answers: Vec<&str> = said.iter().skip(2).map(|(_, text)| text.as_str()).collect();
    assert_eq!(answers, ["echo: one", "echo: two"]);
    let starts = fork::starts(&log);
    assert_eq!(starts.len(), 2, "{starts:?}");
    for start in &starts {
        assert!(start.ends_with(&fork::copying(&forked)), "{starts:?}");
    }
}

#[cfg(feature = "session-fork")]
#[tokio::test(flavor = "multi_thread")]
async fn a_fork_whose_copy_claude_code_wrote_is_resumed_when_restarted() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args.log");
    let mut config = config(&log, true);
    let cwd = dir.path().join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    fork::original(&config, &cwd);
    config.args.push("--record".into());
    config
        .args
        .push(fork::transcripts(&config, &cwd).into_os_string());

    let (forked, _) = fork::fork_and_prompt(config, &cwd, &["one", "two"]).await;

    let starts = fork::starts(&log);
    assert_eq!(starts.len(), 2, "{starts:?}");
    assert!(starts[0].ends_with(&fork::copying(&forked)), "{starts:?}");
    assert!(
        starts[1].ends_with(&format!("--resume {forked}")),
        "{starts:?}"
    );
}

#[cfg(feature = "session-fork")]
#[tokio::test(flavor = "multi_thread")]
async fn a_fork_opened_again_before_any_turn_replays_and_copies_the_conversation_again() {
    use acp_adapter::acp::v1::schema::SessionId;
    use acp_adapter::adapter::{AgentCommand, Backend, HistoryEntry, Open, PromptId};
    use acp_adapter::claude::ClaudeBackend;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args.log");
    let config = config(&log, false);
    let cwd = dir.path().join("work");
    std::fs::create_dir_all(&cwd).unwrap();
    fork::original(&config, &cwd);
    let backend = ClaudeBackend::new(config);
    let forked = SessionId::new("5d0c1f2e-3b4a-4c69-8e7d-1a2b3c4d5e6f");
    let open = |load: bool, fork: Option<&str>| Open {
        session_id: forked.clone(),
        cwd: cwd.clone(),
        mcp_servers: Vec::new(),
        load,
        fork: fork.map(SessionId::new),
        replay: true,
        given_up: Default::default(),
        client: Default::default(),
        prompt_suggestions: false,
        instructions: None,
    };
    // Taken over, then closed before any turn, as a restart does.
    let first = backend
        .open(open(false, Some(fork::ORIGINAL)))
        .await
        .unwrap();
    drop(first);

    let again = tokio::time::timeout(TIMEOUT, backend.open(open(true, None)))
        .await
        .expect("timed out")
        .expect("the fork opens again");

    let said = again
        .history
        .iter()
        .filter(|entry| matches!(entry, HistoryEntry::Update { .. }))
        .count();
    assert_eq!(said, 2, "the conversation is replayed");
    again
        .link
        .commands
        .send(AgentCommand::Prompt {
            id: PromptId("p1".into()),
            prompt: vec!["one".into()],
            context: Vec::new(),
        })
        .unwrap();
    let mut events = again.link.events;
    tokio::time::timeout(TIMEOUT, async {
        while let Some(event) = events.recv().await {
            if matches!(event, acp_adapter::adapter::AgentEvent::TurnEnded { .. }) {
                break;
            }
        }
    })
    .await
    .expect("timed out");
    // The first opening may have started Claude Code before it closed; no
    // start resumed a copy that was never written.
    let starts = fork::starts(&log);
    assert!(!starts.is_empty(), "{starts:?}");
    for start in &starts {
        assert!(start.ends_with(&fork::copying(&forked.0)), "{starts:?}");
    }
}

#[cfg(feature = "session-fork")]
#[tokio::test(flavor = "multi_thread")]
async fn forking_a_conversation_claude_code_does_not_have_is_refused() {
    use acp_adapter::acp::v1::schema::ForkSessionRequest;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args.log");
    let cwd = dir.path().to_path_buf();
    let client = Client
        .v1()
        .connect_with(adapter(config(&log, false)), async move |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let refused = cx
                .send_request(ForkSessionRequest::new(
                    "0b6f3c1e-8d2a-4c57-9a41-5e2f7d90c3ab",
                    cwd,
                ))
                .block_task()
                .await
                .expect_err("refused");
            assert_eq!(refused.code, acp_adapter::acp::Error::invalid_params().code);
            Ok(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    assert!(!log.exists(), "Claude Code was started");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_turn_ends_cancelled_and_the_same_claude_code_answers_the_next_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args.log");
    let cwd = dir.path().to_path_buf();
    let (said, mut saying) = tokio::sync::mpsc::unbounded_channel();
    let client = Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                if let SessionUpdate::AgentMessageChunk(_) = notification.update {
                    let _ = said.send(());
                }
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .connect_with(adapter(config(&log, false)), async move |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = cx
                .send_request(NewSessionRequest::new(cwd))
                .block_task()
                .await?
                .session_id;
            let prompt = |text: &str| PromptRequest::new(session.clone(), vec![text.into()]);
            let hanging = cx.send_request(prompt("hang"));
            saying.recv().await.expect("the turn started");
            cx.send_notification(CancelNotification::new(session.clone()))?;
            assert_eq!(
                hanging.block_task().await?.stop_reason,
                StopReason::Cancelled
            );
            assert_eq!(
                cx.send_request(prompt("next"))
                    .block_task()
                    .await?
                    .stop_reason,
                StopReason::EndTurn
            );
            Ok(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
    let starts = std::fs::read_to_string(&log).unwrap();
    assert_eq!(starts.lines().count(), 1, "{starts}");
}
