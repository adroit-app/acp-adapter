//! Antigravity CLI arguments and terminal sign-in, without a real agent.
#![cfg(unix)]

#[test]
fn terminal_login_preserves_the_acp_subcommand_arguments_and_environment() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("agy");
    std::fs::write(&script, "#!/bin/sh\nprintf '%s\\n' \"$*\" \"$ACCOUNT\"\n").unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_acp-adapter"))
        .args(["antigravity", "--agy"])
        .arg(script)
        .args(["--env", "ACCOUNT=work", "--", "--sandbox", "--login"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "acp --sandbox --login\nwork\n"
    );
}

#[test]
fn library_configuration_runs_agy_acp_and_keeps_arguments_and_environment() {
    let mut config = acp_adapter::antigravity::config(["--sandbox"]);
    assert_eq!(config.program, std::path::Path::new("agy"));
    assert_eq!(config.args, ["acp", "--sandbox"]);
    assert!(config.login_methods.is_empty());
    config.env = acp_adapter::command::env([("ACCOUNT", "work")]);
    assert_eq!(config.command().env, config.env);
}

#[tokio::test(flavor = "multi_thread")]
async fn antigravity_advertises_its_capabilities_and_sign_ins_through_the_cli() {
    use agent_client_protocol::schema::ProtocolVersion;
    use agent_client_protocol::v1::schema::{
        AuthCapabilities, AuthMethod, ClientCapabilities, InitializeRequest,
    };
    use agent_client_protocol::{AcpAgent, AcpAgentConfig, Client};
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("starts");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../acp-adapter/tests/fixtures/antigravity/fake-agy");
    let agent = AcpAgent::new(
        AcpAgentConfig::new(env!("CARGO_BIN_EXE_acp-adapter")).args([
            "antigravity".to_string(),
            "--agy".into(),
            fixture.display().to_string(),
            "--env".into(),
            format!("FAKE_ENV_LOG={}", log.display()),
            "--env".into(),
            "ACCOUNT=work".into(),
            "--".into(),
            "--sandbox".into(),
        ]),
    );
    let client = Client.v1().connect_with(agent, async |cx| {
        let init = cx.send_request(InitializeRequest::new(ProtocolVersion::V1)
            .client_capabilities(ClientCapabilities::new().auth(AuthCapabilities::new().terminal(true))))
            .block_task().await?;
        assert_eq!(init.agent_info.unwrap().title.as_deref(), Some("Antigravity ACP Server (acp-adapter)"));
        assert!(init.agent_capabilities.load_session);
        assert!(init.agent_capabilities.prompt_capabilities.image);
        assert!(init.auth_methods.iter().any(|method| matches!(method, AuthMethod::Agent(login) if login.id.0.as_ref() == "oauth-personal")));
        let terminal: Vec<_> = init.auth_methods.iter().filter_map(|method| match method {
            AuthMethod::Terminal(login) => Some(login.args.clone()), _ => None,
        }).collect();
        assert_eq!(terminal, [vec!["--login".to_string()]]);
        Ok(())
    });
    tokio::time::timeout(std::time::Duration::from_secs(30), client)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(log).unwrap(),
        "acp --sandbox\twork\n"
    );
}

#[test]
fn a_failed_antigravity_terminal_login_fails_the_adapter() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_acp-adapter"))
        .args(["antigravity", "--agy", "/usr/bin/false", "--login"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("sign-in failed"));
}
