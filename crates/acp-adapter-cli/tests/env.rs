//! `--env` and `--codex-home` as the agent sees them: stand-ins for the
//! agents record, for each time they are started, their arguments and the
//! variables `FAKE_ENV_NAMES` names in `FAKE_ENV_LOG`.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::InitializeRequest;
use agent_client_protocol::{AcpAgent, AcpAgentConfig, Client};

fn library_fixture(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../acp-adapter/tests/fixtures")
        .join(path)
}

/// `--env` arguments that make a stand-in record each start in `log`, with
/// `ACCOUNT` and `names`, and set `ACCOUNT` to `work`.
fn recording(log: &Path, names: &str) -> Vec<String> {
    [
        format!("FAKE_ENV_LOG={}", log.display()),
        format!("FAKE_ENV_NAMES=ACCOUNT {names}"),
        "ACCOUNT=work".to_string(),
    ]
    .into_iter()
    .flat_map(|pair| ["--env".to_string(), pair])
    .collect()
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

fn run(args: &[String]) {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_acp-adapter"))
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a_claude_login_a_client_runs_signs_in_with_the_environment_the_adapter_was_given() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("starts");
    let mut args = vec!["claude".to_string(), "--claude".to_string()];
    args.push(library_fixture("claude/fake-claude").display().to_string());
    args.extend(recording(&log, ""));
    args.extend(["--".into(), "--verbose".into(), "--login".into()]);

    run(&args);

    assert_eq!(
        starts(&log),
        [(
            "auth login --claudeai".to_string(),
            "ACCOUNT=work".to_string()
        )]
    );
}

#[test]
fn a_codex_login_signs_in_to_the_home_given_over_the_one_the_environment_names() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("starts");
    let home = dir.path().join("given");
    let mut args = vec!["codex".to_string(), "--codex".to_string()];
    args.push(library_fixture("codex/fake-codex").display().to_string());
    args.extend(recording(&log, "CODEX_HOME"));
    args.extend([
        "--env".into(),
        format!("CODEX_HOME={}", dir.path().join("named").display()),
        "--codex-home".into(),
        home.display().to_string(),
        "--login".into(),
        "--device-auth".into(),
    ]);

    run(&args);

    assert_eq!(
        starts(&log),
        [(
            "login --device-auth".to_string(),
            format!("ACCOUNT=work CODEX_HOME={}", home.display())
        )]
    );
}

#[test]
fn a_goose_set_up_runs_with_the_environment_the_adapter_was_given() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("starts");
    let script = dir.path().join("goose");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\tACCOUNT=%s\\n' \"$*\" \"$ACCOUNT\" >> {}\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let args = [
        "goose",
        "--goose",
        script.to_str().unwrap(),
        "--env",
        "ACCOUNT=work",
        "--login",
    ]
    .map(str::to_string);

    run(&args);

    assert_eq!(
        starts(&log),
        [("configure".to_string(), "ACCOUNT=work".to_string())]
    );
}

#[test]
fn an_acp_agent_s_own_sign_in_runs_with_the_environment_the_adapter_was_given() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("starts");
    let mut args = vec!["qwen".to_string(), "--qwen".to_string()];
    args.push(library_fixture("qwen/fake-qwen").display().to_string());
    args.extend(recording(&log, ""));
    args.extend(["--".into(), "--login=openai".into()]);

    run(&args);

    assert_eq!(
        starts(&log),
        [
            ("--acp".to_string(), "ACCOUNT=work".to_string()),
            ("--auth-type=openai".to_string(), "ACCOUNT=work".to_string()),
        ],
        "read the method, then sign in"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_the_adapter_serves_runs_with_the_environment_it_was_given() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("starts");
    let mut args = vec!["acp".to_string()];
    args.extend(recording(&log, ""));
    args.extend([
        "--".into(),
        library_fixture("qwen/fake-qwen").display().to_string(),
        "--acp".into(),
    ]);
    let agent = AcpAgent::new(AcpAgentConfig::new(env!("CARGO_BIN_EXE_acp-adapter")).args(args));

    let client = Client.v1().connect_with(agent, async |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        Ok(())
    });
    tokio::time::timeout(Duration::from_secs(30), client)
        .await
        .expect("timed out")
        .expect("the connection failed");

    assert_eq!(
        starts(&log),
        [("--acp".to_string(), "ACCOUNT=work".to_string())]
    );
}
