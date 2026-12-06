//! Pi in RPC mode for one session: started when the session opens, fed
//! what the translation says, and ended with the session.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use crate::adapter::{AgentCommand, AgentEvent};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;

use crate::pi::translate::{Pi, Ready, Step};

/// How Pi is started.
#[derive(Clone, Debug)]
pub struct Launch {
    /// The `pi` program.
    pub program: PathBuf,
    /// Every argument, `--mode rpc` included.
    pub args: Vec<OsString>,
    pub cwd: PathBuf,
    /// The environment Pi runs with, over the inherited one.
    pub env: crate::command::Env,
}

/// How long Pi may take to open a session, its extensions loaded.
const OPEN_TIMEOUT: Duration = Duration::from_secs(120);

/// How long Pi may take to shut down once its input closes.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// A running Pi.
pub struct Server {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
}

impl Server {
    /// Starts Pi as `launch` says.
    pub fn start(launch: &Launch) -> std::io::Result<Self> {
        let mut command = Command::new(&launch.program);
        crate::command::set(&mut command, &launch.env);
        let mut child = command
            .args(&launch.args)
            .current_dir(&launch.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!(target: "acp_adapter::pi", "{line}");
                }
            });
        }
        Ok(Self {
            stdin: child.stdin.take().expect("piped"),
            // Pi frames records by LF alone, as this reader splits them, so
            // a line separator inside a JSON string stays in its record.
            lines: BufReader::new(child.stdout.take().expect("piped")).lines(),
            child,
        })
    }

    /// Writes `commands`, one a line.
    pub async fn write(&mut self, commands: &[Value]) {
        for command in commands {
            let mut line = command.to_string();
            line.push('\n');
            if self.stdin.write_all(line.as_bytes()).await.is_err() {
                tracing::warn!("Pi stopped reading");
                return;
            }
        }
        if !commands.is_empty() {
            let _ = self.stdin.flush().await;
        }
    }

    /// The next record Pi wrote; `None` once it ended. Lines that are not
    /// JSON are skipped.
    pub async fn read(&mut self) -> Option<Value> {
        loop {
            match self.lines.next_line().await {
                Ok(Some(line)) => {
                    if let Ok(record) = serde_json::from_str(&line) {
                        return Some(record);
                    }
                }
                _ => return None,
            }
        }
    }

    /// Closes Pi's input, which asks it to shut down in order, and stops it
    /// if it has not ended soon after.
    async fn stop(self) {
        let Self {
            mut child, stdin, ..
        } = self;
        drop(stdin);
        if tokio::time::timeout(STOP_TIMEOUT, child.wait())
            .await
            .is_err()
        {
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
    }
}

/// A session's Pi, open.
pub struct Opened {
    pub server: Server,
    pub pi: Pi,
    pub ready: Ready,
    /// What the agent did while the session opened, told once it is.
    pub events: Vec<AgentEvent>,
}

/// Starts Pi and opens the session.
pub async fn open(launch: &Launch, mut pi: Pi) -> Result<Opened, crate::acp::Error> {
    let mut server = Server::start(launch).map_err(|error| {
        crate::acp::Error::internal_error().data(format!(
            "could not start {}: {error}",
            launch.program.display()
        ))
    })?;
    let mut events = Vec::new();
    let mut step = pi.begin();
    let opening = async {
        loop {
            server.write(&step.send).await;
            events.append(&mut step.events);
            if let Some(opened) = step.opened.take() {
                return opened;
            }
            step = match server.read().await {
                Some(record) => pi.message(&record),
                None => pi.exited(),
            };
        }
    };
    match tokio::time::timeout(OPEN_TIMEOUT, opening).await {
        Ok(Ok(ready)) => Ok(Opened {
            server,
            pi,
            ready,
            events,
        }),
        Ok(Err(error)) => {
            server.stop().await;
            Err(crate::acp::Error::internal_error().data(error))
        }
        Err(_) => {
            server.stop().await;
            Err(crate::acp::Error::internal_error()
                .data("Pi did not open the session in time".to_string()))
        }
    }
}

/// Drives one session's Pi until `commands` closes.
pub async fn drive(
    mut server: Server,
    mut pi: Pi,
    mut commands: mpsc::UnboundedReceiver<AgentCommand>,
    events: mpsc::UnboundedSender<AgentEvent>,
) {
    let mut alive = true;
    loop {
        let step: Step = tokio::select! {
            command = commands.recv() => match command {
                Some(command) => pi.command(command),
                None => break,
            },
            record = async {
                if alive { server.read().await } else { std::future::pending().await }
            } => match record {
                Some(record) => pi.message(&record),
                None => {
                    alive = false;
                    pi.exited()
                }
            },
        };
        if alive {
            server.write(&step.send).await;
        }
        for event in step.events {
            let _ = events.send(event);
        }
    }
    server.stop().await;
}
