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
async fn acp_adapter_codex_serves_codex_as_an_acp_agent_on_stdio() {
    let agent = AcpAgent::new(
        AcpAgentConfig::new(env!("CARGO_BIN_EXE_acp-adapter")).args([
            "codex".to_string(),
            "--codex".to_string(),
            library_fixture("codex/fake-codex").display().to_string(),
        ]),
    );
    let name = initialize_and_prompt(agent, std::env::temp_dir()).await;
    assert_eq!(name.as_deref(), Some("acp-adapter"));
}

#[tokio::test(flavor = "multi_thread")]
async fn acp_adapter_pi_serves_pi_as_an_acp_agent_on_stdio() {
    let agent = AcpAgent::new(
        AcpAgentConfig::new(env!("CARGO_BIN_EXE_acp-adapter")).args([
            "pi".to_string(),
            "--pi".to_string(),
            library_fixture("pi/fake-pi").display().to_string(),
        ]),
    );
    let name = initialize_and_prompt(agent, std::env::temp_dir()).await;
    assert_eq!(name.as_deref(), Some("acp-adapter"));
}

#[test]
fn acp_adapter_codex_login_runs_codex_login_in_the_terminal_and_exits() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_acp-adapter"))
        .args(["codex", "--login", "--device-auth", "--codex"])
        .arg(library_fixture("codex/fake-codex"))
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "login --device-auth"
    );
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

#[tokio::test(flavor = "multi_thread")]
async fn acp_adapter_acp_serves_an_agent_that_speaks_acp_behind_the_adapter() {
    let agent = AcpAgent::new(
        AcpAgentConfig::new(env!("CARGO_BIN_EXE_acp-adapter")).args([
            "acp".to_string(),
            "--".to_string(),
            library_fixture("wrap/fake-acp-agent").display().to_string(),
        ]),
    );
    let name = initialize_and_prompt(agent, std::env::temp_dir()).await;
    assert_eq!(name.as_deref(), Some("acp-adapter"));
}

#[tokio::test(flavor = "multi_thread")]
async fn acp_adapter_gemini_runs_gemini_in_its_acp_mode_behind_the_adapter() {
    let agent = AcpAgent::new(
        AcpAgentConfig::new(env!("CARGO_BIN_EXE_acp-adapter")).args([
            "gemini".to_string(),
            "--gemini".to_string(),
            library_fixture("gemini/fake-gemini").display().to_string(),
        ]),
    );
    let name = initialize_and_prompt(agent, std::env::temp_dir()).await;
    assert_eq!(name.as_deref(), Some("acp-adapter"));
}

#[test]
fn acp_adapter_acp_fails_with_a_message_when_the_agent_cannot_start() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_acp-adapter"))
        .args(["acp", "--", "/nonexistent/agent"])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("could not start the agent"), "{stderr}");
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

/// A client that goes away while the adapter still has things to tell it is
/// an ordinary end of the connection, not a failure of the program.
#[test]
fn a_client_that_goes_away_mid_turn_ends_the_program_without_an_error() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    for _ in 0..10 {
        let mut child = Command::new(env!("CARGO_BIN_EXE_acp-adapter"))
            .args(["claude", "--claude"])
            .arg(library_fixture("claude/fake-claude"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let cwd = std::env::temp_dir();
        // The response to request `id`, skipping notifications.
        let mut answer = |id: u64| loop {
            let mut line = String::new();
            assert!(
                stdout.read_line(&mut line).unwrap() > 0,
                "the adapter ended early"
            );
            let message: serde_json::Value = serde_json::from_str(&line).unwrap();
            if message["id"] == id {
                break message;
            }
        };
        writeln!(stdin, r#"{{"jsonrpc":"2.0","id":0,"method":"initialize","params":{{"protocolVersion":2,"info":{{"name":"test","version":"0"}},"capabilities":{{}}}}}}"#).unwrap();
        answer(0);
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":1,"method":"session/new","params":{{"cwd":{}}}}}"#,
            serde_json::Value::from(cwd.display().to_string())
        )
        .unwrap();
        let created = answer(1);
        let session = created["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("{created}"))
            .to_string();
        // Gone: nothing the adapter writes from here on is read.
        drop(stdout);
        writeln!(stdin, r#"{{"jsonrpc":"2.0","id":2,"method":"session/prompt","params":{{"sessionId":"{}","prompt":[{{"type":"text","text":"hi"}}]}}}}"#, session).unwrap();
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
