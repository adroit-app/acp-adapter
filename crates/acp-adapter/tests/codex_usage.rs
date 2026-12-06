//! Codex's usage limits, read without a session and told during one, from a
//! stand-in for Codex (`fixtures/codex/fake-codex`).
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_adapter::acp::Client;
use acp_adapter::acp::schema::ProtocolVersion;
use acp_adapter::acp::v1::schema::{InitializeRequest, NewSessionRequest, PromptRequest};
use acp_adapter::adapter::ext::UsageLimitsChangedNotification;
use acp_adapter::codex::{CodexConfig, adapter};
use acp_adapter::usage::{self, Account, Severity, UsageError, Window};

const TIMEOUT: Duration = Duration::from_secs(20);

fn fake_codex() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/codex/fake-codex")
}

/// An `account/rateLimits/read` result of a ChatGPT plan's two windows.
const USAGE: &str = r#"{"rateLimits":{"limitId":"codex","limitName":null,"primary":{"usedPercent":42,"windowDurationMins":300,"resetsAt":1792500000},"secondary":{"usedPercent":95,"windowDurationMins":10080,"resetsAt":null},"planType":"plus"},"rateLimitsByLimitId":null}"#;

/// A `CODEX_HOME` with the limits [`USAGE`] says, and `marks` as files.
fn home(marks: &[&str]) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("usage.json"), USAGE).unwrap();
    for mark in marks {
        std::fs::write(home.path().join(mark), "").unwrap();
    }
    home
}

fn account(home: &Path) -> Account {
    Account {
        agent: "codex".into(),
        home: Some(home.to_path_buf()),
        program: Some(fake_codex()),
        env: Vec::new(),
    }
}

#[tokio::test]
async fn the_limits_of_the_account_in_the_codex_home_given_are_read_without_a_thread() {
    let home = home(&[]);
    let read = usage::read(&account(home.path())).await.expect("read");
    assert_eq!(read.agent, "codex");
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
    assert_eq!(read.limits[0].resets_at, Some(1_792_500_000_000));
    assert_eq!(read.limits[1].severity, Severity::Critical);
    assert!(usage::supported("codex"));
}

#[tokio::test]
async fn an_api_key_account_has_no_limits_and_a_signed_out_codex_none_to_read() {
    let api_key = home(&["api-key"]);
    let read = usage::read(&account(api_key.path())).await.expect("read");
    assert!(read.limits.is_empty());
    let signed_out = home(&["signed-out"]);
    assert_eq!(
        usage::read(&account(signed_out.path())).await,
        Err(UsageError::Failed("Codex is not signed in".into()))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_tells_the_limits_once_codex_says_they_moved() {
    let home = home(&[]);
    let mut config = CodexConfig::new();
    config.program = fake_codex();
    config.args = vec!["--usage".into(), home.path().join("usage.json").into()];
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
            // The read answers after the turn that moved the limits.
            while told.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let told = told.lock().unwrap();
            assert_eq!(told[0].session_id, session.session_id);
            assert_eq!(told[0].usage.agent, "codex");
            assert_eq!(told[0].usage.limits.len(), 2);
            Ok(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
}
