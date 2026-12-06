//! The agent's process for one session: started when the session opens,
//! fed what the translation says, its requests for the client forwarded,
//! and ended with the session.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, Lines};
use tokio::sync::{mpsc, oneshot};

use crate::adapter::{AgentCommand, AgentEvent, ClientSide};
use crate::wrap::translate::{self, Opened, Step, Translation};

/// How long the agent may take to start and open a session, history
/// included.
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(120);

/// How long a one-off request may take, the agent's start included.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// How long an agent that closes sessions may take to close one before its
/// process is ended anyway.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long signing in may take: the user finishes it in a browser or
/// elsewhere the adapter cannot see.
pub const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// How the agent is reached: a fresh connection to it each time.
pub trait Launch: Send + Sync + 'static {
    /// Starts the agent in `cwd`.
    fn launch(&self, cwd: &Path) -> std::io::Result<Pipe>;
}

/// A started agent: what it writes, what it reads, and its process, which
/// ends when the pipe is dropped.
pub struct Pipe {
    pub reader: Box<dyn AsyncRead + Send + Unpin>,
    pub writer: Box<dyn AsyncWrite + Send + Unpin>,
    pub child: Option<tokio::process::Child>,
}

/// An agent run as a program speaking ACP on its stdio.
#[derive(Clone, Debug)]
pub struct Command {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// The environment the agent runs with, over the inherited one.
    pub env: crate::command::Env,
}

impl Launch for Command {
    fn launch(&self, cwd: &Path) -> std::io::Result<Pipe> {
        let mut command = tokio::process::Command::new(&self.program);
        crate::command::set(&mut command, &self.env);
        let mut child = command
            .args(&self.args)
            .current_dir(cwd)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!(target: "acp_adapter::wrap", "{line}");
                }
            });
        }
        Ok(Pipe {
            writer: Box::new(child.stdin.take().expect("piped")),
            reader: Box::new(child.stdout.take().expect("piped")),
            child: Some(child),
        })
    }
}

/// A connection to a running agent.
struct Agent {
    writer: Box<dyn AsyncWrite + Send + Unpin>,
    lines: Lines<BufReader<Box<dyn AsyncRead + Send + Unpin>>>,
    child: Option<tokio::process::Child>,
}

impl Agent {
    fn new(pipe: Pipe) -> Self {
        Self {
            writer: pipe.writer,
            lines: BufReader::new(pipe.reader).lines(),
            child: pipe.child,
        }
    }

    /// Writes `messages`, one a line.
    async fn write(&mut self, messages: &[Value]) {
        for message in messages {
            let mut line = message.to_string();
            line.push('\n');
            if self.writer.write_all(line.as_bytes()).await.is_err() {
                tracing::warn!("the agent stopped reading");
                return;
            }
        }
        if !messages.is_empty() {
            let _ = self.writer.flush().await;
        }
    }

    /// The next message the agent wrote; `None` once it ended. Lines that
    /// are not JSON, such as an agent's stray logging, are skipped.
    async fn read(&mut self) -> Option<Value> {
        loop {
            match self.lines.next_line().await {
                Ok(Some(line)) => {
                    if let Ok(message) = serde_json::from_str(&line) {
                        return Some(message);
                    }
                }
                _ => return None,
            }
        }
    }

    async fn stop(mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
    }
}

fn not_started(error: std::io::Error) -> crate::acp::Error {
    crate::acp::Error::internal_error().data(format!("could not start the agent: {error}"))
}

/// The session as it opened: the link's ends and what the agent replayed.
pub struct Session {
    pub opened: Opened,
    pub commands: mpsc::UnboundedSender<AgentCommand>,
    pub events: mpsc::UnboundedReceiver<AgentEvent>,
}

/// Starts the agent and opens the session `translation` opens on it. The
/// agent then runs until the session's commands end.
pub async fn open(
    launch: &dyn Launch,
    cwd: &Path,
    translation: Translation,
    client: ClientSide,
) -> Result<Session, crate::acp::Error> {
    let agent = Agent::new(launch.launch(cwd).map_err(not_started)?);
    let (commands, commanded) = mpsc::unbounded_channel();
    let (events, received) = mpsc::unbounded_channel();
    let (opened, opening) = oneshot::channel();
    tokio::spawn(drive(agent, translation, client, commanded, events, opened));
    match tokio::time::timeout(OPEN_TIMEOUT, opening).await {
        Ok(Ok(Ok(opened))) => Ok(Session {
            opened,
            commands,
            events: received,
        }),
        Ok(Ok(Err(error))) => Err(error),
        Ok(Err(_)) => {
            Err(crate::acp::Error::internal_error()
                .data("the agent ended before the session opened"))
        }
        Err(_) => {
            Err(crate::acp::Error::internal_error()
                .data("the agent did not open the session in time"))
        }
    }
}

/// Runs one session's agent: what it writes goes through the translation,
/// its requests for the client to the client, and the session's commands to
/// it, until the commands end or the session could not open.
async fn drive(
    mut agent: Agent,
    mut translation: Translation,
    client: ClientSide,
    mut commands: mpsc::UnboundedReceiver<AgentCommand>,
    events: mpsc::UnboundedSender<AgentEvent>,
    opened: oneshot::Sender<Result<Opened, crate::acp::Error>>,
) {
    let (replies, mut replied) = mpsc::unbounded_channel::<(Value, _)>();
    let mut opened = Some(opened);
    let mut alive = true;
    let mut step: Step = translation.begin();
    loop {
        if alive {
            agent.write(&step.send).await;
        }
        for event in step.events {
            let _ = events.send(event);
        }
        for call in step.calls {
            let asking = client.call(&call.method, call.params);
            let replies = replies.clone();
            tokio::spawn(async move {
                let _ = replies.send((call.id, asking.await));
            });
        }
        if let Some(outcome) = step.opened {
            let failed = outcome.is_err();
            if let Some(opened) = opened.take() {
                let _ = opened.send(outcome);
            }
            if failed {
                break;
            }
        }
        step = tokio::select! {
            command = commands.recv() => match command {
                Some(command) => translation.command(command),
                None => {
                    if alive {
                        close(&mut agent, &mut translation).await;
                    }
                    break;
                }
            },
            Some((id, answer)) = replied.recv() => translation.replied(id, answer),
            message = async {
                if alive { agent.read().await } else { std::future::pending().await }
            } => match message {
                Some(message) => translation.message(&message),
                None => {
                    alive = false;
                    translation.exited()
                }
            },
        };
    }
    agent.stop().await;
}

/// Closes the session on the agent, for an agent that closes sessions, and
/// waits a while for it to answer. What it says meanwhile is for no one.
async fn close(agent: &mut Agent, translation: &mut Translation) {
    agent.write(&translation.close().send).await;
    let closing = async {
        while translation.closing() {
            let Some(message) = agent.read().await else {
                return;
            };
            agent.write(&translation.message(&message).send).await;
        }
    };
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, closing).await;
}

/// Starts the agent outside any session, initializes it, sends it `method`
/// with `params` when `method` is given, and gives the result of whichever
/// came last: `initialize`'s or the method's.
pub async fn call(
    launch: &dyn Launch,
    cwd: &Path,
    method: Option<&str>,
    params: Value,
) -> Result<Value, crate::acp::Error> {
    call_within(launch, cwd, method, params, CALL_TIMEOUT).await
}

/// [`call`], given `timeout` to answer in.
pub async fn call_within(
    launch: &dyn Launch,
    cwd: &Path,
    method: Option<&str>,
    params: Value,
    timeout: Duration,
) -> Result<Value, crate::acp::Error> {
    let mut agent = Agent::new(launch.launch(cwd).map_err(not_started)?);
    let mut initialize = translate::initialize_params(&ClientSide::default());
    // The adapter offers the agent's terminal sign-ins as its own, and an
    // agent advertises them only to a client that says it runs them.
    initialize["clientCapabilities"]["auth"] = json!({ "terminal": true });
    let calling = async {
        agent
            .write(&[json!({
                "jsonrpc": "2.0", "id": 0, "method": "initialize",
                "params": initialize,
            })])
            .await;
        loop {
            let message = agent.read().await?;
            if let (Some(_), Some(id)) = (message["method"].as_str(), message.get("id")) {
                // Nothing is offered outside a session.
                agent
                    .write(&[json!({ "jsonrpc": "2.0", "id": id,
                        "error": crate::acp::Error::method_not_found() })])
                    .await;
                continue;
            }
            match (message["id"].as_u64(), method) {
                (Some(0), Some(method)) if message.get("error").is_none() => {
                    if message["result"]["protocolVersion"] != translate::PROTOCOL {
                        let refused = crate::acp::Error::internal_error().data(format!(
                            "the agent speaks ACP {}; acp-adapter speaks v{} to it",
                            message["result"]["protocolVersion"],
                            translate::PROTOCOL
                        ));
                        return Some(json!({ "error": refused }));
                    }
                    agent
                        .write(&[json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })])
                        .await;
                }
                (Some(0), None) | (Some(0), Some(_)) | (Some(1), Some(_)) => return Some(message),
                _ => {}
            }
        }
    };
    let answered = tokio::time::timeout(timeout, calling).await;
    agent.stop().await;
    let message = match answered {
        Ok(Some(message)) => message,
        Ok(None) => {
            return Err(
                crate::acp::Error::internal_error().data("the agent ended before it answered")
            );
        }
        Err(_) => {
            return Err(
                crate::acp::Error::internal_error().data("the agent did not answer in time")
            );
        }
    };
    match message.get("error") {
        Some(error) => Err(serde_json::from_value(error.clone())
            .unwrap_or_else(|_| crate::acp::Error::internal_error().data(error.clone()))),
        None => Ok(message["result"].clone()),
    }
}
