//! Launch permissions are an adapter extension, not a client's provider vocabulary.
#![cfg(all(unix, feature = "v2"))]

use acp_adapter::acp::{Client, schema::ProtocolVersion, v2::schema as v2};
use acp_adapter::claude::{ClaudeConfig, adapter};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn meta(value: Value) -> v2::Meta {
    serde_json::from_value(json!({"acpAdapter":{"permissions":value}})).unwrap()
}

#[tokio::test]
async fn codex_reapplies_permissions_to_new_and_resumed_native_threads() {
    use acp_adapter::codex::{CodexConfig, adapter};
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("requests.jsonl");
    for resumed in [false, true] {
        let mut config = CodexConfig::new();
        config.program =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/codex/fake-codex");
        config.home = Some(dir.path().join("codex-home"));
        config.env = vec![("FAKE_REQUEST_LOG".into(), log.clone().into_os_string())];
        let cwd = dir.path().to_path_buf();
        let connection = Client.v2().connect_with(adapter(config), async move |cx| {
            cx.send_request(v2::InitializeRequest::new(
                ProtocolVersion::V2,
                v2::Implementation::new("permission-test", "0"),
            ))
            .block_task()
            .await?;
            let opened = if resumed {
                let response = cx
                    .send_request(
                        v2::ResumeSessionRequest::new(v2::SessionId::new("thr-1"), cwd)
                            .meta(meta(json!("read_only"))),
                    )
                    .block_task()
                    .await?;
                serde_json::to_value(response).unwrap()
            } else {
                let response = cx
                    .send_request(
                        v2::NewSessionRequest::new(cwd.clone()).meta(meta(json!("read_only"))),
                    )
                    .block_task()
                    .await?;
                let id = response.session_id.clone();
                let response = serde_json::to_value(response).unwrap();
                let changed = cx
                    .send_request(
                        v2::ResumeSessionRequest::new(id.clone(), cwd.clone())
                            .meta(meta(json!("default"))),
                    )
                    .block_task()
                    .await
                    .unwrap_err();
                assert_eq!(i32::from(changed.code), -32602);
                let retained = cx
                    .send_request(v2::ResumeSessionRequest::new(id.clone(), cwd))
                    .block_task()
                    .await?;
                assert_eq!(
                    serde_json::to_value(retained).unwrap()["_meta"]["acpAdapter"]["permissions"],
                    "read_only"
                );
                response
            };
            assert_eq!(opened["_meta"]["acpAdapter"]["permissions"], "read_only");
            Ok(())
        });
        tokio::time::timeout(Duration::from_secs(20), connection)
            .await
            .unwrap()
            .unwrap();
    }
    let messages: Vec<Value> = std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for method in ["thread/start", "thread/resume"] {
        let request = messages
            .iter()
            .find(|message| message["method"] == method)
            .expect(method);
        assert_eq!(request["params"]["sandbox"], "read-only");
    }
}

#[tokio::test]
async fn claude_read_only_permissions_are_applied_before_setup_and_reported() {
    let dir = tempfile::tempdir().unwrap();
    let args = dir.path().join("args.log");
    let mut config = ClaudeConfig::new(vec!["unused-permission-helper".into()]);
    config.program =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude/fake-claude");
    config.config_dir = Some(dir.path().join("claude-home"));
    config.args = vec!["--log".into(), args.clone().into_os_string()];
    let cwd = dir.path().to_path_buf();
    let result = Arc::new(Mutex::new(None));
    let received = result.clone();
    let connection = Client.v2().connect_with(adapter(config), async move |cx| {
        let initialized = cx
            .send_request(v2::InitializeRequest::new(
                ProtocolVersion::V2,
                v2::Implementation::new("permission-test", "0"),
            ))
            .block_task()
            .await?;
        assert_eq!(
            serde_json::to_value(initialized).unwrap()["_meta"]["acpAdapter"]["permissions"],
            1
        );
        #[cfg(feature = "session-options")]
        {
            let options = cx
                .send_request(
                    v2::SessionOptionsRequest::new(cwd.clone()).meta(meta(json!("read_only"))),
                )
                .block_task()
                .await?;
            assert!(
                !serde_json::to_value(options).unwrap()["configOptions"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
            let listed = cx
                .send_request(v2::ListSessionsRequest::new())
                .block_task()
                .await?;
            assert!(
                serde_json::to_value(listed).unwrap()["sessions"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
        }
        let request = v2::NewSessionRequest::new(cwd).meta(
            serde_json::from_value::<v2::Meta>(json!({"acpAdapter":{"permissions":"read_only"}}))
                .unwrap(),
        );
        let opened = cx.send_request(request).block_task().await?;
        *received.lock().unwrap() = Some(serde_json::to_value(&opened).unwrap());
        cx.send_request(v2::PromptRequest::new(
            opened.session_id,
            vec!["hello".into()],
        ))
        .block_task()
        .await?;
        Ok(())
    });
    tokio::time::timeout(Duration::from_secs(20), connection)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        result.lock().unwrap().as_ref().unwrap()["_meta"]["acpAdapter"]["permissions"],
        "read_only"
    );
    let logged = std::fs::read_to_string(args).unwrap();
    let settings = logged
        .split_once("--settings ")
        .expect("native launch restrictions")
        .1;
    let settings: Value = serde_json::Deserializer::from_str(settings)
        .into_iter::<Value>()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(settings["sandbox"]["enabled"], true);
    assert_eq!(settings["sandbox"]["failIfUnavailable"], true);
    assert_eq!(settings["sandbox"]["allowUnsandboxedCommands"], false);
    assert_eq!(settings["sandbox"]["autoAllowBashIfSandboxed"], false);
    assert!(
        settings["sandbox"]["filesystem"]["denyWrite"]
            .as_array()
            .unwrap()
            .contains(&json!(dir.path().canonicalize().unwrap()))
    );
    for tool in ["Edit", "Write", "NotebookEdit"] {
        assert!(
            settings["permissions"]["deny"]
                .as_array()
                .unwrap()
                .contains(&json!(tool))
        );
    }
}

#[test]
fn native_terminal_continuations_keep_launch_profiles_and_the_account() {
    use acp_adapter::adapter::{Backend, permissions::Profile};
    use acp_adapter::claude::ClaudeBackend;
    use acp_adapter::codex::{CodexBackend, CodexConfig};
    let dir = tempfile::tempdir().unwrap();
    let session = acp_adapter::acp::v1::schema::SessionId::new("retained");
    let mut claude = ClaudeConfig::new(vec![]);
    claude.config_dir = Some(dir.path().join("claude-account"));
    let custom = Profile::Custom(
        json!({"agent":"claude","permission_mode":"plan","disallowed_tools":["Write"]}),
    );
    let custom_tui = ClaudeBackend::new(claude.clone())
        .tui_command_with_permissions(&session, dir.path(), &[], Some(&custom))
        .unwrap();
    assert!(
        custom_tui
            .args
            .windows(2)
            .any(|pair| pair[0] == "--permission-mode" && pair[1] == "plan")
    );
    let claude = ClaudeBackend::new(claude)
        .tui_command_with_permissions(&session, dir.path(), &[], Some(&Profile::ReadOnly))
        .unwrap();
    assert!(claude.args.iter().any(|arg| arg == "--settings"));
    assert!(claude.env.iter().any(|var| var.name == "CLAUDE_CONFIG_DIR"
        && var.value == dir.path().join("claude-account").to_str().unwrap()));
    let mut codex = CodexConfig::new();
    codex.home = Some(dir.path().join("codex-account"));
    let codex = CodexBackend::new(codex)
        .tui_command_with_permissions(&session, dir.path(), &[], Some(&Profile::ReadOnly))
        .unwrap();
    assert!(
        codex
            .args
            .iter()
            .any(|arg| arg == "sandbox_mode=\"read-only\"")
    );
    assert!(codex.args.iter().any(|arg| arg == "--no-daemon"));
    assert!(codex.env.iter().any(|var| var.name == "CODEX_HOME"
        && var.value == dir.path().join("codex-account").to_str().unwrap()));
}

#[test]
fn metadata_validation_does_not_access_the_working_directory() {
    use acp_adapter::adapter::{Backend, permissions::Profile};
    use acp_adapter::claude::ClaudeBackend;
    let backend = ClaudeBackend::new(ClaudeConfig::new(vec![]));
    assert!(
        backend
            .validate_permissions(
                &Profile::ReadOnly,
                Path::new("/permission-validation-must-not-open-this-path")
            )
            .is_ok()
    );
}
