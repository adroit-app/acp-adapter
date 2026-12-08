//! The environment a configuration sets on its agent, as the agent sees it:
//! stand-ins for the agents record, for each time they are started, their
//! arguments and the variables a test names (`FAKE_ENV_LOG`,
//! `FAKE_ENV_NAMES`).
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use acp_adapter::acp::schema::ProtocolVersion;
use acp_adapter::acp::v1::schema::{
    InitializeRequest, ListSessionsRequest, LogoutRequest, NewSessionRequest, PromptRequest,
};
use acp_adapter::acp::{Client, ConnectTo, Error};
use acp_adapter::claude::ClaudeConfig;
use acp_adapter::codex::CodexConfig;
use acp_adapter::command::{Env, env};
use acp_adapter::pi::PiConfig;
use acp_adapter::usage;

const TIMEOUT: Duration = Duration::from_secs(30);

/// A `get_usage` answer of an account with a five-hour limit.
const CLAUDE_USAGE: &str = r#"{"subscription_type":"max","rate_limits_available":true,"rate_limits":{"limits":[{"kind":"session","group":"session","percent":42,"severity":"normal","resets_at":null,"scope":null,"is_active":true}]}}"#;

fn fixture(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(path)
}

/// An environment that makes a stand-in record each start in `log`, with
/// `ACCOUNT` and `names`, and sets `ACCOUNT` to `account`.
fn recording(log: &Path, account: &str, names: &str) -> Env {
    env([
        ("FAKE_ENV_LOG", log.as_os_str()),
        ("FAKE_ENV_NAMES", format!("ACCOUNT {names}").as_ref()),
        ("ACCOUNT", account.as_ref()),
    ])
}

/// Each start recorded in `log`: its arguments and the variables it saw.
fn starts(log: &Path) -> Vec<(String, String)> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(|line| {
            let (args, vars) = line.split_once('\t').unwrap_or((line, ""));
            (args.to_string(), vars.trim().to_string())
        })
        .collect()
}

/// Opens a session in `cwd` on `agent`, prompts it once, lists sessions and
/// signs out.
async fn use_every_way(agent: impl ConnectTo<Client> + 'static, cwd: PathBuf) {
    let client = Client.v1().connect_with(agent, async move |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let session = cx
            .send_request(NewSessionRequest::new(cwd.clone()))
            .block_task()
            .await?;
        cx.send_request(PromptRequest::new(session.session_id, vec!["hi".into()]))
            .block_task()
            .await?;
        cx.send_request(ListSessionsRequest::new().cwd(cwd))
            .block_task()
            .await?;
        cx.send_request(LogoutRequest::new()).block_task().await?;
        Ok::<_, Error>(())
    });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");
}

#[tokio::test(flavor = "multi_thread")]
async fn every_claude_code_a_configuration_starts_runs_with_its_environment() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("starts");
    let mut config = ClaudeConfig::new(vec!["true".into()]);
    config.program = fixture("claude/fake-claude");
    config.config_dir = Some(dir.path().join("claude-config"));
    config.env = recording(&log, "work", "");

    use_every_way(acp_adapter::claude::adapter(config), dir.path().into()).await;

    let starts = starts(&log);
    let kinds: Vec<&str> = starts
        .iter()
        .map(|(args, _)| args.split(' ').take(2).collect::<Vec<_>>().join(" "))
        .map(|kind| match kind.as_str() {
            "auth status" => "status",
            "auth logout" => "logout",
            _ => "session",
        })
        .collect();
    assert_eq!(kinds, ["status", "session", "logout"], "{starts:?}");
    for (args, vars) in &starts {
        assert_eq!(vars, "ACCOUNT=work", "{args}");
    }
}

#[test]
fn claude_code_s_login_runs_with_the_configuration_s_environment() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("starts");
    let mut config = ClaudeConfig::new(Vec::new());
    config.program = fixture("claude/fake-claude");
    config.env = recording(&log, "work", "");

    let login = config.login_command(true);
    let status = login.command().status().unwrap();

    assert!(status.success());
    assert_eq!(
        starts(&log),
        [(
            "auth login --console".to_string(),
            "ACCOUNT=work".to_string()
        )]
    );
}

#[tokio::test]
async fn claude_code_s_usage_is_read_in_the_configuration_directory_its_environment_names() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("work-claude");
    std::fs::create_dir(&home).unwrap();
    std::fs::write(home.join("usage.json"), CLAUDE_USAGE).unwrap();
    let log = dir.path().join("starts");
    let mut config = ClaudeConfig::new(Vec::new());
    config.program = fixture("claude/fake-claude");
    config.env = recording(&log, "work", "CLAUDE_CONFIG_DIR");
    config
        .env
        .push(("CLAUDE_CONFIG_DIR".into(), home.clone().into()));

    let read = usage::read(&config.account()).await.expect("read");

    assert_eq!(read.account, Some(home.to_string_lossy().into_owned()));
    assert!(!read.limits.is_empty());
    let expected = format!("ACCOUNT=work CLAUDE_CONFIG_DIR={}", home.display());
    for (args, vars) in starts(&log) {
        assert_eq!(vars, expected, "{args}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_code_s_sessions_are_listed_from_the_configuration_directory_its_environment_names()
{
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("work-claude");
    let project = home.join("projects/-work");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("s1.jsonl"),
        "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n",
    )
    .unwrap();
    let mut config = ClaudeConfig::new(Vec::new());
    config.env = env([("CLAUDE_CONFIG_DIR", home.as_os_str())]);

    let listed = list(acp_adapter::claude::adapter(config), "/work").await;

    assert_eq!(listed, ["s1"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_code_runs_in_the_configuration_directory_given_over_the_one_its_environment_names()
{
    let dir = tempfile::tempdir().unwrap();
    let (given, named) = (dir.path().join("given"), dir.path().join("named"));
    std::fs::create_dir(&given).unwrap();
    std::fs::write(given.join("usage.json"), CLAUDE_USAGE).unwrap();
    let log = dir.path().join("starts");
    let mut config = ClaudeConfig::new(vec!["true".into()]);
    config.program = fixture("claude/fake-claude");
    config.config_dir = Some(given.clone());
    config.env = recording(&log, "work", "CLAUDE_CONFIG_DIR");
    config.env.push(("CLAUDE_CONFIG_DIR".into(), named.into()));

    use_every_way(
        acp_adapter::claude::adapter(config.clone()),
        dir.path().into(),
    )
    .await;
    config.login_command(false).command().status().unwrap();
    let read = usage::read(&config.account()).await.expect("read");

    assert_eq!(read.account, Some(given.to_string_lossy().into_owned()));
    let expected = format!("ACCOUNT=work CLAUDE_CONFIG_DIR={}", given.display());
    let starts = starts(&log);
    assert!(starts.len() >= 6, "{starts:?}");
    for (args, vars) in starts {
        assert_eq!(vars, expected, "{args}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_code_s_sessions_are_listed_from_the_configuration_directory_given_over_its_environment_s()
 {
    let dir = tempfile::tempdir().unwrap();
    let given = dir.path().join("given");
    let project = given.join("projects/-work");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("s1.jsonl"),
        "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n",
    )
    .unwrap();
    let mut config = ClaudeConfig::new(Vec::new());
    config.config_dir = Some(given);
    config.env = env([("CLAUDE_CONFIG_DIR", dir.path().join("named").as_os_str())]);

    let listed = list(acp_adapter::claude::adapter(config), "/work").await;

    assert_eq!(listed, ["s1"]);
}

/// The ids of the sessions `agent` lists in `cwd`.
async fn list(agent: impl ConnectTo<Client> + 'static, cwd: &str) -> Vec<String> {
    let cwd = PathBuf::from(cwd);
    let client = Client.v1().connect_with(agent, async move |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let listed = cx
            .send_request(ListSessionsRequest::new().cwd(cwd))
            .block_task()
            .await?;
        Ok::<_, Error>(
            listed
                .sessions
                .into_iter()
                .map(|session| session.session_id.0.to_string())
                .collect(),
        )
    });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed")
}

#[tokio::test(flavor = "multi_thread")]
async fn every_codex_a_configuration_starts_runs_with_its_environment() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("starts");
    let mut config = CodexConfig::new();
    config.program = fixture("codex/fake-codex");
    config.env = recording(&log, "work", "");

    use_every_way(acp_adapter::codex::adapter(config), dir.path().into()).await;

    let starts = starts(&log);
    let args: Vec<&str> = starts.iter().map(|(args, _)| args.as_str()).collect();
    assert_eq!(
        args,
        ["--version", "app-server", "app-server", "app-server"],
        "the version, the session, the list and the sign-out"
    );
    for (args, vars) in &starts {
        assert_eq!(vars, "ACCOUNT=work", "{args}");
    }
}

#[test]
fn codex_s_login_runs_with_the_configuration_s_environment() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("starts");
    let mut config = CodexConfig::new();
    config.program = fixture("codex/fake-codex");
    config.env = recording(&log, "work", "");

    let status = config.login_command(true).command().status().unwrap();

    assert!(status.success());
    assert_eq!(
        starts(&log),
        [(
            "login --device-auth".to_string(),
            "ACCOUNT=work".to_string()
        )]
    );
}

#[tokio::test]
async fn codex_s_usage_is_read_with_the_configuration_s_environment() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("starts");
    let mut config = CodexConfig::new();
    config.program = fixture("codex/fake-codex");
    config.env = recording(&log, "work", "");
    config.env.push((
        "CODEX_HOME".into(),
        dir.path().join("work-codex").into_os_string(),
    ));
    std::fs::create_dir(dir.path().join("work-codex")).unwrap();
    std::fs::write(dir.path().join("work-codex/api-key"), "").unwrap();

    let read = usage::read(&config.account()).await.expect("read");

    assert_eq!(
        read.account,
        Some(dir.path().join("work-codex").to_string_lossy().into_owned())
    );
    assert!(read.limits.is_empty(), "signed in with an API key");
    assert_eq!(
        starts(&log),
        [("app-server".to_string(), "ACCOUNT=work".to_string())]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn every_pi_a_configuration_starts_runs_with_its_environment() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("starts");
    let mut config = PiConfig::new();
    config.program = fixture("pi/fake-pi");
    config.session_dir = Some(dir.path().join("sessions"));
    config.env = recording(&log, "work", "");
    let cwd = dir.path().to_path_buf();

    let client = Client
        .v1()
        .connect_with(acp_adapter::pi::adapter(config), async move |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            cx.send_request(NewSessionRequest::new(cwd))
                .block_task()
                .await?;
            Ok::<_, Error>(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");

    let starts = starts(&log);
    assert_eq!(starts.len(), 1, "{starts:?}");
    assert_eq!(starts[0].1, "ACCOUNT=work");
}

#[tokio::test(flavor = "multi_thread")]
async fn pi_s_sessions_are_listed_from_the_directory_its_environment_names() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().join("work-sessions/--work--");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(
        sessions.join("2026-12-07T00-00-00-000Z_s1.jsonl"),
        concat!(
            "{\"type\":\"session\",\"version\":3,\"id\":\"s1\",\"timestamp\":\"2026-12-07T00:00:00.000Z\",\"cwd\":\"/work\"}\n",
            "{\"type\":\"message\",\"id\":\"m1\",\"parentId\":null,\"timestamp\":\"2026-12-07T00:00:01.000Z\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"hi\"}]}}\n",
        ),
    )
    .unwrap();
    let mut config = PiConfig::new();
    config.env = env([(
        "PI_CODING_AGENT_SESSION_DIR",
        dir.path().join("work-sessions").as_os_str(),
    )]);

    let listed = list(acp_adapter::pi::adapter(config), "/work").await;

    assert_eq!(listed, ["s1"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn every_start_of_an_agent_that_speaks_acp_runs_with_the_configuration_s_environment() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("starts");
    let mut config = acp_adapter::qwen::config(Vec::<String>::new());
    config.program = fixture("qwen/fake-qwen");
    config.env = recording(&log, "work", "");

    let listed = list(
        acp_adapter::qwen::adapter(config).await.unwrap(),
        dir.path().to_str().unwrap(),
    )
    .await;

    assert!(listed.is_empty());
    let starts = starts(&log);
    assert_eq!(starts.len(), 2, "described, then listed: {starts:?}");
    for (args, vars) in &starts {
        assert_eq!(vars, "ACCOUNT=work", "{args}");
    }
}

#[tokio::test]
async fn the_sign_in_of_an_agent_that_speaks_acp_runs_with_the_configuration_s_environment() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("starts");
    let mut config = acp_adapter::qwen::config(Vec::<String>::new());
    config.program = fixture("qwen/fake-qwen");
    config.env = recording(&log, "work", "");

    let login = acp_adapter::wrap::login_command(&config, "openai")
        .await
        .unwrap();
    std::fs::remove_file(&log).unwrap();
    let status = login.command().status().unwrap();

    assert!(status.success());
    assert_eq!(
        starts(&log),
        [("--auth-type=openai".to_string(), "ACCOUNT=work".to_string())]
    );
}

/// An `account/rateLimits/read` result of a ChatGPT plan's five-hour window.
const CODEX_USAGE: &str = r#"{"rateLimits":{"limitId":"codex","limitName":null,"primary":{"usedPercent":42,"windowDurationMins":300,"resetsAt":null},"secondary":null,"planType":"plus"},"rateLimitsByLimitId":null}"#;

/// A Codex configuration whose home is `given` and whose environment names
/// `named` as its home, recording each start in `log`.
fn codex_with_a_home(given: &Path, named: &Path, log: &Path) -> CodexConfig {
    let mut config = CodexConfig::new();
    config.program = fixture("codex/fake-codex");
    config.home = Some(given.to_path_buf());
    config.env = recording(log, "work", "CODEX_HOME");
    config
        .env
        .push(("CODEX_HOME".into(), named.as_os_str().to_owned()));
    config
}

#[tokio::test(flavor = "multi_thread")]
async fn every_codex_a_configuration_starts_runs_in_its_home_over_the_one_its_environment_names() {
    let dir = tempfile::tempdir().unwrap();
    let (given, named) = (dir.path().join("given"), dir.path().join("named"));
    std::fs::create_dir(&given).unwrap();
    std::fs::write(given.join("usage.json"), CODEX_USAGE).unwrap();
    let log = dir.path().join("starts");
    let config = codex_with_a_home(&given, &named, &log);

    use_every_way(
        acp_adapter::codex::adapter(config.clone()),
        dir.path().into(),
    )
    .await;
    config.login_command(false).command().status().unwrap();
    let read = usage::read(&config.account()).await.expect("read");

    assert_eq!(read.account, Some(given.to_string_lossy().into_owned()));
    assert_eq!(read.limits.len(), 1);
    let starts = starts(&log);
    assert_eq!(starts.len(), 6, "{starts:?}");
    let expected = format!("ACCOUNT=work CODEX_HOME={}", given.display());
    for (args, vars) in starts {
        assert_eq!(vars, expected, "{args}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_codex_session_tells_the_limits_of_the_account_in_its_home() {
    use acp_adapter::adapter::ext::UsageLimitsChangedNotification;
    use std::sync::{Arc, Mutex};
    let dir = tempfile::tempdir().unwrap();
    let (given, named) = (dir.path().join("given"), dir.path().join("named"));
    std::fs::create_dir(&given).unwrap();
    std::fs::write(given.join("usage.json"), CODEX_USAGE).unwrap();
    let config = codex_with_a_home(&given, &named, &dir.path().join("starts"));
    let told = Arc::new(Mutex::new(Vec::new()));
    let seen = told.clone();
    let cwd = dir.path().to_path_buf();

    let client = Client
        .v1()
        .on_receive_notification(
            async move |notification: UsageLimitsChangedNotification, _cx| {
                seen.lock().unwrap().push(notification.usage.account);
                Ok(())
            },
            acp_adapter::acp::on_receive_notification!(),
        )
        .connect_with(acp_adapter::codex::adapter(config), async move |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            let session = cx
                .send_request(NewSessionRequest::new(cwd))
                .block_task()
                .await?;
            cx.send_request(PromptRequest::new(session.session_id, vec!["hi".into()]))
                .block_task()
                .await?;
            while told.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok::<_, Error>(told.lock().unwrap().clone())
        });
    let told = tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");

    assert_eq!(told[0], Some(given.to_string_lossy().into_owned()));
}

#[cfg(feature = "session-fork")]
#[tokio::test(flavor = "multi_thread")]
async fn a_codex_thread_is_forked_in_the_configuration_s_home() {
    use acp_adapter::acp::v1::schema::ForkSessionRequest;
    let dir = tempfile::tempdir().unwrap();
    let (given, named) = (dir.path().join("given"), dir.path().join("named"));
    let log = dir.path().join("starts");
    let mut config = codex_with_a_home(&given, &named, &log);
    config.check_version = false;
    let cwd = dir.path().to_path_buf();

    let client = Client
        .v1()
        .connect_with(acp_adapter::codex::adapter(config), async move |cx| {
            cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
                .block_task()
                .await?;
            cx.send_request(ForkSessionRequest::new("thr-listed", cwd))
                .block_task()
                .await?;
            Ok::<_, Error>(())
        });
    tokio::time::timeout(TIMEOUT, client)
        .await
        .expect("timed out")
        .expect("the connection failed");

    assert_eq!(
        starts(&log),
        [(
            "app-server".to_string(),
            format!("ACCOUNT=work CODEX_HOME={}", given.display())
        )]
    );
}

#[test]
fn a_codex_without_a_home_of_its_own_runs_in_the_one_its_environment_names() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("starts");
    let mut config = codex_with_a_home(dir.path(), &dir.path().join("named"), &log);
    config.home = None;

    config.login_command(false).command().status().unwrap();

    assert_eq!(
        starts(&log),
        [(
            "login".to_string(),
            format!(
                "ACCOUNT=work CODEX_HOME={}",
                dir.path().join("named").display()
            )
        )]
    );
}

#[cfg(feature = "v2")]
#[tokio::test(flavor = "multi_thread")]
async fn claude_session_processes_report_native_state_for_autonomous_work() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("state-starts");
    let mut config = ClaudeConfig::new(vec!["true".into()]);
    config.program = fixture("claude/fake-claude");
    config.config_dir = Some(dir.path().join("claude-config"));
    config.env = recording(&log, "work", "CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS");
    config
        .env
        .push(("CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS".into(), "0".into()));
    use_every_way(acp_adapter::claude::adapter(config), dir.path().into()).await;
    let starts = starts(&log);
    let (_, vars) = starts
        .iter()
        .find(|(args, _)| args.contains("--input-format"))
        .expect("the session process");
    assert!(
        vars.contains("CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1"),
        "{vars}"
    );
}
