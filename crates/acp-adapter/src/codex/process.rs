//! Codex's app server for one session: started when the session opens, fed
//! what the translation says, and ended with the session.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use crate::adapter::{AgentCommand, AgentEvent};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;

use crate::codex::translate::{Codex, Refused, Step, Thread};

/// How the app server is started.
#[derive(Clone, Debug)]
pub struct Launch {
    /// The `codex` program.
    pub program: PathBuf,
    /// Arguments for Codex before `app-server`, such as `-c key=value`.
    pub args: Vec<OsString>,
    pub cwd: PathBuf,
    /// The environment the app server runs with, over the inherited one.
    pub env: crate::command::Env,
}

/// How long the app server may take to open a thread, history included.
const OPEN_TIMEOUT: Duration = Duration::from_secs(120);

/// How long `codex --version` may take.
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the app server may take to end once its input closes. It first
/// waits for the requests it is answering, such as one for the usage limits,
/// which it asks its service: about a second in all, and more on a slow network.
const STOP_TIMEOUT: Duration = Duration::from_secs(3);

/// The arguments the app server is started with.
pub fn arguments(launch: &Launch) -> Vec<OsString> {
    let mut args = launch.args.clone();
    args.push("app-server".into());
    args
}

/// A running app server.
pub struct Server {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
}

impl Server {
    /// Starts `codex app-server` as `launch` says.
    pub fn start(launch: &Launch) -> std::io::Result<Self> {
        Self::start_with_stderr(launch, Stdio::piped())
    }

    fn start_with_stderr(launch: &Launch, stderr: Stdio) -> std::io::Result<Self> {
        let mut command = Command::new(&launch.program);
        crate::command::set(&mut command, &launch.env);
        command.args(arguments(launch)).current_dir(&launch.cwd);
        Self::spawn_with_stderr(command, stderr)
    }

    /// Starts the app server `command` runs.
    fn spawn(command: Command) -> std::io::Result<Self> {
        Self::spawn_with_stderr(command, Stdio::piped())
    }

    fn spawn_with_stderr(mut command: Command, stderr: Stdio) -> std::io::Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .kill_on_drop(true)
            .spawn()?;
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!(target: "acp_adapter::codex", "{line}");
                }
            });
        }
        Ok(Self {
            stdin: child.stdin.take().expect("piped"),
            lines: BufReader::new(child.stdout.take().expect("piped")).lines(),
            child,
        })
    }

    /// Writes `messages`, one a line.
    pub async fn write(&mut self, messages: &[Value]) {
        for message in messages {
            let mut line = message.to_string();
            line.push('\n');
            if self.stdin.write_all(line.as_bytes()).await.is_err() {
                tracing::warn!("Codex's app server stopped reading");
                return;
            }
        }
        if !messages.is_empty() {
            let _ = self.stdin.flush().await;
        }
    }

    /// The next message the app server wrote; `None` once it ended. Lines
    /// that are not JSON are skipped.
    pub async fn read(&mut self) -> Option<Value> {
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

    /// Kills an app server that has run nothing.
    async fn kill(mut self) {
        let _ = self.child.start_kill();
        let _ = self.child.wait().await;
    }

    /// Closes the app server's input, on which it ends the commands it runs
    /// and then itself, and kills it with them if it has not ended soon
    /// after. A kill alone would leave the commands running.
    async fn stop(self) {
        let Self {
            mut child,
            stdin,
            lines,
        } = self;
        drop(stdin);
        // What it still says is read, so that a full pipe does not hold it up.
        let mut said = lines.into_inner();
        let mut nowhere = tokio::io::sink();
        let ending = async {
            tokio::select! {
                _ = child.wait() => {}
                () = async {
                    let _ = tokio::io::copy(&mut said, &mut nowhere).await;
                    std::future::pending().await
                } => {}
            }
        };
        if tokio::time::timeout(STOP_TIMEOUT, ending).await.is_ok() {
            return;
        }
        tracing::warn!("Codex's app server did not end by itself");
        // Before the app server, under which its commands are found.
        #[cfg(unix)]
        if let Some(id) = child.id() {
            super::descendants::kill(id).await;
        }
        let _ = child.start_kill();
        let _ = child.wait().await;
    }
}

/// A session's app server with its thread open.
pub struct Opened {
    pub server: Server,
    pub codex: Codex,
    pub thread: Thread,
    /// What the agent did while the thread opened, told once the session is.
    pub events: Vec<AgentEvent>,
}

fn refused(refused: Refused) -> crate::acp::Error {
    match refused {
        Refused::NoThread(error) => crate::acp::Error::invalid_params().data(error),
        Refused::Failed(error) => crate::acp::Error::internal_error().data(error),
        Refused::SignedOut(error) => crate::acp::Error::auth_required().data(error),
    }
}

/// Starts the app server and opens the session's thread.
pub async fn open(launch: &Launch, mut codex: Codex) -> Result<Opened, crate::acp::Error> {
    let mut server = Server::start(launch).map_err(|error| {
        crate::acp::Error::internal_error().data(format!(
            "could not start {}: {error}",
            launch.program.display()
        ))
    })?;
    let mut events = Vec::new();
    let mut step = codex.begin();
    let opening = async {
        let mut thread = None;
        loop {
            server.write(&step.send).await;
            events.append(&mut step.events);
            if let Some(opened) = step.opened.take() {
                thread = Some(opened?);
            }
            if codex.options_ready()
                && let Some(thread) = thread.take()
            {
                return Ok(thread);
            }
            step = match server.read().await {
                Some(message) => codex.message(&message),
                None => {
                    return Err(Refused::Failed(
                        "Codex's app server ended before setup completed".into(),
                    ));
                }
            };
        }
    };
    let opened = tokio::time::timeout(OPEN_TIMEOUT, opening).await;
    match opened {
        Ok(Ok(thread)) => Ok(Opened {
            server,
            codex,
            thread,
            events,
        }),
        Ok(Err(error)) => {
            server.kill().await;
            Err(refused(error))
        }
        Err(_) => {
            server.kill().await;
            Err(crate::acp::Error::internal_error()
                .data("Codex's app server did not open the thread in time".to_string()))
        }
    }
}

/// Drives one session's app server until `commands` closes.
pub async fn drive(
    mut server: Server,
    mut codex: Codex,
    mut commands: mpsc::UnboundedReceiver<AgentCommand>,
    events: mpsc::UnboundedSender<AgentEvent>,
) {
    let mut alive = true;
    // Taken while the app server was being written to.
    let mut waiting = VecDeque::new();
    loop {
        let step: Step = tokio::select! {
            command = async {
                match waiting.pop_front() {
                    Some(command) => Some(command),
                    None => commands.recv().await,
                }
            } => match command {
                Some(command) => codex.command(command),
                None => break,
            },
            message = async {
                if alive { server.read().await } else { std::future::pending().await }
            } => match message {
                Some(message) => codex.message(&message),
                None => {
                    alive = false;
                    codex.exited()
                }
            },
        };
        if alive && !write_until_closed(&mut server, &step.send, &mut commands, &mut waiting).await
        {
            break;
        }
        for event in step.events {
            let _ = events.send(event);
        }
    }
    server.stop().await;
}

/// Writes `messages`, and meanwhile takes `commands` into `waiting`; `false`
/// when they closed first. An app server that stopped reading would otherwise
/// hold up the write, and with it the end of its session, for good.
async fn write_until_closed(
    server: &mut Server,
    messages: &[Value],
    commands: &mut mpsc::UnboundedReceiver<AgentCommand>,
    waiting: &mut VecDeque<AgentCommand>,
) -> bool {
    let writing = server.write(messages);
    tokio::pin!(writing);
    loop {
        tokio::select! {
            // What the app server takes at once is written even to close.
            biased;
            () = &mut writing => return true,
            command = commands.recv() => match command {
                Some(command) => waiting.push_back(command),
                None => return false,
            },
        }
    }
}

/// How long a one-off request may take, the app server's start included.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Starts an app server for one request outside any session, such as
/// listing threads, and gives its result.
pub async fn call(
    launch: &Launch,
    method: &str,
    params: Value,
) -> Result<Value, crate::acp::Error> {
    call_with_stderr(launch, method, params, Stdio::piped()).await
}

pub(super) async fn read_auth_status(launch: &Launch) -> crate::auth::SignIn {
    match call_with_stderr(
        launch,
        "account/read",
        serde_json::json!({"refreshToken":false}),
        Stdio::null(),
    )
    .await
    {
        Ok(account) => crate::codex::auth::sign_in(&account),
        Err(_) => crate::auth::SignIn::Unknown,
    }
}

async fn call_with_stderr(
    launch: &Launch,
    method: &str,
    params: Value,
    stderr: Stdio,
) -> Result<Value, crate::acp::Error> {
    let mut server = Server::start_with_stderr(launch, stderr).map_err(|error| {
        crate::acp::Error::internal_error().data(format!(
            "could not start {}: {error}",
            launch.program.display()
        ))
    })?;
    // A method that takes no parameters is sent none.
    let mut request = serde_json::json!({ "id": 2, "method": method });
    if !params.is_null() {
        request["params"] = params;
    }
    let calling = async {
        server
            .write(&[
                serde_json::json!({ "id": 1, "method": "initialize", "params": {
                "clientInfo": {
                    "name": crate::codex::translate::CLIENT_NAME,
                    "version": env!("CARGO_PKG_VERSION"),
                },
            } }),
            ])
            .await;
        loop {
            let message = server.read().await?;
            if message.get("method").is_some() {
                continue;
            }
            match message["id"].as_u64() {
                Some(1) => {
                    server
                        .write(&[
                            serde_json::json!({ "method": "initialized" }),
                            request.clone(),
                        ])
                        .await;
                }
                Some(2) => return Some(message),
                _ => {}
            }
        }
    };
    let answered = tokio::time::timeout(CALL_TIMEOUT, calling).await;
    server.kill().await;
    let message = match answered {
        Ok(Some(message)) => message,
        Ok(None) => {
            return Err(crate::acp::Error::internal_error().data(format!(
                "Codex's app server ended before answering {method}"
            )));
        }
        Err(_) => {
            return Err(crate::acp::Error::internal_error().data(format!(
                "Codex's app server did not answer {method} in time"
            )));
        }
    };
    match message.get("error") {
        Some(error)
            if let Some(thread) = request["params"]["threadId"].as_str()
                && lacks_thread(
                    error["code"].as_i64(),
                    error["message"].as_str().unwrap_or_default(),
                ) =>
        {
            Err(crate::acp::v1::schema::Error::session_not_found(thread.to_string()).into())
        }
        Some(error) => Err(crate::acp::Error::internal_error().data(
            error["message"]
                .as_str()
                .unwrap_or("the app server refused")
                .to_string(),
        )),
        None => Ok(message["result"].clone()),
    }
}

/// Whether an app server error says Codex has no such thread. Codex gives it
/// no code of its own, so its message is what tells.
fn lacks_thread(code: Option<i64>, message: &str) -> bool {
    matches!(code, Some(-32600 | -32602))
        && [
            "thread not found:",
            "thread not loaded:",
            "no rollout found for",
            "invalid thread id:",
        ]
        .iter()
        .any(|prefix| message.starts_with(prefix))
}

/// What `program --version`, run with `env`, prints.
pub async fn version(
    program: &Path,
    env: &[(OsString, OsString)],
) -> Result<String, crate::acp::Error> {
    let mut command = Command::new(program);
    crate::command::set(&mut command, env);
    let output = command
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(VERSION_TIMEOUT, output).await {
        Ok(Ok(output)) => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
        Ok(Err(error)) => Err(crate::acp::Error::internal_error()
            .data(format!("could not run {}: {error}", program.display()))),
        Err(_) => Err(crate::acp::Error::internal_error()
            .data(format!("`{} --version` did not finish", program.display()))),
    }
}

/// Asks `program`'s app server, run with `env` and signed in with the
/// directory `home` (`CODEX_HOME`, over the one `env` names; Codex's own
/// choice without either), how much of the account's usage limits is used.
/// No thread or turn is started.
pub async fn read_usage(
    program: &Path,
    home: Option<&Path>,
    env: &[(OsString, OsString)],
    timeout: Duration,
) -> Result<crate::usage::AccountUsage, crate::usage::UsageError> {
    use crate::codex::usage::{self, HOME_VAR};
    use crate::usage::{AccountUsage, UsageError};
    let env = crate::command::with_dir(env, HOME_VAR, home);
    let home = crate::command::var(&env, HOME_VAR).map(PathBuf::from);
    let home = home.as_deref();
    let mut command = Command::new(program);
    crate::command::set(&mut command, &env);
    command.arg("app-server").current_dir(std::env::temp_dir());
    let mut server = Server::spawn(command).map_err(|error| {
        UsageError::Failed(format!("could not run {}: {error}", program.display()))
    })?;
    let usage = |limits| AccountUsage {
        agent: "codex".into(),
        account: usage::account(home),
        limits,
    };
    let asking = async {
        let initialize = serde_json::json!({ "method": "initialize", "params": {
            "clientInfo": {
                "name": crate::codex::translate::CLIENT_NAME,
                "version": env!("CARGO_PKG_VERSION"),
            },
        } });
        ask(&mut server, 1, initialize)
            .await
            .map_err(|error| UsageError::Failed(error.message))?;
        server
            .write(&[serde_json::json!({ "method": "initialized" })])
            .await;
        let account =
            serde_json::json!({ "method": "account/read", "params": { "refreshToken": false } });
        let account = ask(&mut server, 2, account)
            .await
            .map_err(|error| UsageError::Failed(error.message))?;
        if crate::codex::auth::signed_out(&account) {
            return Err(UsageError::Failed("Codex is not signed in".into()));
        }
        if usage::api_key(&account) {
            return Ok(usage(Vec::new()));
        }
        let read = serde_json::json!({ "method": usage::METHOD, "params": null });
        Ok(usage(usage::limits(
            &ask(&mut server, 3, read)
                .await
                .map_err(|error| UsageError::Failed(error.message))?,
        )))
    };
    let read = tokio::time::timeout(timeout, asking)
        .await
        .unwrap_or_else(|_| {
            Err(UsageError::Failed(
                "Codex did not tell its usage in time".into(),
            ))
        });
    server.kill().await;
    read
}

/// Read native configuration and models without creating or loading a thread.
#[cfg(feature = "session-options")]
pub async fn read_options(
    launch: &Launch,
    cwd: &Path,
    resume: Option<&str>,
    model: Option<&str>,
    check_sign_in: bool,
) -> Result<Vec<crate::acp::v1::schema::SessionConfigOption>, crate::acp::Error> {
    use serde_json::json;
    let failed = |error: String| crate::acp::Error::internal_error().data(error);
    let mut server = Server::start(launch).map_err(|error| failed(error.to_string()))?;
    let reading = async {
        ask(&mut server, 1, json!({"method":"initialize", "params":{
            "clientInfo":{"name":crate::codex::translate::CLIENT_NAME, "version":env!("CARGO_PKG_VERSION")}
        }})).await.map_err(|error| failed(error.message))?;
        server.write(&[json!({"method":"initialized"})]).await;
        if check_sign_in {
            let account = ask(
                &mut server,
                2,
                json!({"method":"account/read", "params":{"refreshToken":false}}),
            )
            .await
            .map_err(|error| failed(error.message))?;
            if crate::codex::auth::signed_out(&account) {
                return Err(crate::acp::Error::auth_required().data("Codex is not signed in"));
            }
        }
        let config = ask(
            &mut server,
            3,
            json!({"method":"config/read", "params":{"cwd":cwd, "includeLayers":false}}),
        )
        .await
        .map_err(|error| failed(error.message))?;
        let mut models = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen = std::collections::HashSet::new();
        let mut id = 4;
        loop {
            let page = ask(
                &mut server,
                id,
                json!({"method":"model/list", "params":{"cursor":cursor}}),
            )
            .await
            .map_err(|error| failed(error.message))?;
            let rows = page["data"]
                .as_array()
                .ok_or_else(|| failed("Codex did not report its models".into()))?;
            models.extend(rows.iter().cloned());
            cursor = page["nextCursor"].as_str().map(str::to_owned);
            let Some(next) = &cursor else {
                break;
            };
            if !seen.insert(next.clone()) || seen.len() >= 100 {
                return Err(failed(
                    "Codex returned a cyclic or excessive model catalog".into(),
                ));
            }
            id += 1;
        }
        let saved = if let Some(thread) = resume {
            let saved = ask(
                &mut server,
                id + 1,
                json!({"method":"thread/read", "params":{"threadId":thread, "includeTurns":false}}),
            )
            .await
            .map_err(|error| {
                if lacks_thread(error.code, &error.message) {
                    crate::acp::v1::schema::Error::session_not_found(thread.to_string()).into()
                } else {
                    failed(error.message)
                }
            })?;
            if saved["thread"]["id"].as_str() != Some(thread) {
                return Err(failed(
                    "Codex returned another thread's configuration".into(),
                ));
            }
            Some(saved)
        } else {
            None
        };
        crate::codex::options::for_setup(&config, &json!({"data":models}), saved.as_ref(), model)
            .map_err(&failed)
    };
    let result = tokio::time::timeout(Duration::from_secs(10), reading)
        .await
        .unwrap_or_else(|_| Err(failed("Codex did not report its options in time".into())));
    server.kill().await;
    result
}

struct NativeError {
    #[cfg(feature = "session-options")]
    code: Option<i64>,
    message: String,
}

/// Sends `request` under `id` and gives its result, passing over what else
/// the app server says meanwhile.
async fn ask(server: &mut Server, id: u64, mut request: Value) -> Result<Value, NativeError> {
    request["id"] = id.into();
    let method = request["method"].as_str().unwrap_or_default().to_string();
    server.write(&[request]).await;
    loop {
        let Some(message) = server.read().await else {
            return Err(NativeError {
                #[cfg(feature = "session-options")]
                code: None,
                message: format!("Codex's app server ended before answering {method}"),
            });
        };
        if message.get("method").is_some() || message["id"].as_u64() != Some(id) {
            continue;
        }
        return match message.get("error") {
            Some(error) => Err(NativeError {
                #[cfg(feature = "session-options")]
                code: error["code"].as_i64(),
                message: error["message"]
                    .as_str()
                    .unwrap_or("the app server refused")
                    .to_string(),
            }),
            None => Ok(message["result"].clone()),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_server_is_started_after_codex_s_own_arguments() {
        let launch = Launch {
            program: "codex".into(),
            args: vec!["-c".into(), "model_reasoning_effort=high".into()],
            cwd: "/work".into(),
            env: Vec::new(),
        };
        assert_eq!(
            arguments(&launch),
            [
                OsString::from("-c"),
                OsString::from("model_reasoning_effort=high"),
                OsString::from("app-server"),
            ]
        );
    }
}
