//! Codex as an ACP agent, through its app server (`codex app-server`).
//!
//! [`adapter`] gives the ACP Agent for a [`CodexConfig`]; connect it to a
//! client over stdio or in-process. Each session runs its own app server,
//! and the session's id is the id of its Codex thread, so `codex resume
//! <id>` opens the same conversation.

pub mod asks;
pub mod auth;
pub mod commands;
#[cfg(unix)]
mod descendants;
pub mod items;
mod launch_permissions;
pub mod list;
mod options;
pub mod process;
pub mod translate;
pub mod usage;
pub mod version;

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::acp::BoxFuture;
use crate::acp::v1::schema::{AuthMethod, AuthMethodTerminal, SessionId};
use crate::adapter::{
    Adapter, AgentInfo, AgentLink, Backend, ListQuery, Open, Opened, SessionPage,
};
use crate::command::{Env, LoginCommand};
use crate::links::{self, Images};
use tokio::sync::mpsc;

/// How Codex is given the image a prompt links to: by its path, as a local
/// image the app server reads itself.
const IMAGES: Images = Images::Path;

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
    /// The environment every `codex` the adapter starts runs with, over the
    /// inherited one: for sessions, one-off requests such as listing
    /// threads, signing out and in ([`Self::login_command`]) and the usage
    /// read ([`Self::account`]).
    pub env: Env,
    /// The directory Codex keeps its login, configuration and threads in:
    /// every `codex` the adapter starts is given it as `CODEX_HOME`, over
    /// the one [`Self::env`] names. When unset, the one [`Self::env`] or
    /// else the inherited environment names, or Codex's own default.
    pub home: Option<PathBuf>,
}

impl Default for CodexConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl CodexConfig {
    /// The login command with this configuration's global arguments retained.
    pub fn configured_login_command(
        &self,
        device: bool,
    ) -> Result<LoginCommand, crate::acp::Error> {
        crate::command::configured_login(self.login_command(device), &self.args)
    }
    /// Whether the configured native account has credentials, without a thread.
    pub async fn auth_status(&self) -> crate::auth::SignIn {
        let launch = process::Launch {
            program: self.program.clone(),
            args: self.args.clone(),
            cwd: std::env::temp_dir(),
            env: self.process_env(),
        };
        process::read_auth_status(&launch).await
    }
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
            env: Env::new(),
            home: None,
        }
    }

    /// The environment Codex runs with: [`Self::env`], and the home given
    /// over the one it names.
    fn process_env(&self) -> Env {
        crate::command::with_dir(&self.env, usage::HOME_VAR, self.home.as_deref())
    }

    /// How the app server is started in `cwd`.
    fn launch(&self, cwd: PathBuf) -> process::Launch {
        process::Launch {
            program: self.program.clone(),
            args: self.args.clone(),
            cwd,
            env: self.process_env(),
        }
    }

    /// The command that signs this Codex in ([`auth::login_command`]), run
    /// as its sessions are.
    pub fn login_command(&self, device: bool) -> LoginCommand {
        let (program, args) = auth::login_command(&self.program, device);
        LoginCommand {
            program,
            args,
            env: self.process_env(),
        }
    }

    /// The account this Codex runs in, for [`crate::usage::read`].
    pub fn account(&self) -> crate::usage::Account {
        crate::usage::Account {
            agent: "codex".into(),
            home: self.home.clone(),
            program: Some(self.program.clone()),
            env: self.env.clone(),
        }
    }

    /// The directory Codex keeps its login and threads in, as the
    /// environment it runs with names it.
    fn home_dir(&self) -> Option<PathBuf> {
        crate::command::var(&self.process_env(), usage::HOME_VAR).map(PathBuf::from)
    }
}

/// Codex behind the shared ACP agent.
pub struct CodexBackend {
    config: CodexConfig,
    /// The thread the first new session continues, until a new session id
    /// is handed out for it.
    resume: Mutex<Option<String>>,
    /// The new session id the thread went to, and the thread. It is decided
    /// as ids are handed out, in the order sessions were asked for, since
    /// they open concurrently.
    resuming: Mutex<Option<(String, String)>>,
    /// The version check's outcome, made once.
    checked: Arc<Mutex<Option<Result<(), String>>>>,
}

impl CodexBackend {
    pub fn new(config: CodexConfig) -> Self {
        Self {
            resume: Mutex::new(config.resume.clone()),
            resuming: Mutex::new(None),
            config,
            checked: Arc::new(Mutex::new(None)),
        }
    }
}

impl CodexBackend {
    /// The Codex thread a session opens: the one it loads or forks, or for a
    /// new session the thread the adapter was told to resume.
    fn thread(&self, open: &Open) -> Option<String> {
        if let Some(original) = &open.fork {
            Some(original.0.to_string())
        } else if open.load {
            Some(open.session_id.0.to_string())
        } else {
            let mut resuming = self.resuming.lock().ok()?;
            match resuming.take() {
                Some((id, thread)) if *id == *open.session_id.0 => Some(thread),
                other => {
                    *resuming = other;
                    None
                }
            }
        }
    }
}

/// The ACP Agent for Codex run as `config` says.
pub fn adapter(config: CodexConfig) -> Adapter<CodexBackend> {
    Adapter::new(CodexBackend::new(config))
}

/// Checks Codex's version once per backend.
async fn check_version(
    launch: &process::Launch,
    checked: &Mutex<Option<Result<(), String>>>,
) -> Result<(), crate::acp::Error> {
    let known = checked.lock().ok().and_then(|checked| checked.clone());
    let outcome = match known {
        Some(outcome) => outcome,
        None => {
            let output = process::version(&launch.program, &launch.env).await?;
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
    fn delivering(&self) -> crate::adapter::Delivering {
        crate::adapter::Delivering {
            now: crate::adapter::Delivery::Next,
            next: crate::adapter::Delivery::Next,
            recall: false,
        }
    }

    /// As application context, which Codex gives the model as a developer
    /// message that its thread never shows as the user's.
    fn takes_context(&self) -> bool {
        true
    }

    fn supports_permissions(&self) -> bool {
        true
    }

    fn instructions(&self) -> Option<crate::adapter::instructions::Placement> {
        Some(crate::adapter::instructions::Placement::DeveloperMessage)
    }

    fn validate_permissions(
        &self,
        profile: &crate::adapter::permissions::Profile,
        _cwd: &std::path::Path,
    ) -> Result<(), crate::acp::Error> {
        launch_permissions::configure(self.config.clone(), profile).map(|_| ())
    }
    #[cfg(feature = "session-options")]
    fn supports_options(&self) -> bool {
        true
    }

    #[cfg(feature = "session-options")]
    fn session_options(
        &self,
        request: crate::acp::v1::schema::SessionOptionsRequest,
    ) -> BoxFuture<
        'static,
        Result<Vec<crate::acp::v1::schema::SessionConfigOption>, crate::acp::Error>,
    > {
        self.session_options_with_permissions(request, None)
    }

    #[cfg(feature = "session-options")]
    fn session_options_with_permissions(
        &self,
        request: crate::acp::v1::schema::SessionOptionsRequest,
        profile: Option<crate::adapter::permissions::Profile>,
    ) -> BoxFuture<
        'static,
        Result<Vec<crate::acp::v1::schema::SessionConfigOption>, crate::acp::Error>,
    > {
        let config = match profile {
            Some(profile) => match launch_permissions::configure(self.config.clone(), &profile) {
                Ok((config, _)) => config,
                Err(error) => return Box::pin(async move { Err(error) }),
            },
            None => self.config.clone(),
        };
        let checked = self.checked.clone();
        let resume = request
            .session_id
            .map(|id| id.0.to_string())
            .or_else(|| self.resume.lock().ok().and_then(|pending| pending.clone()));
        Box::pin(async move {
            let directory = crate::command::options_directory(&request.cwd).await?;
            let launch = config.launch(directory);
            if config.check_version {
                check_version(&launch, &checked).await?;
            }
            process::read_options(
                &launch,
                &request.cwd,
                resume.as_deref(),
                config.model.as_deref(),
                config.check_sign_in,
            )
            .await
        })
    }

    fn supports_tui(&self) -> bool {
        self.checkpoint_scope().is_some()
    }

    fn tui_command(
        &self,
        session: &SessionId,
        cwd: &std::path::Path,
        options: &[crate::acp::v1::schema::SessionConfigOption],
    ) -> Result<crate::acp::v1::schema::CreateTerminalRequest, crate::acp::Error> {
        self.tui_command_with_permissions(session, cwd, options, None)
    }

    fn tui_command_with_permissions(
        &self,
        session: &SessionId,
        cwd: &std::path::Path,
        options: &[crate::acp::v1::schema::SessionConfigOption],
        profile: Option<&crate::adapter::permissions::Profile>,
    ) -> Result<crate::acp::v1::schema::CreateTerminalRequest, crate::acp::Error> {
        if !self.supports_tui() {
            return Err(crate::acp::Error::method_not_found());
        }
        let config = match profile {
            Some(profile) => launch_permissions::configure(self.config.clone(), profile)?.0,
            None => self.config.clone(),
        };
        let mut args = config.args.clone();
        if profile.is_some_and(|profile| {
            !matches!(profile, crate::adapter::permissions::Profile::Default)
        }) {
            args.push("--no-daemon".into());
        }
        args.push("resume".into());
        if let Some(model) = crate::command::selected(options, options::MODEL) {
            args.extend(["--model".into(), model.into()]);
        }
        if let Some(effort) = crate::command::selected(options, options::THOUGHT_LEVEL) {
            args.extend([
                "-c".into(),
                format!("model_reasoning_effort={}", serde_json::json!(effort)).into(),
            ]);
        }
        args.extend(["--".into(), session.0.as_ref().into()]);
        let home = self
            .config
            .home_dir()
            .or_else(|| crate::command::home(&self.config.env).map(|home| home.join(".codex")));
        let env = crate::command::with_dir(&self.config.env, usage::HOME_VAR, home.as_deref());
        crate::command::terminal(session, &self.config.program, args, env, cwd)
    }

    fn checkpoint_ready(
        &self,
        session: SessionId,
        cwd: PathBuf,
    ) -> BoxFuture<'static, Result<(), crate::acp::Error>> {
        let launch = self.config.launch(cwd);
        Box::pin(async move {
            let result = process::call(
                &launch,
                "thread/read",
                serde_json::json!({"threadId":session.0,"includeTurns":true}),
            )
            .await?;
            if result["thread"]["id"].as_str() == Some(&session.0)
                && result["thread"]["turns"].is_array()
            {
                Ok(())
            } else {
                Err(crate::acp::Error::invalid_params()
                    .data("Codex has not retained this session yet"))
            }
        })
    }

    fn checkpoint_moves(&self) -> BoxFuture<'static, bool> {
        Box::pin(async { true })
    }

    fn checkpoint_scope(&self) -> Option<String> {
        let home = self
            .config
            .home_dir()
            .or_else(|| crate::command::home(&self.config.env).map(|home| home.join(".codex")))?;
        crate::command::checkpoint_scope("codex", home)
    }

    /// A new id; the first one handed out continues the thread to resume.
    fn new_session_id(&self) -> SessionId {
        let id = uuid::Uuid::new_v4().to_string();
        let resume = self.resume.lock().ok().and_then(|mut resume| resume.take());
        if let Some(thread) = resume
            && let Ok(mut resuming) = self.resuming.lock()
        {
            *resuming = Some((id.clone(), thread));
        }
        SessionId::new(id)
    }

    fn info(&self) -> AgentInfo {
        AgentInfo {
            name: "acp-adapter".into(),
            title: Some("Codex (acp-adapter)".into()),
            version: env!("CARGO_PKG_VERSION").into(),
            load_session: true,
            image: true,
            embedded_context: true,
            auth_methods: self
                .config
                .login_methods
                .iter()
                .cloned()
                .map(AuthMethod::Terminal)
                .collect(),
            logout: true,
            list_sessions: true,
            set_title: true,
            fork_session: true,
            mcp_servers: true,
        }
    }

    fn logout(&self) -> BoxFuture<'static, Result<(), crate::acp::Error>> {
        let launch = self.config.launch(std::env::temp_dir());
        Box::pin(async move {
            process::call(&launch, "account/logout", serde_json::Value::Null)
                .await
                .map(|_| ())
        })
    }

    fn set_title(
        &self,
        session: SessionId,
        cwd: Option<PathBuf>,
        title: String,
    ) -> BoxFuture<'static, Result<String, crate::acp::Error>> {
        let launch = self.config.launch(std::env::temp_dir());
        Box::pin(async move {
            let params = serde_json::json!({ "threadId": session.0, "name": title });
            process::call(&launch, "thread/name/set", params)
                .await
                .map_err(|error| {
                    // Codex records a thread at its first turn: one open and
                    // without a record exists all the same.
                    if cwd.is_some() && i32::from(error.code) == -32002 {
                        crate::acp::Error::internal_error()
                            .data("Codex has not recorded the thread yet")
                    } else {
                        error
                    }
                })?;
            Ok(title)
        })
    }

    fn list_sessions(
        &self,
        query: ListQuery,
    ) -> BoxFuture<'static, Result<SessionPage, crate::acp::Error>> {
        let launch = self
            .config
            .launch(query.cwd.clone().unwrap_or_else(std::env::temp_dir));
        let check = self.config.check_version;
        let checked = self.checked.clone();
        Box::pin(async move {
            if check {
                check_version(&launch, &checked).await?;
            }
            let result = process::call(&launch, "thread/list", list::params(&query)).await?;
            Ok(list::page(&result))
        })
    }

    fn open(&self, open: Open) -> BoxFuture<'static, Result<Opened, crate::acp::Error>> {
        self.open_with_permissions(open, None)
    }

    fn open_with_permissions(
        &self,
        open: Open,
        profile: Option<crate::adapter::permissions::Profile>,
    ) -> BoxFuture<'static, Result<Opened, crate::acp::Error>> {
        let (config, policy) = match profile {
            Some(profile) => match launch_permissions::configure(self.config.clone(), &profile) {
                Ok(config) => config,
                Err(error) => return Box::pin(async move { Err(error) }),
            },
            None => (self.config.clone(), launch_permissions::Policy::default()),
        };
        let launch = config.launch(open.cwd.clone());
        let home = config.home_dir();
        let checked = self.checked.clone();
        let thread = self.thread(&open);
        Box::pin(async move {
            if config.check_version {
                check_version(&launch, &checked).await?;
            }
            let start = translate::Start {
                cwd: open.cwd,
                model: config.model,
                thread,
                fork: open.fork.is_some(),
                replay: open.load || open.fork.is_some(),
                mcp_servers: open.mcp_servers,
                check_sign_in: config.check_sign_in,
                instructions: open.instructions,
            };
            let mut codex = translate::Codex::new(start);
            codex.set_launch_policy(policy);
            codex.set_account(usage::account(home.as_deref()));
            let opened = process::open(&launch, codex).await?;
            let (commands, commanded) = mpsc::unbounded_channel();
            let (events, received) = mpsc::unbounded_channel();
            for event in opened.events {
                let _ = events.send(event);
            }
            // The native catalog is settled before startup choices are checked.
            let config_options = opened.codex.config_options();
            tokio::spawn(process::drive(
                opened.server,
                opened.codex,
                commanded,
                events,
            ));
            Ok(Opened {
                link: AgentLink {
                    commands: links::attaching(commands, IMAGES),
                    events: received,
                },
                history: opened.thread.history,
                prompts: opened.thread.prompts,
                session_id: Some(SessionId::new(opened.thread.id)),
                config_options,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_takes_a_prompt_s_context() {
        assert!(CodexBackend::new(CodexConfig::new()).takes_context());
    }

    fn new(session_id: SessionId) -> Open {
        Open {
            session_id,
            cwd: "/work".into(),
            mcp_servers: Vec::new(),
            load: false,
            fork: None,
            replay: false,
            given_up: crate::adapter::GivenUp::default(),
            client: Default::default(),
            prompt_suggestions: false,
            instructions: None,
        }
    }

    #[test]
    fn the_first_new_session_asked_for_continues_the_thread_whichever_opens_first() {
        let backend = CodexBackend::new(CodexConfig {
            resume: Some("thr-1".into()),
            ..CodexConfig::new()
        });
        let first = backend.new_session_id();
        let second = backend.new_session_id();
        assert_eq!(backend.thread(&new(second)), None);
        assert_eq!(backend.thread(&new(first)), Some("thr-1".into()));
    }
}
