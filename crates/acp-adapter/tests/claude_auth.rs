//! Signing in, as an ACP client sees it, with stand-ins for a signed-in and a
//! signed-out Claude Code. The signed-out shapes are assumed (see
//! `claude::auth`).
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use acp_adapter::acp::schema::ProtocolVersion;
use acp_adapter::acp::v1::schema::{
    AuthCapabilities, AuthMethod, ClientCapabilities, InitializeRequest, LogoutRequest,
    NewSessionRequest, PromptRequest,
};
use acp_adapter::acp::{Client, Error};
use acp_adapter::claude::{ClaudeConfig, adapter, auth};

const TIMEOUT: Duration = Duration::from_secs(20);

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/claude")
        .join(name)
}

fn config(program: PathBuf, dir: &Path) -> ClaudeConfig {
    let mut config = ClaudeConfig::new(vec!["true".into()]);
    config.program = program;
    config.config_dir = Some(dir.join("claude-config"));
    config
}

async fn run<R: Send + 'static>(
    config: ClaudeConfig,
    body: impl AsyncFnOnce(
        acp_adapter::acp::v1::ConnectionTo<acp_adapter::acp::Agent>,
    ) -> Result<R, Error>
    + Send
    + 'static,
) -> R {
    let client = Client.v1().connect_with(adapter(config), body);
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_with_a_signed_out_claude_code_is_refused_with_auth_required() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_path_buf();
    let code = run(
        config(fixture("fake-claude-signed-out"), dir.path()),
        async move |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let refused = cx
                .send_request(NewSessionRequest::new(cwd))
                .block_task()
                .await
                .expect_err("not signed in");
            Ok(refused.code)
        },
    )
    .await;
    assert_eq!(code, Error::auth_required().code);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_turn_a_signed_out_claude_code_cannot_run_fails_with_auth_required() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_path_buf();
    let mut config = config(fixture("fake-claude-signed-out"), dir.path());
    // As when the login expires after the session opened.
    config.check_sign_in = false;
    let code = run(config, async move |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let session = cx
            .send_request(NewSessionRequest::new(cwd))
            .block_task()
            .await?;
        let failed = cx
            .send_request(PromptRequest::new(session.session_id, vec!["hi".into()]))
            .block_task()
            .await
            .expect_err("not signed in");
        Ok(failed.code)
    })
    .await;
    assert_eq!(code, Error::auth_required().code);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_signed_in_claude_code_opens_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_path_buf();
    run(
        config(fixture("fake-claude"), dir.path()),
        async move |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            cx.send_request(NewSessionRequest::new(cwd))
                .block_task()
                .await?;
            Ok(())
        },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_logins_are_offered_to_a_client_that_runs_them_and_logout_runs_claude_auth_logout() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(fixture("fake-claude"), dir.path());
    config.login_methods = auth::login_methods(&[]);
    let ids = run(config, async move |cx| {
        let init = cx
            .send_request(
                InitializeRequest::new(ProtocolVersion::V1).client_capabilities(
                    ClientCapabilities::new().auth(AuthCapabilities::new().terminal(true)),
                ),
            )
            .block_task()
            .await?;
        assert!(init.agent_capabilities.auth.logout.is_some());
        cx.send_request(LogoutRequest::new()).block_task().await?;
        Ok(init
            .auth_methods
            .iter()
            .map(|method| match method {
                AuthMethod::Terminal(method) => method.id.0.to_string(),
                _ => String::new(),
            })
            .collect::<Vec<_>>())
    })
    .await;
    assert_eq!(ids, ["claude-login", "console-login"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_logout_claude_code_refuses_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let failed = run(
        config(PathBuf::from("false"), dir.path()),
        async move |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            Ok(cx
                .send_request(LogoutRequest::new())
                .block_task()
                .await
                .is_err())
        },
    )
    .await;
    assert!(failed);
}
