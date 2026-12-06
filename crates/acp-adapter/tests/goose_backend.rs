//! Goose behind the adapter, as an ACP client sees it: a Goose that answers
//! as the recorded Goose does runs in-process over a pipe, and the client
//! talks to the adapter in front of it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use acp_adapter::acp::schema::ProtocolVersion;
use acp_adapter::acp::v1::schema::{AuthMethod, InitializeRequest, NewSessionRequest};
use acp_adapter::acp::{Client, ConnectTo};
use acp_adapter::goose::{self, auth};
use acp_adapter::wrap::process::{Launch, Pipe};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

const TIMEOUT: Duration = Duration::from_secs(10);

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/goose")
        .join(name)
}

/// What a Goose with no provider configured wrote, as recorded: its
/// answers to `initialize` and `session/new`, under the ids the adapter
/// gives those requests.
fn recorded() -> Vec<Value> {
    std::fs::read_to_string(fixture("unconfigured.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// Starts a Goose that answers every request as the recording does.
struct Unconfigured;

impl Launch for Unconfigured {
    fn launch(&self, _cwd: &Path) -> std::io::Result<Pipe> {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        tokio::spawn(answer(theirs, recorded()));
        let (reader, writer) = tokio::io::split(ours);
        Ok(Pipe {
            reader: Box::new(reader),
            writer: Box::new(writer),
            child: None,
        })
    }
}

async fn answer(pipe: DuplexStream, recorded: Vec<Value>) {
    let (reader, mut writer) = tokio::io::split(pipe);
    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let message: Value = serde_json::from_str(&line).unwrap();
        if message["method"].is_null() {
            continue;
        }
        let Some(reply) = recorded.iter().find(|reply| reply["id"] == message["id"]) else {
            continue;
        };
        let _ = writer.write_all(format!("{reply}\n").as_bytes()).await;
        let _ = writer.flush().await;
    }
}

async fn adapter() -> impl ConnectTo<Client> {
    goose::adapter_with(Unconfigured, auth::login_methods(&["goose".to_string()]))
        .await
        .expect("Goose described itself")
}

async fn run(connection: impl Future<Output = Result<(), acp_adapter::acp::Error>>) {
    tokio::time::timeout(TIMEOUT, connection)
        .await
        .expect("timed out")
        .expect("the connection failed");
}

#[test]
fn goose_runs_its_acp_with_the_arguments_after_it() {
    let mut config = goose::GooseConfig::new();
    config.args = vec!["--with-builtin".into(), "developer".into()];
    let command = config.command();
    assert_eq!(command.program, Path::new("goose"));
    assert_eq!(command.args, ["acp", "--with-builtin", "developer"]);
}

#[tokio::test]
async fn the_client_is_told_what_goose_advertises_and_how_to_set_it_up() {
    let agent = adapter().await;
    // A client that runs terminal login methods.
    let initialize: InitializeRequest = serde_json::from_value(json!({
        "protocolVersion": 1,
        "clientCapabilities": { "auth": { "terminal": true } },
    }))
    .unwrap();
    run(Client.v1().connect_with(agent, async |cx| {
        let init = cx.send_request(initialize).block_task().await?;
        let info = init.agent_info.expect("described");
        assert_eq!(info.title.as_deref(), Some("goose (acp-adapter)"));
        let capabilities = serde_json::to_value(&init.agent_capabilities).unwrap();
        assert_eq!(capabilities["loadSession"], true);
        assert!(capabilities["sessionCapabilities"]["list"].is_object());
        assert!(
            capabilities["auth"]["logout"].is_null(),
            "Goose does not sign out"
        );
        let ids: Vec<String> = init
            .auth_methods
            .iter()
            .map(|method| match method {
                AuthMethod::Terminal(terminal) => terminal.id.0.to_string(),
                other => panic!("not a terminal method: {other:?}"),
            })
            .collect();
        assert_eq!(ids, ["goose-configure"]);
        Ok(())
    }))
    .await;
}

#[tokio::test]
async fn a_goose_without_a_provider_refuses_a_session_as_needing_a_sign_in() {
    let agent = adapter().await;
    run(Client.v1().connect_with(agent, async |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let refused = cx
            .send_request(NewSessionRequest::new("/work"))
            .block_task()
            .await
            .expect_err("refused");
        assert_eq!(refused.code, acp_adapter::acp::Error::auth_required().code);
        assert_eq!(refused.data, Some(json!(auth::UNCONFIGURED)));
        Ok(())
    }))
    .await;
}
