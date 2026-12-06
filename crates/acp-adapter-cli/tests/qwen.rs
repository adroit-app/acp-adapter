//! `acp-adapter qwen` as a client launches it, over a stand-in for `qwen`
//! that is not signed in.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    AuthCapabilities, AuthMethod, ClientCapabilities, InitializeRequest, NewSessionRequest,
};
use agent_client_protocol::{AcpAgent, AcpAgentConfig, Client};

fn fake_qwen() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../acp-adapter/tests/fixtures/qwen/fake-qwen")
}

fn qwen(args: &[&str]) -> AcpAgent {
    AcpAgent::new(
        AcpAgentConfig::new(env!("CARGO_BIN_EXE_acp-adapter")).args(
            ["qwen", "--qwen", &fake_qwen().display().to_string()]
                .into_iter()
                .chain(args.iter().copied())
                .map(str::to_string),
        ),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn acp_adapter_qwen_offers_qwen_code_s_terminal_sign_in_as_its_own_and_needs_it() {
    let client = Client.v1().connect_with(qwen(&[]), async |cx| {
        let init = cx
            .send_request(
                InitializeRequest::new(ProtocolVersion::V1).client_capabilities(
                    ClientCapabilities::new().auth(AuthCapabilities::new().terminal(true)),
                ),
            )
            .block_task()
            .await?;
        assert_eq!(
            init.agent_info.and_then(|info| info.title).as_deref(),
            Some("Qwen Code (acp-adapter)")
        );
        assert!(init.agent_capabilities.load_session);
        let logins: Vec<(String, Vec<String>)> = init
            .auth_methods
            .into_iter()
            .filter_map(|method| match method {
                AuthMethod::Terminal(login) => Some((login.id.0.to_string(), login.args)),
                _ => None,
            })
            .collect();
        assert_eq!(
            logins,
            [("openai".to_string(), vec!["--login=openai".to_string()])]
        );
        let refused = cx
            .send_request(NewSessionRequest::new(std::env::temp_dir()))
            .block_task()
            .await
            .expect_err("not signed in");
        assert_eq!(
            refused.code,
            agent_client_protocol::Error::auth_required().code
        );
        Ok(())
    });
    tokio::time::timeout(Duration::from_secs(30), client)
        .await
        .expect("timed out")
        .expect("the connection failed");
}

#[test]
fn acp_adapter_qwen_login_runs_qwen_code_s_own_sign_in_in_the_terminal_and_exits() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_acp-adapter"))
        .args(["qwen", "--qwen"])
        .arg(fake_qwen())
        .args(["--", "--model", "qwen3-coder", "--login=openai"])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "--auth-type=openai"
    );
}

#[test]
fn acp_adapter_qwen_login_with_a_method_qwen_code_does_not_offer_fails() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_acp-adapter"))
        .args(["qwen", "--login=nope", "--qwen"])
        .arg(fake_qwen())
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("nope"), "{stderr}");
}
