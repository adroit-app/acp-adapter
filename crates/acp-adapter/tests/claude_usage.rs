//! Claude Code's usage limits, read without a session and told during one,
//! from a stand-in for Claude Code (`fixtures/claude/fake-claude`).
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_adapter::acp::Client;
use acp_adapter::acp::schema::ProtocolVersion;
use acp_adapter::acp::v1::schema::{InitializeRequest, NewSessionRequest, PromptRequest};
use acp_adapter::adapter::ext::UsageLimitsChangedNotification;
use acp_adapter::claude::{ClaudeConfig, adapter};
use acp_adapter::usage::{self, Account, Severity, UsageError, Window};

const TIMEOUT: Duration = Duration::from_secs(20);

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/claude")
        .join(name)
}

/// A `get_usage` answer of an account with a five-hour and a weekly limit.
const USAGE: &str = r#"{"subscription_type":"max","rate_limits_available":true,"rate_limits":{"limits":[{"kind":"session","group":"session","percent":42,"severity":"normal","resets_at":"2026-10-19T19:19:59.661Z","scope":null,"is_active":true},{"kind":"weekly_all","group":"weekly","percent":91,"severity":"critical","resets_at":null,"scope":null,"is_active":false}]}}"#;

/// A configuration directory whose account has the limits [`USAGE`] says.
fn home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("usage.json"), USAGE).unwrap();
    home
}

fn account(program: PathBuf, home: &Path) -> Account {
    Account {
        agent: "claude".into(),
        home: Some(home.to_path_buf()),
        program: Some(program),
        env: Vec::new(),
    }
}

#[tokio::test]
async fn the_limits_of_the_account_in_the_directory_given_are_read_without_a_session() {
    let home = home();
    let read = usage::read(&account(fixture("fake-claude"), home.path()))
        .await
        .expect("read");
    assert_eq!(read.agent, "claude");
    assert_eq!(
        read.account,
        Some(home.path().to_string_lossy().into_owned())
    );
    let labels: Vec<_> = read
        .limits
        .iter()
        .map(|limit| limit.label.as_str())
        .collect();
    assert_eq!(labels, ["5h", "Weekly"]);
    assert_eq!(read.limits[0].window, Window::Rolling { minutes: 300 });
    assert_eq!(read.limits[0].percent, 42.0);
    assert_eq!(read.limits[0].resets_at, Some(1_792_437_599_661));
    assert_eq!(read.limits[1].severity, Severity::Critical);
    assert!(usage::supported("claude"));
}

#[tokio::test]
async fn a_signed_out_claude_code_has_no_limits_to_read() {
    let home = home();
    let read = usage::read(&account(fixture("fake-claude-signed-out"), home.path())).await;
    assert_eq!(
        read,
        Err(UsageError::Failed("Claude Code is not signed in".into()))
    );
}

#[tokio::test]
async fn a_claude_code_that_cannot_be_run_fails_the_read() {
    let home = home();
    let read = usage::read(&account(home.path().join("no-claude"), home.path())).await;
    assert!(matches!(read, Err(UsageError::Failed(_))), "{read:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_tells_the_limits_once_claude_code_says_they_moved() {
    let home = home();
    let mut config = ClaudeConfig::new(vec!["true".into()]);
    config.program = fixture("fake-claude");
    config.args = vec!["--usage".into(), home.path().join("usage.json").into()];
    config.config_dir = Some(home.path().to_path_buf());
    let told = Arc::new(Mutex::new(Vec::new()));
    let seen = told.clone();
    let cwd = home.path().to_path_buf();
    let client = Client
        .v1()
        .on_receive_notification(
            async move |notification: UsageLimitsChangedNotification, _cx| {
                seen.lock().unwrap().push(notification);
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
                vec!["hi".into()],
            ))
            .block_task()
            .await?;
            // The answer comes after the turn that moved the limits.
            while told.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let told = told.lock().unwrap();
            assert_eq!(told[0].session_id, session.session_id);
            assert_eq!(told[0].usage.agent, "claude");
            assert_eq!(told[0].usage.limits.len(), 2);
            Ok(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
}
