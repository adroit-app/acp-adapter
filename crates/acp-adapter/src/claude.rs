//! Claude Code as an ACP agent.
//!
//! [`adapter`] gives the ACP Agent for a [`ClaudeConfig`]; connect it to a
//! client over stdio or in-process. Claude Code's permission prompts reach the
//! client through a helper program Claude Code starts
//! ([`ClaudeConfig::permission_helper`]); a program embedding this crate
//! serves it by calling [`permission::serve`] when started that way.

pub mod auth;
pub mod commands;
pub mod permission;
pub mod process;
pub mod tools;
pub mod transcript;
pub mod translate;

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::acp::BoxFuture;
use crate::acp::v1::schema::{
    AuthMethodTerminal, AvailableCommandsUpdate, SessionId, SessionUpdate,
};
use crate::adapter::{Adapter, AgentEvent, AgentInfo, AgentLink, Backend, Open, Opened};
use tokio::sync::mpsc;

/// How Claude Code is run.
#[derive(Clone, Debug)]
pub struct ClaudeConfig {
    /// The `claude` program, looked up on `PATH` when not a path.
    pub program: PathBuf,
    pub model: Option<String>,
    /// Claude Code's `--permission-mode`; the user's settings decide without
    /// one.
    pub permission_mode: Option<String>,
    /// A Claude Code conversation the first new session continues.
    pub resume: Option<String>,
    /// The program and arguments that serve the permission prompt tool
    /// ([`permission::serve`]); the bridge's address is passed last.
    pub permission_helper: Vec<OsString>,
    /// More arguments for Claude Code, before the adapter's own.
    pub args: Vec<OsString>,
    /// Claude Code's configuration directory, where its transcripts are;
    /// [`transcript::config_dir`] when unset.
    pub config_dir: Option<PathBuf>,
    /// The terminal methods that sign Claude Code in, offered to clients
    /// that run them ([`auth::login_methods`]). None by default: their
    /// arguments go to the program the client starts, which only that
    /// program knows how to take.
    pub login_methods: Vec<AuthMethodTerminal>,
    /// Whether opening a session first asks `claude auth status` and refuses
    /// with `auth_required` when Claude Code is not signed in.
    pub check_sign_in: bool,
}

impl ClaudeConfig {
    /// Runs `claude` from `PATH`, with the permission prompt tool served by
    /// `helper` (a program and the arguments that make it call
    /// [`permission::serve`]).
    pub fn new(helper: Vec<OsString>) -> Self {
        Self {
            program: PathBuf::from("claude"),
            model: None,
            permission_mode: None,
            resume: None,
            permission_helper: helper,
            args: Vec::new(),
            config_dir: None,
            login_methods: Vec::new(),
            check_sign_in: true,
        }
    }
}

/// Claude Code behind the shared ACP agent.
pub struct ClaudeBackend {
    config: ClaudeConfig,
    /// The conversation the next new session continues, taken once.
    resume: Mutex<Option<String>>,
}

impl ClaudeBackend {
    pub fn new(config: ClaudeConfig) -> Self {
        Self {
            resume: Mutex::new(config.resume.clone()),
            config,
        }
    }

    fn config_dir(&self) -> Option<PathBuf> {
        self.config
            .config_dir
            .clone()
            .or_else(transcript::config_dir)
    }
}

/// The ACP Agent for Claude Code run as `config` says.
pub fn adapter(config: ClaudeConfig) -> Adapter<ClaudeBackend> {
    Adapter::new(ClaudeBackend::new(config))
}

impl Backend for ClaudeBackend {
    fn info(&self) -> AgentInfo {
        AgentInfo {
            name: "acp-adapter".into(),
            title: Some("Claude Code (acp-adapter)".into()),
            version: env!("CARGO_PKG_VERSION").into(),
            load_session: true,
            image: true,
            embedded_context: true,
            auth_methods: self.config.login_methods.clone(),
            logout: true,
            list_sessions: false,
            set_title: false,
        }
    }

    fn new_session_id(&self) -> SessionId {
        // Claude Code takes a session id only as a UUID.
        let resume = self.resume.lock().ok().and_then(|mut resume| resume.take());
        SessionId::new(resume.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()))
    }

    fn logout(&self) -> BoxFuture<'static, Result<(), crate::acp::Error>> {
        let program = self.config.program.clone();
        Box::pin(async move { process::logout(&program).await })
    }

    fn open(&self, open: Open) -> BoxFuture<'static, Result<Opened, crate::acp::Error>> {
        let found = self
            .config_dir()
            .and_then(|dir| transcript::find(&dir, &open.cwd, &open.session_id.0));
        let config = self.config.clone();
        let config_dir = self.config_dir();
        Box::pin(async move {
            if config.check_sign_in
                && process::sign_in(&config.program).await == auth::SignIn::SignedOut
            {
                return Err(crate::acp::Error::auth_required()
                    .data("Claude Code is not signed in".to_string()));
            }
            let history = match (&found, open.load) {
                (Some(path), true) => {
                    let jsonl = tokio::fs::read_to_string(path).await.map_err(|error| {
                        crate::acp::Error::internal_error().data(error.to_string())
                    })?;
                    transcript::read(&open.session_id, &open.cwd, &jsonl)
                }
                (None, true) => {
                    return Err(crate::acp::Error::invalid_params()
                        .data(format!("Claude Code has no session {}", open.session_id.0)));
                }
                _ => transcript::History::default(),
            };
            let (commands, commanded) = mpsc::unbounded_channel();
            let (events, received) = mpsc::unbounded_channel();
            let launch = process::Launch {
                program: config.program,
                cwd: open.cwd.clone(),
                session: open.session_id.0.to_string(),
                resume: found.is_some(),
                model: config.model,
                permission_mode: config.permission_mode,
                permission_helper: config.permission_helper,
                mcp_servers: open.mcp_servers,
                args: config.args,
            };
            // The commands a client completes from until Claude Code runs and
            // says its own.
            let known = commands::known(config_dir.as_deref(), &open.cwd);
            let _ = events.send(AgentEvent::Update {
                session: open.session_id.clone(),
                update: SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(
                    known.clone(),
                )),
            });
            let mut claude = translate::Claude::new(open.session_id, open.cwd);
            claude.knows(known);
            tokio::spawn(process::drive(launch, claude, commanded, events));
            Ok(Opened {
                link: AgentLink {
                    commands,
                    events: received,
                },
                history: history.updates,
                prompts: history.prompts,
                // Claude Code takes the id the adapter proposes.
                session_id: None,
            })
        })
    }
}
