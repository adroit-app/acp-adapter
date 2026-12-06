//! Goose as an ACP agent, through its own ACP (`goose acp`).
//!
//! Goose speaks ACP itself, so it runs on the backend for agents that do
//! ([`crate::wrap`]): what it can do is read from what it advertises. What
//! is Goose's own is how it is started, and that it works once a provider
//! is configured rather than once signed in; [`auth`] turns its refusal
//! without one into a sign-in the client can offer.

pub mod auth;

use std::ffi::OsString;
use std::path::PathBuf;

use crate::acp::BoxFuture;
use crate::acp::v1::schema::{AuthMethodTerminal, SessionId};
use crate::adapter::{Adapter, AgentInfo, Backend, ListQuery, Open, Opened, SessionPage};
use crate::wrap::WrapBackend;
use crate::wrap::process::{Command, Launch};

/// How Goose is run.
#[derive(Clone, Debug)]
pub struct GooseConfig {
    /// The `goose` program, looked up on `PATH` when not a path.
    pub program: PathBuf,
    /// More arguments for Goose, after `acp`, such as
    /// `--with-builtin developer`.
    pub args: Vec<OsString>,
    /// The terminal methods that set Goose up, offered to clients that run
    /// them ([`auth::login_methods`]). None by default: their arguments go
    /// to the program the client starts, which only that program knows how
    /// to take.
    pub login_methods: Vec<AuthMethodTerminal>,
}

impl Default for GooseConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl GooseConfig {
    /// Runs `goose` from `PATH`.
    pub fn new() -> Self {
        Self {
            program: PathBuf::from("goose"),
            args: Vec::new(),
            login_methods: Vec::new(),
        }
    }

    /// The command that makes Goose speak ACP on its stdio.
    pub fn command(&self) -> Command {
        Command {
            program: self.program.clone(),
            args: std::iter::once(OsString::from("acp"))
                .chain(self.args.iter().cloned())
                .collect(),
        }
    }
}

/// Goose behind the shared ACP agent.
pub struct GooseBackend {
    wrapped: WrapBackend,
}

/// The ACP Agent for Goose. Goose is started once first, to learn what it
/// advertises; each session then runs it anew.
pub async fn adapter(config: GooseConfig) -> Result<Adapter<GooseBackend>, crate::acp::Error> {
    adapter_with(config.command(), config.login_methods).await
}

/// The ACP Agent for the Goose `launch` reaches, such as one in-process.
pub async fn adapter_with(
    launch: impl Launch,
    login_methods: Vec<AuthMethodTerminal>,
) -> Result<Adapter<GooseBackend>, crate::acp::Error> {
    // Goose's own method only tells the user to run `goose configure`,
    // which the terminal login runs.
    let wrapped = WrapBackend::new(launch, login_methods)
        .await?
        .without_own_sign_in();
    Ok(Adapter::new(GooseBackend { wrapped }))
}

impl Backend for GooseBackend {
    fn info(&self) -> AgentInfo {
        self.wrapped.info()
    }

    fn new_session_id(&self) -> SessionId {
        self.wrapped.new_session_id()
    }

    fn open(&self, open: Open) -> BoxFuture<'static, Result<Opened, crate::acp::Error>> {
        let opening = self.wrapped.open(open);
        Box::pin(async move { opening.await.map_err(auth::refusal) })
    }

    fn logout(&self) -> BoxFuture<'static, Result<(), crate::acp::Error>> {
        self.wrapped.logout()
    }

    fn set_title(
        &self,
        session: SessionId,
        cwd: Option<PathBuf>,
        title: String,
    ) -> BoxFuture<'static, Result<String, crate::acp::Error>> {
        self.wrapped.set_title(session, cwd, title)
    }

    fn list_sessions(
        &self,
        query: ListQuery,
    ) -> BoxFuture<'static, Result<SessionPage, crate::acp::Error>> {
        self.wrapped.list_sessions(query)
    }
}
