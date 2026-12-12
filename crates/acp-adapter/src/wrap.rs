//! Agents that already speak ACP.
//!
//! [`adapter`] runs such an agent behind the adapter: acp-adapter is the
//! agent's ACP client, and serves the agent to its own client with the state
//! the adapter holds for every agent — prompts held, permission
//! requests that always close, titles, history on reload. What the agent
//! can do is taken from what it advertises in `initialize`, never from its
//! name; the rest passes through as the agent says it.
//!
//! [`wrap`] passes an agent's ACP through unchanged instead.

pub mod process;
pub mod translate;

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::acp::v1::schema::{AuthMethod, AuthMethodId, AuthMethodTerminal, Meta, SessionInfo};
use crate::acp::{AcpAgent, AcpAgentConfig, BoxFuture};
use crate::adapter::{
    Adapter, AgentInfo, AgentLink, Backend, HistoryEntry, ListQuery, Open, Opened, SessionPage,
};
use crate::command::Env;
/// The command that signs an agent in; kept here, where it was first given.
pub use crate::command::LoginCommand;
use crate::links::{self, Images};
use crate::wrap::process::Launch;
use crate::wrap::translate::{Start, Translation};

/// How an agent that advertises images is given the image a prompt links
/// to: its bytes, up to what the strictest model API behind it may take.
const IMAGES: Images = Images::Data {
    max: links::ANTHROPIC_IMAGE_MAX,
};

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
    /// Terminal methods that sign the agent in, offered to clients that run
    /// them beside the methods the agent runs itself. None by default.
    pub login_methods: Vec<AuthMethodTerminal>,
    /// Offers the terminal sign-in methods the agent advertises as the
    /// program's own, after [`Self::login_methods`]: a client appends these
    /// arguments and `--login=<id>` to the command it starts the program
    /// with, and the program runs [`login_command`]. None by default: only
    /// the program embedding the adapter knows how its command takes them.
    pub login_prefix: Option<Vec<String>>,
    /// The environment every start of the agent runs with, over the
    /// inherited one: to read what it advertises, for sessions, one-off
    /// requests and its terminal sign-ins ([`login_command`]).
    pub env: Env,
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
            login_prefix: None,
            env: Env::new(),
        }
    }

    /// How the agent is started to speak ACP.
    pub fn command(&self) -> process::Command {
        process::Command {
            program: self.program.clone(),
            args: self.args.clone(),
            env: self.env.clone(),
        }
    }
}

/// An agent that speaks ACP behind the shared ACP agent.
pub struct WrapBackend {
    launch: Arc<dyn Launch>,
    info: AgentInfo,
    /// The `authenticate` parameters of the last sign-in that succeeded,
    /// until a sign-out.
    signed_in: Arc<Mutex<Option<Value>>>,
}

/// The ACP Agent for the agent `config` runs. The agent is started once
/// first, to learn what it advertises; each session then runs it anew.
pub async fn adapter(config: WrapConfig) -> Result<Adapter<WrapBackend>, crate::acp::Error> {
    let backend = WrapBackend::with_login_prefix(
        config.command(),
        config.login_methods,
        config.login_prefix.as_deref(),
    )
    .await?;
    Ok(Adapter::new(backend))
}

/// The ACP Agent for the agent `launch` reaches, such as one in-process.
pub async fn adapter_with(
    launch: impl Launch,
    login_methods: Vec<AuthMethodTerminal>,
) -> Result<Adapter<WrapBackend>, crate::acp::Error> {
    Ok(Adapter::new(WrapBackend::new(launch, login_methods).await?))
}

/// The command that signs the agent in with its terminal method `method`,
/// to run in a terminal: the agent's program with the method's arguments,
/// and the configuration's environment with the method's own over it. The
/// agent is started once to read its methods.
pub async fn login_command(
    config: &WrapConfig,
    method: &str,
) -> Result<LoginCommand, crate::acp::Error> {
    let described =
        process::call(&config.command(), &std::env::temp_dir(), None, json!(null)).await?;
    let login = translate::terminal_logins(&described)
        .into_iter()
        .find(|login| *login.id.0 == *method)
        .ok_or_else(|| {
            crate::acp::Error::invalid_params()
                .data(format!("the agent offers no terminal sign-in `{method}`"))
        })?;
    // The arguments that make the agent speak ACP are left out: run with
    // them, the agent serves ACP on the terminal instead of signing in.
    Ok(LoginCommand {
        program: config.program.clone(),
        args: login.args,
        env: login_env(&config.env, &login.env),
    })
}

/// The environment a terminal sign-in runs with: the configuration's, then
/// the method's own, which the agent says the method needs, by name.
fn login_env(config: &[(OsString, OsString)], method: &HashMap<String, String>) -> Env {
    let mut own: Vec<_> = method.iter().collect();
    own.sort();
    config
        .iter()
        .cloned()
        .chain(
            own.into_iter()
                .map(|(key, value)| (key.into(), value.into())),
        )
        .collect()
}

impl WrapBackend {
    /// The backend for the agent `launch` reaches, started once to learn
    /// what it advertises. A backend of an agent's own builds on it. The
    /// agent's own terminal sign-ins are left out; see
    /// [`Self::with_login_prefix`].
    pub async fn new(
        launch: impl Launch,
        login_methods: Vec<AuthMethodTerminal>,
    ) -> Result<Self, crate::acp::Error> {
        Self::with_login_prefix(launch, login_methods, None).await
    }

    /// [`Self::new`], offering the agent's own terminal sign-ins after
    /// `login_methods` as the program's, as [`WrapConfig::login_prefix`]
    /// says, when `login_prefix` is given.
    pub async fn with_login_prefix(
        launch: impl Launch,
        login_methods: Vec<AuthMethodTerminal>,
        login_prefix: Option<&[String]>,
    ) -> Result<Self, crate::acp::Error> {
        let launch: Arc<dyn Launch> = Arc::new(launch);
        let described =
            process::call(launch.as_ref(), &std::env::temp_dir(), None, json!(null)).await?;
        let mut login_methods = login_methods;
        if let Some(prefix) = login_prefix {
            login_methods.extend(translate::carried_logins(&described, prefix));
        }
        let info = translate::describe(&described, login_methods)?;
        Ok(Self {
            launch,
            info,
            signed_in: Arc::default(),
        })
    }

    /// The backend without the sign-in methods the agent runs itself, for
    /// an agent whose methods only tell the user to sign in elsewhere.
    pub fn without_own_sign_in(mut self) -> Self {
        self.info
            .auth_methods
            .retain(|method| matches!(method, AuthMethod::Terminal(_)));
        self
    }
}

impl Backend for WrapBackend {
    fn info(&self) -> AgentInfo {
        self.info.clone()
    }

    fn open(&self, open: Open) -> BoxFuture<'static, Result<Opened, crate::acp::Error>> {
        let launch = self.launch.clone();
        let sign_in = self.signed_in.lock().ok().and_then(|kept| kept.clone());
        let image = self.info.image;
        Box::pin(async move {
            let start = Start {
                cwd: open.cwd.clone(),
                mcp_servers: open.mcp_servers,
                load: open.load.then(|| open.session_id.clone()),
                fork: open.fork.clone(),
                replay: open.replay,
                client: open.client.clone(),
                sign_in,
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
                    // An agent that takes no images keeps the link, which
                    // it can still follow to the file.
                    commands: if image {
                        links::attaching(session.commands, IMAGES)
                    } else {
                        session.commands
                    },
                    events: session.events,
                },
                history: session
                    .opened
                    .history
                    .into_iter()
                    .map(HistoryEntry::from)
                    .collect(),
                prompts: Vec::new(),
                session_id: Some(session.opened.id),
                config_options: session.opened.config_options,
            })
        })
    }

    fn logout(&self) -> BoxFuture<'static, Result<(), crate::acp::Error>> {
        let launch = self.launch.clone();
        let signed_in = self.signed_in.clone();
        Box::pin(async move {
            process::call(
                launch.as_ref(),
                &std::env::temp_dir(),
                Some("logout"),
                json!({}),
            )
            .await?;
            if let Ok(mut kept) = signed_in.lock() {
                *kept = None;
            }
            Ok(())
        })
    }

    fn authenticate(
        &self,
        method: AuthMethodId,
        meta: Option<Meta>,
    ) -> BoxFuture<'static, Result<(), crate::acp::Error>> {
        let launch = self.launch.clone();
        let signed_in = self.signed_in.clone();
        Box::pin(async move {
            let mut params = json!({ "methodId": method.0 });
            if let Some(meta) = meta {
                params["_meta"] = meta.into();
            }
            // Signing in runs once, on a connection of its own; a session's
            // process gets it again only when it refuses as not signed in,
            // since running it anyway may ask the user again.
            process::call_within(
                launch.as_ref(),
                &std::env::temp_dir(),
                Some("authenticate"),
                params.clone(),
                process::SIGN_IN_TIMEOUT,
            )
            .await?;
            if let Ok(mut kept) = signed_in.lock() {
                *kept = Some(params);
            }
            Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{env, var};

    #[test]
    fn a_sign_in_runs_with_the_configuration_s_environment_and_the_method_s_own_over_it() {
        let config = env([("ACCOUNT", "work"), ("MODE", "session")]);
        let method = HashMap::from([("MODE".to_string(), "login".to_string())]);

        let login = login_env(&config, &method);

        assert_eq!(var(&login, "ACCOUNT"), Some("work".into()));
        assert_eq!(var(&login, "MODE"), Some("login".into()));
    }

    #[test]
    fn every_start_of_the_agent_runs_with_the_configuration_s_environment() {
        let mut config = WrapConfig::new("agent", ["--acp"]);
        config.env = env([("ACCOUNT", "work")]);
        assert_eq!(config.command().env, config.env);
    }
}
