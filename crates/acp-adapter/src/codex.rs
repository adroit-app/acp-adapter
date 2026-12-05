//! Codex as an ACP agent, through its app server (`codex app-server`).
//!
//! [`adapter`] gives the ACP Agent for a [`CodexConfig`]; connect it to a
//! client over stdio or in-process. Each session runs its own app server,
//! and the session's id is the id of its Codex thread, so `codex resume
//! <id>` opens the same conversation.

pub mod asks;
pub mod auth;
pub mod commands;
pub mod items;
pub mod list;
pub mod process;
pub mod translate;
pub mod version;

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::acp::BoxFuture;
use crate::acp::v1::schema::{AuthMethodTerminal, SessionId};
use crate::adapter::{
    Adapter, AgentInfo, AgentLink, Backend, ListQuery, Open, Opened, SessionPage,
};
use tokio::sync::mpsc;

/// How Codex is run.
#[derive(Clone, Debug)]
pub struct CodexConfig {
    /// The `codex` program, looked up on `PATH` when not a path.
    pub program: PathBuf,
    /// The model Codex uses; its configuration decides without one.
    pub model: Option<String>,
    /// A Codex thread the first new session continues.
    pub resume: Option<String>,
    /// More arguments for Codex, before `app-server`, such as
    /// `-c key=value` overrides.
    pub args: Vec<OsString>,
    /// The terminal methods that sign Codex in, offered to clients that run
    /// them ([`auth::login_methods`]). None by default: their arguments go
    /// to the program the client starts, which only that program knows how
    /// to take.
    pub login_methods: Vec<AuthMethodTerminal>,
    /// Whether opening a session first asks the app server for the account
    /// and refuses with `auth_required` when Codex is not signed in.
    pub check_sign_in: bool,
    /// Whether opening a session first asks `codex --version` and refuses a
    /// Codex older than [`version::OLDEST`].
    pub check_version: bool,
}

impl Default for CodexConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl CodexConfig {
    /// Runs `codex` from `PATH`.
    pub fn new() -> Self {
        Self {
            program: PathBuf::from("codex"),
            model: None,
            resume: None,
            args: Vec::new(),
            check_version: true,
            login_methods: Vec::new(),
            check_sign_in: true,
        }
    }
}

/// Codex behind the shared ACP agent.
pub struct CodexBackend {
    config: CodexConfig,
    /// The thread the next new session continues, taken once.
    resume: Mutex<Option<String>>,
    /// The version check's outcome, made once.
    checked: Arc<Mutex<Option<Result<(), String>>>>,
}

impl CodexBackend {
    pub fn new(config: CodexConfig) -> Self {
        Self {
            resume: Mutex::new(config.resume.clone()),
            config,
            checked: Arc::new(Mutex::new(None)),
        }
    }
}

/// The ACP Agent for Codex run as `config` says.
pub fn adapter(config: CodexConfig) -> Adapter<CodexBackend> {
    Adapter::new(CodexBackend::new(config))
}

/// Checks Codex's version once per backend.
async fn check_version(
    program: &std::path::Path,
    checked: &Mutex<Option<Result<(), String>>>,
) -> Result<(), crate::acp::Error> {
    let known = checked.lock().ok().and_then(|checked| checked.clone());
    let outcome = match known {
        Some(outcome) => outcome,
        None => {
            let output = process::version(program).await?;
            let outcome = version::check(&output).map(|_| ());
            if let Ok(mut checked) = checked.lock() {
                *checked = Some(outcome.clone());
            }
            outcome
        }
    };
    outcome.map_err(|error| crate::acp::Error::internal_error().data(error))
}

impl Backend for CodexBackend {
    fn info(&self) -> AgentInfo {
        AgentInfo {
            name: "acp-adapter".into(),
            title: Some("Codex (acp-adapter)".into()),
            version: env!("CARGO_PKG_VERSION").into(),
            load_session: true,
            image: true,
            embedded_context: true,
            auth_methods: self.config.login_methods.clone(),
            logout: true,
            list_sessions: true,
            set_title: true,
        }
    }

    fn logout(&self) -> BoxFuture<'static, Result<(), crate::acp::Error>> {
        let launch = process::Launch {
            program: self.config.program.clone(),
            args: self.config.args.clone(),
            cwd: std::env::temp_dir(),
        };
        Box::pin(async move {
            process::call(&launch, "account/logout", serde_json::Value::Null)
                .await
                .map(|_| ())
        })
    }

    fn set_title(
        &self,
        session: SessionId,
        _cwd: Option<PathBuf>,
        title: String,
    ) -> BoxFuture<'static, Result<String, crate::acp::Error>> {
        let launch = process::Launch {
            program: self.config.program.clone(),
            args: self.config.args.clone(),
            cwd: std::env::temp_dir(),
        };
        Box::pin(async move {
            let params = serde_json::json!({ "threadId": session.0, "name": title });
            process::call(&launch, "thread/name/set", params).await?;
            Ok(title)
        })
    }

    fn list_sessions(
        &self,
        query: ListQuery,
    ) -> BoxFuture<'static, Result<SessionPage, crate::acp::Error>> {
        let config = self.config.clone();
        let checked = self.checked.clone();
        Box::pin(async move {
            if config.check_version {
                check_version(&config.program, &checked).await?;
            }
            let launch = process::Launch {
                program: config.program,
                args: config.args,
                cwd: query.cwd.clone().unwrap_or_else(std::env::temp_dir),
            };
            let result = process::call(&launch, "thread/list", list::params(&query)).await?;
            Ok(list::page(&result))
        })
    }

    fn open(&self, open: Open) -> BoxFuture<'static, Result<Opened, crate::acp::Error>> {
        let config = self.config.clone();
        let checked = self.checked.clone();
        let thread = if open.load {
            Some(open.session_id.0.to_string())
        } else {
            self.resume.lock().ok().and_then(|mut resume| resume.take())
        };
        Box::pin(async move {
            if config.check_version {
                check_version(&config.program, &checked).await?;
            }
            let launch = process::Launch {
                program: config.program,
                args: config.args,
                cwd: open.cwd.clone(),
            };
            let start = translate::Start {
                cwd: open.cwd,
                model: config.model,
                thread,
                replay: open.load,
                mcp_servers: open.mcp_servers,
                check_sign_in: config.check_sign_in,
            };
            let opened = process::open(&launch, translate::Codex::new(start)).await?;
            let (commands, commanded) = mpsc::unbounded_channel();
            let (events, received) = mpsc::unbounded_channel();
            for event in opened.events {
                let _ = events.send(event);
            }
            tokio::spawn(process::drive(
                opened.server,
                opened.codex,
                commanded,
                events,
            ));
            Ok(Opened {
                link: AgentLink {
                    commands,
                    events: received,
                },
                history: opened.thread.history,
                prompts: opened.thread.prompts,
                session_id: Some(SessionId::new(opened.thread.id)),
            })
        })
    }
}
