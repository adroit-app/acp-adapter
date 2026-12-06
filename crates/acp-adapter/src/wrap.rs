//! Agents that already speak ACP.
//!
//! [`adapter`] runs such an agent behind the adapter: acp-adapter is the
//! agent's ACP client, and serves the agent to its own client with the state
//! the adapter holds for every agent — prompts held and steered, permission
//! requests that always close, titles, history on reload. What the agent
//! can do is taken from what it advertises in `initialize`, never from its
//! name; the rest passes through as the agent says it.
//!
//! [`wrap`] passes an agent's ACP through unchanged instead.

pub mod process;
pub mod translate;

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;

use crate::acp::v1::schema::{AuthMethodTerminal, SessionInfo};
use crate::acp::{AcpAgent, AcpAgentConfig, BoxFuture};
use crate::adapter::{
    Adapter, AgentInfo, AgentLink, Backend, ListQuery, Open, Opened, SessionPage,
};
use crate::wrap::process::Launch;
use crate::wrap::translate::{Start, Translation};

/// The ACP Agent that runs `program` with `args` and passes its ACP through.
/// Connect it to a client like any other ACP agent.
pub fn wrap<I, S>(program: impl Into<std::path::PathBuf>, args: I) -> AcpAgent
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    AcpAgent::new(AcpAgentConfig::new(program).args(args))
}

/// How an agent that speaks ACP is run.
#[derive(Clone, Debug)]
pub struct WrapConfig {
    /// The agent's program, looked up on `PATH` when not a path.
    pub program: PathBuf,
    /// The arguments that make it speak ACP on its stdio.
    pub args: Vec<OsString>,
    /// The terminal methods that sign the agent in, offered to clients that
    /// run them. None by default: the agent's own sign-in methods run inside
    /// its ACP connection, which the adapter does not pass on.
    pub login_methods: Vec<AuthMethodTerminal>,
}

impl WrapConfig {
    pub fn new<I, S>(program: impl Into<PathBuf>, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        Self {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
            login_methods: Vec::new(),
        }
    }
}

/// An agent that speaks ACP behind the shared ACP agent.
pub struct WrapBackend {
    launch: Arc<dyn Launch>,
    info: AgentInfo,
}

/// The ACP Agent for the agent `config` runs. The agent is started once
/// first, to learn what it advertises; each session then runs it anew.
pub async fn adapter(config: WrapConfig) -> Result<Adapter<WrapBackend>, crate::acp::Error> {
    let launch = process::Command {
        program: config.program,
        args: config.args,
    };
    adapter_with(launch, config.login_methods).await
}

/// The ACP Agent for the agent `launch` reaches, such as one in-process.
pub async fn adapter_with(
    launch: impl Launch,
    login_methods: Vec<AuthMethodTerminal>,
) -> Result<Adapter<WrapBackend>, crate::acp::Error> {
    Ok(Adapter::new(WrapBackend::new(launch, login_methods).await?))
}

impl WrapBackend {
    /// The backend for the agent `launch` reaches, started once to learn
    /// what it advertises. A backend of an agent's own builds on it.
    pub async fn new(
        launch: impl Launch,
        login_methods: Vec<AuthMethodTerminal>,
    ) -> Result<Self, crate::acp::Error> {
        let launch: Arc<dyn Launch> = Arc::new(launch);
        let described =
            process::call(launch.as_ref(), &std::env::temp_dir(), None, json!(null)).await?;
        let info = translate::describe(&described, login_methods)?;
        Ok(Self { launch, info })
    }
}

impl Backend for WrapBackend {
    fn info(&self) -> AgentInfo {
        self.info.clone()
    }

    fn open(&self, open: Open) -> BoxFuture<'static, Result<Opened, crate::acp::Error>> {
        let launch = self.launch.clone();
        Box::pin(async move {
            let start = Start {
                cwd: open.cwd.clone(),
                mcp_servers: open.mcp_servers,
                load: open.load.then(|| open.session_id.clone()),
                client: open.client.clone(),
            };
            let session = process::open(
                launch.as_ref(),
                &open.cwd,
                Translation::new(start),
                open.client,
            )
            .await?;
            Ok(Opened {
                link: AgentLink {
                    commands: session.commands,
                    events: session.events,
                },
                history: session.opened.history,
                prompts: Vec::new(),
                session_id: Some(session.opened.id),
                // The agent offers its own config options; passing them through
                // is not served yet, so none are offered.
                config_options: Vec::new(),
            })
        })
    }

    fn logout(&self) -> BoxFuture<'static, Result<(), crate::acp::Error>> {
        let launch = self.launch.clone();
        Box::pin(async move {
            process::call(
                launch.as_ref(),
                &std::env::temp_dir(),
                Some("logout"),
                json!({}),
            )
            .await
            .map(|_| ())
        })
    }

    fn list_sessions(
        &self,
        query: ListQuery,
    ) -> BoxFuture<'static, Result<SessionPage, crate::acp::Error>> {
        let launch = self.launch.clone();
        Box::pin(async move {
            let mut params = json!({});
            if let Some(cwd) = &query.cwd {
                params["cwd"] = json!(cwd);
            }
            if let Some(cursor) = &query.cursor {
                params["cursor"] = json!(cursor);
            }
            let cwd = query.cwd.clone().unwrap_or_else(std::env::temp_dir);
            let result = process::call(launch.as_ref(), &cwd, Some("session/list"), params).await?;
            Ok(SessionPage {
                sessions: serde_json::from_value::<Vec<SessionInfo>>(result["sessions"].clone())
                    .unwrap_or_default(),
                next_cursor: result["nextCursor"].as_str().map(str::to_string),
            })
        })
    }
}
