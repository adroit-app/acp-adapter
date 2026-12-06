//! Signing an agent that speaks ACP in through the adapter with the
//! agent's own methods. A scripted agent in Gemini CLI's shape runs
//! in-process: it keeps the method it signed in with beyond its process, as
//! Gemini CLI keeps it in its settings, but a key the client gave only for
//! the process it was given to.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_adapter::acp::Client;
use acp_adapter::acp::schema::ProtocolVersion;
use acp_adapter::acp::v1::schema::{
    AuthCapabilities, AuthMethod, AuthMethodTerminal, AuthenticateRequest, ClientCapabilities,
    InitializeRequest, LogoutRequest, Meta, NewSessionRequest,
};
use acp_adapter::adapter::Backend;
use acp_adapter::wrap::WrapBackend;
use acp_adapter::wrap::process::{Launch, Pipe};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

const TIMEOUT: Duration = Duration::from_secs(10);

/// Every request an agent's process took: the process, the method, the
/// params.
type Seen = Arc<Mutex<Vec<(usize, String, Value)>>>;

/// What the scripted agent keeps between its processes.
#[derive(Clone, Default)]
struct Disk {
    /// The method it last signed in with.
    selected: Arc<Mutex<Option<String>>>,
    seen: Seen,
    processes: Arc<Mutex<usize>>,
}

impl Disk {
    /// The methods the process `process` took, in order.
    fn methods_of(&self, process: usize) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(each, _, _)| *each == process)
            .map(|(_, method, _)| method.clone())
            .collect()
    }

    /// The processes that took `method`.
    fn processes_taking(&self, method: &str) -> Vec<usize> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, each, _)| each == method)
            .map(|(process, _, _)| *process)
            .collect()
    }
}

impl Launch for Disk {
    fn launch(&self, _cwd: &Path) -> std::io::Result<Pipe> {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let process = {
            let mut processes = self.processes.lock().unwrap();
            *processes += 1;
            *processes
        };
        tokio::spawn(scripted(theirs, self.clone(), process));
        let (reader, writer) = tokio::io::split(ours);
        Ok(Pipe {
            reader: Box::new(reader),
            writer: Box::new(writer),
            child: None,
        })
    }
}

/// Signs in with `oauth-personal`, with `gemini-api-key` and the key in
/// `_meta`, and never with `vertex-ai`; opens a session only once signed in.
async fn scripted(pipe: DuplexStream, disk: Disk, process: usize) {
    let (reader, mut writer) = tokio::io::split(pipe);
    let mut lines = BufReader::new(reader).lines();
    let mut key: Option<String> = None;
    while let Ok(Some(line)) = lines.next_line().await {
        let message: Value = serde_json::from_str(&line).unwrap();
        let id = message["id"].clone();
        let params = &message["params"];
        let method = message["method"].as_str().unwrap_or_default().to_string();
        disk.seen
            .lock()
            .unwrap()
            .push((process, method.clone(), params.clone()));
        let missing = json!({ "jsonrpc": "2.0", "id": id, "error": {
            "code": -32000, "message": "Gemini API key is missing or not configured.",
        } });
        let reply = match method.as_str() {
            "initialize" => json!({ "jsonrpc": "2.0", "id": id, "result": {
                "protocolVersion": 1,
                "authMethods": [
                    { "id": "oauth-personal", "name": "Log in with Google",
                      "description": "Log in with your Google account" },
                    { "id": "gemini-api-key", "name": "Gemini API key",
                      "description": "Use an API key with Gemini Developer API",
                      "_meta": { "api-key": { "provider": "google" } } },
                    { "id": "vertex-ai", "name": "Vertex AI" },
                    { "id": "own-terminal", "name": "Its own terminal", "type": "terminal",
                      "args": ["--login"] },
                ],
                "agentInfo": { "name": "fake-gemini", "version": "1" },
                "agentCapabilities": { "loadSession": true, "auth": { "logout": {} } },
            } }),
            "logout" => {
                *disk.selected.lock().unwrap() = None;
                json!({ "jsonrpc": "2.0", "id": id, "result": {} })
            }
            "authenticate" => match params["methodId"].as_str() {
                Some("vertex-ai") => json!({ "jsonrpc": "2.0", "id": id, "error": {
                    "code": -32000, "message": "Vertex AI needs a project",
                } }),
                Some(method) => {
                    key = params["_meta"]["api-key"].as_str().map(str::to_string);
                    *disk.selected.lock().unwrap() = Some(method.to_string());
                    json!({ "jsonrpc": "2.0", "id": id, "result": {} })
                }
                None => continue,
            },
            "session/new" => {
                let selected = disk.selected.lock().unwrap().clone();
                match selected.as_deref() {
                    Some("oauth-personal") => {
                        json!({ "jsonrpc": "2.0", "id": id, "result": { "sessionId": "fake-1" } })
                    }
                    Some("gemini-api-key") if key.is_some() => {
                        json!({ "jsonrpc": "2.0", "id": id, "result": { "sessionId": "fake-1" } })
                    }
                    _ => missing,
                }
            }
            _ => continue,
        };
        let _ = writer.write_all(format!("{reply}\n").as_bytes()).await;
        let _ = writer.flush().await;
    }
}

async fn run(connection: impl Future<Output = Result<(), acp_adapter::acp::Error>>) {
    tokio::time::timeout(TIMEOUT, connection)
        .await
        .expect("timed out")
        .expect("the connection failed");
}

async fn adapter(disk: &Disk) -> impl acp_adapter::acp::ConnectTo<Client> {
    acp_adapter::wrap::adapter_with(disk.clone(), Vec::new())
        .await
        .expect("described")
}

fn ids(methods: &[AuthMethod]) -> Vec<String> {
    methods
        .iter()
        .map(|method| method.id().0.to_string())
        .collect()
}

#[tokio::test]
async fn the_agent_s_own_methods_are_offered_as_it_describes_them_but_not_its_terminal_logins() {
    let login = AuthMethodTerminal::new("adapter-login", "Log in").args(vec!["--login".into()]);
    let agent = acp_adapter::wrap::adapter_with(Disk::default(), vec![login])
        .await
        .expect("described");
    run(Client.v1().connect_with(agent, async |cx| {
        let init = cx
            .send_request(
                InitializeRequest::new(ProtocolVersion::V1).client_capabilities(
                    ClientCapabilities::new().auth(AuthCapabilities::new().terminal(true)),
                ),
            )
            .block_task()
            .await?;
        assert_eq!(
            ids(&init.auth_methods),
            [
                "oauth-personal",
                "gemini-api-key",
                "vertex-ai",
                "adapter-login"
            ],
            "a terminal login of the agent's own would rerun acp-adapter, not the agent"
        );
        let key = serde_json::to_value(&init.auth_methods[1]).unwrap();
        assert_eq!(key["_meta"], json!({ "api-key": { "provider": "google" } }));
        Ok(())
    }))
    .await;
}

#[tokio::test]
async fn a_backend_without_the_agent_s_own_sign_in_offers_only_the_given_logins() {
    let login = AuthMethodTerminal::new("adapter-login", "Log in").args(vec!["--login".into()]);
    let backend = WrapBackend::new(Disk::default(), vec![login])
        .await
        .expect("described")
        .without_own_sign_in();
    assert_eq!(ids(&backend.info().auth_methods), ["adapter-login"]);
}

#[tokio::test]
async fn signing_in_runs_on_a_connection_of_its_own_and_the_next_session_opens_without_it() {
    let disk = Disk::default();
    let agent = adapter(&disk).await;
    run(Client.v1().connect_with(agent, async |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let refused = cx
            .send_request(NewSessionRequest::new("/work"))
            .block_task()
            .await
            .expect_err("not signed in");
        assert_eq!(refused.code, acp_adapter::acp::Error::auth_required().code);
        cx.send_request(AuthenticateRequest::new("oauth-personal"))
            .block_task()
            .await?;
        let session = cx
            .send_request(NewSessionRequest::new("/work"))
            .block_task()
            .await?;
        assert_eq!(session.session_id.0.as_ref(), "fake-1");
        Ok(())
    }))
    .await;
    let signing_in = disk.processes_taking("authenticate");
    assert_eq!(signing_in.len(), 1, "signed in once");
    assert_eq!(
        disk.methods_of(signing_in[0]),
        ["initialize", "authenticate"]
    );
    let last = *disk.processes.lock().unwrap();
    assert_eq!(
        disk.methods_of(last),
        ["initialize", "session/new"],
        "a session the agent opens is not signed in again"
    );
}

#[tokio::test]
async fn a_session_the_agent_refuses_after_a_sign_in_gets_the_sign_in_with_the_client_s_meta_again()
{
    let disk = Disk::default();
    let agent = adapter(&disk).await;
    run(Client.v1().connect_with(agent, async |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let mut meta = Meta::new();
        meta.insert("api-key".into(), json!("key"));
        cx.send_request(AuthenticateRequest::new("gemini-api-key").meta(meta))
            .block_task()
            .await?;
        cx.send_request(NewSessionRequest::new("/work"))
            .block_task()
            .await?;
        Ok(())
    }))
    .await;
    let last = *disk.processes.lock().unwrap();
    assert_eq!(
        disk.methods_of(last),
        ["initialize", "session/new", "authenticate", "session/new"]
    );
    let seen = disk.seen.lock().unwrap();
    let again = seen
        .iter()
        .find(|(process, method, _)| *process == last && method == "authenticate")
        .unwrap();
    assert_eq!(
        again.2,
        json!({ "methodId": "gemini-api-key", "_meta": { "api-key": "key" } })
    );
}

#[tokio::test]
async fn a_failed_sign_in_is_the_agent_s_error_and_is_not_sent_again() {
    let disk = Disk::default();
    let agent = adapter(&disk).await;
    run(Client.v1().connect_with(agent, async |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let failed = cx
            .send_request(AuthenticateRequest::new("vertex-ai"))
            .block_task()
            .await
            .expect_err("refused");
        assert_eq!(failed.code, acp_adapter::acp::Error::auth_required().code);
        assert_eq!(failed.message, "Vertex AI needs a project");
        let refused = cx
            .send_request(NewSessionRequest::new("/work"))
            .block_task()
            .await
            .expect_err("still not signed in");
        assert_eq!(refused.code, acp_adapter::acp::Error::auth_required().code);
        Ok(())
    }))
    .await;
    assert_eq!(disk.processes_taking("authenticate").len(), 1);
}

#[tokio::test]
async fn signing_out_forgets_the_sign_in() {
    let disk = Disk::default();
    let agent = adapter(&disk).await;
    run(Client.v1().connect_with(agent, async |cx| {
        cx.send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await?;
        let mut meta = Meta::new();
        meta.insert("api-key".into(), json!("key"));
        cx.send_request(AuthenticateRequest::new("gemini-api-key").meta(meta))
            .block_task()
            .await?;
        cx.send_request(LogoutRequest::new()).block_task().await?;
        let refused = cx
            .send_request(NewSessionRequest::new("/work"))
            .block_task()
            .await
            .expect_err("signed out");
        assert_eq!(refused.code, acp_adapter::acp::Error::auth_required().code);
        Ok(())
    }))
    .await;
    assert_eq!(disk.processes_taking("authenticate").len(), 1);
}
