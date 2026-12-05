//! The `acp-adapter` program as a client launches it: ACP over its stdio.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    InitializeRequest, NewSessionRequest, PromptRequest, StopReason,
};
use agent_client_protocol::{AcpAgent, AcpAgentConfig, Client};

fn library_fixture(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../acp-adapter/tests/fixtures")
        .join(path)
}

async fn initialize_and_prompt(agent: AcpAgent, cwd: PathBuf) -> Option<String> {
    let client = Client.v1().connect_with(agent, async move |cx| {
        let init = cx
            .send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let name = init.agent_info.map(|info| info.name);
        if name.as_deref() != Some("acp-adapter") {
            return Ok(name);
        }
        let session = cx
            .send_request(NewSessionRequest::new(cwd))
            .block_task()
            .await?;
        let response = cx
            .send_request(PromptRequest::new(session.session_id, vec!["hi".into()]))
            .block_task()
            .await?;
        assert_eq!(response.stop_reason, StopReason::EndTurn);
        Ok(name)
    });
    tokio::time::timeout(Duration::from_secs(30), client)
        .await
        .expect("timed out")
        .expect("the connection failed")
}

#[tokio::test(flavor = "multi_thread")]
async fn acp_adapter_claude_serves_claude_code_as_an_acp_agent_on_stdio() {
    let dir = std::env::temp_dir();
    let agent = AcpAgent::new(
        AcpAgentConfig::new(env!("CARGO_BIN_EXE_acp-adapter")).args([
            "claude".to_string(),
            "--claude".to_string(),
            library_fixture("claude/fake-claude").display().to_string(),
        ]),
    );
    let name = initialize_and_prompt(agent, dir).await;
    assert_eq!(name.as_deref(), Some("acp-adapter"));
}

#[tokio::test(flavor = "multi_thread")]
async fn acp_adapter_wrap_passes_an_acp_agent_through_on_stdio() {
    let agent = AcpAgent::new(
        AcpAgentConfig::new(env!("CARGO_BIN_EXE_acp-adapter")).args([
            "--wrap".to_string(),
            "--".to_string(),
            library_fixture("wrap/echo-agent").display().to_string(),
        ]),
    );
    let name = initialize_and_prompt(agent, std::env::temp_dir()).await;
    assert_eq!(name.as_deref(), Some("echo-agent"));
}

#[test]
fn acp_adapter_claude_login_runs_claude_auth_login_in_the_terminal_and_exits() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_acp-adapter"))
        .args(["claude", "--login", "--console", "--claude"])
        .arg(library_fixture("claude/fake-claude"))
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "auth login: --console"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn acp_adapter_claude_serves_a_v2_client_v2() {
    use agent_client_protocol::v2::schema as v2;
    let agent = AcpAgent::new(
        AcpAgentConfig::new(env!("CARGO_BIN_EXE_acp-adapter")).args([
            "claude".to_string(),
            "--claude".to_string(),
            library_fixture("claude/fake-claude").display().to_string(),
        ]),
    );
    let client = Client.v2().connect_with(agent, async |cx| {
        let init = cx
            .send_request(v2::InitializeRequest::new(
                ProtocolVersion::V2,
                v2::Implementation::new("test", "0"),
            ))
            .block_task()
            .await?;
        assert_eq!(init.protocol_version, ProtocolVersion::V2);
        let session = cx
            .send_request(v2::NewSessionRequest::new(v2::AbsolutePath::new(
                std::env::temp_dir(),
            )))
            .block_task()
            .await?;
        cx.send_request(v2::PromptRequest::new(
            session.session_id,
            vec![v2::ContentBlock::from("hi".to_string())],
        ))
        .block_task()
        .await?;
        Ok(())
    });
    tokio::time::timeout(Duration::from_secs(30), client)
        .await
        .expect("timed out")
        .expect("the connection failed");
}
