//! The permission prompt tool Claude Code is given: a small MCP server on
//! stdio with one tool, `approve`, that relays each call to the adapter over
//! a local socket and returns the adapter's answer as the tool's result.
//!
//! Claude Code starts the server itself, from the MCP configuration the
//! adapter writes; the server is the adapter's own program run with the
//! bridge's address (see [`crate::claude::ClaudeConfig::permission_helper`]).

use std::path::Path;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

/// The server's name in Claude Code's MCP configuration.
pub const SERVER: &str = "acp-adapter-permission";

/// The tool's full name, as `--permission-prompt-tool` takes it.
pub const TOOL: &str = "mcp__acp-adapter-permission__approve";

/// The MCP protocol version answered when the client names none.
const MCP_VERSION: &str = "2025-06-18";

pub type Reader = Box<dyn AsyncRead + Send + Unpin>;
pub type Writer = Box<dyn AsyncWrite + Send + Unpin>;

/// The adapter's end of the bridge: where the server's calls come in.
pub struct Listener {
    #[cfg(unix)]
    inner: tokio::net::UnixListener,
    #[cfg(not(unix))]
    inner: tokio::net::TcpListener,
    address: String,
}

impl Listener {
    /// Listens in `dir`, a directory private to the adapter. On Unix this is
    /// a socket in `dir`; elsewhere a loopback port, as Windows has no Unix
    /// sockets that tokio serves.
    pub fn bind(dir: &Path) -> std::io::Result<Self> {
        #[cfg(unix)]
        {
            let path = dir.join("permission.sock");
            let inner = tokio::net::UnixListener::bind(&path)?;
            Ok(Self {
                inner,
                address: path.to_string_lossy().into_owned(),
            })
        }
        #[cfg(not(unix))]
        {
            let _ = dir;
            let inner = std::net::TcpListener::bind(("127.0.0.1", 0))?;
            inner.set_nonblocking(true)?;
            let address = inner.local_addr()?.to_string();
            Ok(Self {
                inner: tokio::net::TcpListener::from_std(inner)?,
                address,
            })
        }
    }

    /// The address [`serve`] is given to reach this listener.
    pub fn address(&self) -> &str {
        &self.address
    }

    pub async fn accept(&self) -> std::io::Result<(Reader, Writer)> {
        let (stream, _) = self.inner.accept().await?;
        let (read, write) = tokio::io::split(stream);
        Ok((Box::new(read), Box::new(write)))
    }
}

async fn connect(address: &str) -> std::io::Result<(Reader, Writer)> {
    #[cfg(unix)]
    let stream = tokio::net::UnixStream::connect(address).await?;
    #[cfg(not(unix))]
    let stream = tokio::net::TcpStream::connect(address).await?;
    let (read, write) = tokio::io::split(stream);
    Ok((Box::new(read), Box::new(write)))
}

/// Serves the tool on `input` and `output` until `input` ends, asking the
/// adapter at `address` for each answer.
pub async fn serve(
    address: &str,
    input: impl AsyncRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
) -> std::io::Result<()> {
    let mut lines = BufReader::new(input).lines();
    while let Some(line) = lines.next_line().await? {
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(id) = request.get("id").cloned() else {
            // A notification, such as `notifications/initialized`.
            continue;
        };
        let result = match request["method"].as_str() {
            Some("initialize") => Ok(json!({
                "protocolVersion": request["params"]["protocolVersion"].as_str().unwrap_or(MCP_VERSION),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": SERVER, "version": env!("CARGO_PKG_VERSION") },
            })),
            Some("ping") => Ok(json!({})),
            Some("tools/list") => Ok(json!({ "tools": [{
                "name": "approve",
                "description": "Asks the user, through the ACP client, whether a tool may run.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "tool_name": { "type": "string" },
                        "input": { "type": "object" },
                        "tool_use_id": { "type": "string" },
                    },
                    "required": ["tool_name", "input"],
                },
            }] })),
            Some("tools/call") if request["params"]["name"] == "approve" => {
                let arguments = &request["params"]["arguments"];
                let decision = ask(address, arguments).await.unwrap_or_else(|error| {
                    json!({
                        "behavior": "deny",
                        "message": format!("acp-adapter could not ask the user: {error}"),
                    })
                });
                Ok(json!({ "content": [{ "type": "text", "text": decision.to_string() }] }))
            }
            _ => Err(json!({ "code": -32601, "message": "no such method" })),
        };
        let reply = match result {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(error) => json!({ "jsonrpc": "2.0", "id": id, "error": error }),
        };
        let mut line = reply.to_string();
        line.push('\n');
        output.write_all(line.as_bytes()).await?;
        output.flush().await?;
    }
    Ok(())
}

/// The adapter's answer to one call: the permission prompt tool's result,
/// `{"behavior": "allow" | "deny", …}`.
async fn ask(address: &str, arguments: &Value) -> std::io::Result<Value> {
    let (read, mut write) = connect(address).await?;
    let mut line = arguments.to_string();
    line.push('\n');
    write.write_all(line.as_bytes()).await?;
    write.flush().await?;
    let mut answer = String::new();
    BufReader::new(read).read_line(&mut answer).await?;
    serde_json::from_str(&answer).map_err(std::io::Error::other)
}

/// Reads one call relayed by [`serve`] from the bridge.
pub async fn read_call(read: Reader) -> std::io::Result<Value> {
    let mut line = String::new();
    BufReader::new(read).read_line(&mut line).await?;
    serde_json::from_str(&line).map_err(std::io::Error::other)
}

/// Writes the answer to a call back over the bridge.
pub async fn write_reply(mut write: Writer, reply: &Value) -> std::io::Result<()> {
    let mut line = reply.to_string();
    line.push('\n');
    write.write_all(line.as_bytes()).await?;
    write.flush().await
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use tokio::io::duplex;

    #[tokio::test]
    async fn a_tool_call_is_relayed_to_the_adapter_and_its_answer_returned() {
        let dir = tempfile::tempdir().unwrap();
        let listener = Listener::bind(dir.path()).unwrap();
        let address = listener.address().to_string();
        let adapter = tokio::spawn(async move {
            let (read, write) = listener.accept().await.unwrap();
            let call = read_call(read).await.unwrap();
            assert_eq!(call["tool_name"], "Bash");
            write_reply(write, &json!({ "behavior": "deny", "message": "no" }))
                .await
                .unwrap();
        });
        let (mut client, server) = duplex(4096);
        let (server_read, server_write) = tokio::io::split(server);
        let serving = tokio::spawn(async move { serve(&address, server_read, server_write).await });
        let call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
            "name": "approve", "arguments": { "tool_name": "Bash", "input": { "command": "ls" } } } });
        client
            .write_all(format!("{call}\n").as_bytes())
            .await
            .unwrap();
        let (read, write) = tokio::io::split(client);
        let mut lines = BufReader::new(read).lines();
        let reply: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(text).unwrap(),
            json!({ "behavior": "deny", "message": "no" })
        );
        adapter.await.unwrap();
        drop(write);
        drop(lines);
        serving.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn the_server_names_its_one_tool() {
        let (mut client, server) = duplex(4096);
        let (server_read, server_write) = tokio::io::split(server);
        let serving =
            tokio::spawn(async move { serve("/nowhere", server_read, server_write).await });
        client
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-06-18\"}}\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n")
            .await
            .unwrap();
        let (read, write) = tokio::io::split(client);
        let mut lines = BufReader::new(read).lines();
        let init: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], SERVER);
        let tools: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(tools["result"]["tools"][0]["name"], "approve");
        drop(write);
        drop(lines);
        serving.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn an_adapter_that_cannot_be_reached_denies_the_call() {
        let (mut client, server) = duplex(4096);
        let (server_read, server_write) = tokio::io::split(server);
        let serving = tokio::spawn(async move {
            serve("/nowhere/permission.sock", server_read, server_write).await
        });
        client
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"approve\",\"arguments\":{\"tool_name\":\"Bash\",\"input\":{}}}}\n")
            .await
            .unwrap();
        let (read, write) = tokio::io::split(client);
        let mut lines = BufReader::new(read).lines();
        let reply: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(text).unwrap()["behavior"],
            "deny"
        );
        drop(write);
        drop(lines);
        serving.await.unwrap().unwrap();
    }
}
