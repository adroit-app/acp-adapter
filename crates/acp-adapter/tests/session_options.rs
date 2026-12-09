//! Options resolved by native agents without starting a conversation.
#![cfg(all(unix, feature = "session-options"))]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_adapter::acp::Client;
use acp_adapter::acp::schema::ProtocolVersion;
use acp_adapter::acp::v2::schema as v2;
use acp_adapter::claude::{ClaudeConfig, adapter};
use serde_json::Value;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/claude")
        .join(name)
}

fn claude(dir: &Path) -> ClaudeConfig {
    let mut config = ClaudeConfig::new(vec!["unused-permission-helper".into()]);
    config.program = fixture("fake-claude");
    config.config_dir = Some(dir.join("claude-home"));
    config.model = Some("sonnet".into());
    config.permission_mode = Some("plan".into());
    config.args = vec![
        "--log".into(),
        dir.join("args.log").into_os_string(),
        "--record".into(),
        dir.join("history").into_os_string(),
    ];
    config
}

async fn options(
    config: ClaudeConfig,
    cwd: &Path,
    resume: Option<&str>,
) -> Result<Value, acp_adapter::acp::Error> {
    read_options(adapter(config), cwd, resume).await
}

async fn read_options<B: acp_adapter::adapter::Backend>(
    agent: acp_adapter::adapter::Adapter<B>,
    cwd: &Path,
    resume: Option<&str>,
) -> Result<Value, acp_adapter::acp::Error> {
    let updates = Arc::new(Mutex::new(Vec::<Value>::new()));
    let saw = updates.clone();
    let answer = Arc::new(Mutex::new(None));
    let returned = answer.clone();
    let cwd = cwd.to_path_buf();
    let resume = resume.map(str::to_owned);
    let connection = Client
        .v2()
        .on_receive_notification(
            async move |notification: v2::UpdateSessionNotification, _cx| {
                saw.lock()
                    .unwrap()
                    .push(serde_json::to_value(notification).unwrap());
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .connect_with(agent, async move |cx| {
            let init = cx
                .send_request(v2::InitializeRequest::new(
                    ProtocolVersion::V2,
                    v2::Implementation::new("options-test", "0"),
                ))
                .block_task()
                .await?;
            assert!(
                serde_json::to_value(init).unwrap()["capabilities"]["session"]["options"]
                    .is_object()
            );
            let before = cx
                .send_request(v2::ListSessionsRequest::new())
                .block_task()
                .await?;
            let request =
                v2::SessionOptionsRequest::new(cwd).session_id(resume.map(v2::SessionId::new));
            let read = cx.send_request(request).block_task().await;
            *returned.lock().unwrap() = Some(read.map(|read| serde_json::to_value(read).unwrap()));
            let listed = cx
                .send_request(v2::ListSessionsRequest::new())
                .block_task()
                .await?;
            assert_eq!(
                serde_json::to_value(listed).unwrap(),
                serde_json::to_value(before).unwrap(),
                "the options query must not change the native list"
            );
            Ok(())
        });
    tokio::time::timeout(Duration::from_secs(20), connection)
        .await
        .expect("options answered in time")?;
    assert!(updates.lock().unwrap().is_empty());
    answer.lock().unwrap().take().unwrap()
}

#[tokio::test]
async fn claude_options_report_the_native_choices_without_a_turn_or_history_write() {
    let dir = tempfile::tempdir().unwrap();
    let history = dir.path().join("history");
    std::fs::create_dir(&history).unwrap();
    std::fs::write(history.join("existing.jsonl"), "keep the native history\n").unwrap();
    let read = options(claude(dir.path()), dir.path(), None).await.unwrap();
    let rows = read["configOptions"].as_array().unwrap();
    let model = rows.iter().find(|row| row["category"] == "model").unwrap();
    let mode = rows.iter().find(|row| row["category"] == "mode").unwrap();
    assert_eq!(model["currentValue"], "sonnet");
    assert_eq!(mode["currentValue"], "plan");
    assert!(
        model["options"]
            .as_array()
            .unwrap()
            .iter()
            .any(|one| one["value"] == "opus")
    );
    assert!(
        !model["options"]
            .as_array()
            .unwrap()
            .iter()
            .any(|one| one["value"] == "fable")
    );
    assert_eq!(
        std::fs::read_to_string(history.join("existing.jsonl")).unwrap(),
        "keep the native history\n"
    );
    assert_eq!(std::fs::read_dir(&history).unwrap().count(), 1);
    let starts = std::fs::read_to_string(dir.path().join("args.log")).unwrap();
    assert_eq!(starts.lines().count(), 1);
    assert!(starts.contains("--no-session-persistence"), "{starts}");
    assert!(starts.contains("--strict-mcp-config"), "{starts}");
    assert!(starts.contains(r#"{"mcpServers":{}}"#), "{starts}");
    assert!(!starts.contains("--session-id"), "{starts}");
    assert!(!starts.contains("--resume"), "{starts}");
    assert!(!starts.contains("--permission-prompt-tool"), "{starts}");
}

#[tokio::test]
async fn claude_options_can_be_read_for_a_folder_that_has_not_been_created() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().join("future/scratch");
    let read = options(claude(dir.path()), &cwd, None).await.unwrap();
    assert!(read["configOptions"].is_array());
    assert!(!cwd.exists());
    assert!(!cwd.parent().unwrap().exists());
}

#[tokio::test]
async fn claude_options_report_sign_in_instead_of_manufacturing_choices() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = claude(dir.path());
    config.program = fixture("fake-claude-signed-out");
    let error = options(config, dir.path(), None).await.unwrap_err();
    assert_eq!(error.code, acp_adapter::acp::Error::auth_required().code);
    assert!(!dir.path().join("args.log").exists());
}

fn kept_claude(dir: &Path, id: &str) -> (PathBuf, String) {
    let project = dir
        .join("claude-home/projects")
        .join(acp_adapter::claude::transcript::escape(dir));
    std::fs::create_dir_all(&project).unwrap();
    let path = project.join(format!("{id}.jsonl"));
    let history = serde_json::json!({"type":"user", "sessionId":id, "cwd":dir, "message":{"role":"user", "content":"keep this conversation"}}).to_string() + "\n";
    std::fs::write(&path, &history).unwrap();
    (path, history)
}

#[tokio::test]
async fn claude_options_read_saved_context_without_writing_its_history() {
    let dir = tempfile::tempdir().unwrap();
    let id = "11111111-1111-4111-8111-111111111111";
    let (path, history) = kept_claude(dir.path(), id);
    let read = options(claude(dir.path()), dir.path(), Some(id))
        .await
        .unwrap();
    assert!(read["configOptions"].is_array());
    assert_eq!(std::fs::read_to_string(path).unwrap(), history);
    let starts = std::fs::read_to_string(dir.path().join("args.log")).unwrap();
    assert!(starts.contains(&format!("--resume {id}")));
    assert!(starts.contains("--no-session-persistence"));
    assert!(!starts.contains("--session-id"));
}

#[tokio::test]
async fn claude_options_leave_the_configured_resume_available_for_setup() {
    use acp_adapter::adapter::Backend;
    let dir = tempfile::tempdir().unwrap();
    let id = "11111111-1111-4111-8111-111111111111";
    let (path, history) = kept_claude(dir.path(), id);
    let mut config = claude(dir.path());
    config.resume = Some(id.into());
    let backend = acp_adapter::claude::ClaudeBackend::new(config);
    backend
        .session_options(acp_adapter::acp::v1::schema::SessionOptionsRequest::new(
            dir.path(),
        ))
        .await
        .unwrap();
    assert_eq!(backend.new_session_id().0.as_ref(), id);
    assert_eq!(std::fs::read_to_string(path).unwrap(), history);
}

#[tokio::test]
async fn claude_options_do_not_load_a_profiles_mcp_servers_or_permission_tool() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = claude(dir.path());
    config.args.extend([
        "--mcp-config".into(),
        r#"{"mcpServers":{"unexpected":{"command":"MCP_QUERY_MUST_NOT_RUN"}}}"#.into(),
        "--permission-prompt-tool=MCP_QUERY_PERMISSION".into(),
    ]);
    options(config, dir.path(), None).await.unwrap();
    let starts = std::fs::read_to_string(dir.path().join("args.log")).unwrap();
    assert!(!starts.contains("MCP_QUERY_MUST_NOT_RUN"));
    assert!(!starts.contains("MCP_QUERY_PERMISSION"));
    assert!(starts.contains(r#"{"mcpServers":{}}"#));
}

fn codex(dir: &Path) -> acp_adapter::codex::CodexConfig {
    let mut config = acp_adapter::codex::CodexConfig::new();
    config.program = fixture("../codex/fake-codex");
    config.home = Some(dir.join("codex-home"));
    config.args = vec!["--log".into(), dir.join("codex.log").into_os_string()];
    std::fs::create_dir_all(config.home.as_ref().unwrap()).unwrap();
    config
}

fn selected(read: &Value, category: &str) -> String {
    read["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["category"] == category)
        .unwrap()["currentValue"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn codex_options_use_native_defaults_and_all_model_pages_without_a_thread() {
    let dir = tempfile::tempdir().unwrap();
    let config = codex(dir.path());
    std::fs::write(config.home.as_ref().unwrap().join("paged-models"), "").unwrap();
    let cwd = dir.path().join("future/scratch");
    let read = read_options(acp_adapter::codex::adapter(config), &cwd, None)
        .await
        .unwrap();
    assert_eq!(selected(&read, "model"), "gpt-5.5");
    assert_eq!(selected(&read, "thought_level"), "high");
    let model = &read["configOptions"][0];
    assert_eq!(model["options"].as_array().unwrap().len(), 2);
    assert!(!cwd.parent().unwrap().exists());
    let log = std::fs::read_to_string(dir.path().join("codex.log")).unwrap();
    assert_eq!(
        log.lines()
            .filter(|line| line.ends_with("app-server"))
            .count(),
        3,
        "two list calls and one query: {log}"
    );
    assert!(log.contains("config/read"));
    assert_eq!(log.lines().filter(|line| *line == "model/list").count(), 2);
    for forbidden in [
        "thread/start",
        "thread/resume",
        "thread/fork",
        "turn/start",
        "config/value/write",
    ] {
        assert!(!log.contains(forbidden), "{log}");
    }
}

#[tokio::test]
async fn codex_options_preserve_saved_choices_and_apply_explicit_profile_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let config = codex(dir.path());
    let history = config.home.as_ref().unwrap().join("history.jsonl");
    std::fs::write(&history, "keep this history\n").unwrap();
    let read = read_options(
        acp_adapter::codex::adapter(config.clone()),
        dir.path(),
        Some("retained-thread"),
    )
    .await
    .unwrap();
    assert_eq!(selected(&read, "model"), "gpt-5.5-mini");
    assert_eq!(selected(&read, "thought_level"), "low");
    let mut override_config = config;
    override_config.model = Some("gpt-5.5".into());
    let read = read_options(
        acp_adapter::codex::adapter(override_config),
        dir.path(),
        Some("retained-thread"),
    )
    .await
    .unwrap();
    assert_eq!(selected(&read, "model"), "gpt-5.5");
    assert_eq!(selected(&read, "thought_level"), "high");
    assert_eq!(
        std::fs::read_to_string(history).unwrap(),
        "keep this history\n"
    );
}

#[tokio::test]
async fn codex_options_refuse_signed_out_unknown_context_and_cyclic_catalogs() {
    let dir = tempfile::tempdir().unwrap();
    let config = codex(dir.path());
    for id in ["wrong-thread", "metadata-only", "unknown"] {
        assert!(
            read_options(
                acp_adapter::codex::adapter(config.clone()),
                dir.path(),
                Some(id)
            )
            .await
            .is_err()
        );
    }
    let missing = read_options(
        acp_adapter::codex::adapter(config.clone()),
        dir.path(),
        Some("unknown"),
    )
    .await
    .unwrap_err();
    assert_eq!(i32::from(missing.code), -32002);
    let unloaded = read_options(
        acp_adapter::codex::adapter(config.clone()),
        dir.path(),
        Some("unloaded-thread"),
    )
    .await
    .unwrap_err();
    assert_eq!(i32::from(unloaded.code), -32002);
    std::fs::write(config.home.as_ref().unwrap().join("model-cycle"), "").unwrap();
    assert!(
        read_options(
            acp_adapter::codex::adapter(config.clone()),
            dir.path(),
            None
        )
        .await
        .is_err()
    );
    std::fs::write(config.home.as_ref().unwrap().join("signed-out"), "").unwrap();
    let error = read_options(acp_adapter::codex::adapter(config), dir.path(), None)
        .await
        .unwrap_err();
    assert_eq!(error.code, acp_adapter::acp::Error::auth_required().code);
}

#[tokio::test]
async fn codex_initial_choices_wait_for_the_native_catalog_before_validation() {
    let dir = tempfile::tempdir().unwrap();
    let config = codex(dir.path());
    let cwd = dir.path().to_path_buf();
    let connection =
        Client
            .v2()
            .connect_with(acp_adapter::codex::adapter(config), async move |cx| {
                cx.send_request(v2::InitializeRequest::new(
                    ProtocolVersion::V2,
                    v2::Implementation::new("options-test", "0"),
                ))
                .block_task()
                .await?;
                let request = v2::NewSessionRequest::new(cwd).config_options(vec![
                    v2::InitialSessionConfigOption::new(
                        "model",
                        v2::SessionConfigOptionValue::id("gpt-5.5-mini"),
                    ),
                    v2::InitialSessionConfigOption::new(
                        "thought_level",
                        v2::SessionConfigOptionValue::id("low"),
                    ),
                ]);
                let started = cx.send_request(request).block_task().await?;
                let read = serde_json::to_value(started).unwrap();
                assert_eq!(selected(&read, "model"), "gpt-5.5-mini");
                assert_eq!(selected(&read, "thought_level"), "low");
                Ok(())
            });
    tokio::time::timeout(Duration::from_secs(10), connection)
        .await
        .unwrap()
        .unwrap();
}
