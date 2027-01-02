//! Claude Code as an ACP agent.
//!
//! [`adapter`] gives the ACP Agent for a [`ClaudeConfig`]; connect it to a
//! client over stdio or in-process. Claude Code's permission prompts reach the
//! client through a helper program Claude Code starts
//! ([`ClaudeConfig::permission_helper`]); a program embedding this crate
//! serves it by calling [`permission::serve`] when started that way.

pub mod auth;
#[cfg(feature = "v2")]
mod background;
pub mod commands;
pub mod context;
mod doing;
mod launch_permissions;
pub mod mcp;
mod options;
pub mod permission;
pub mod process;
pub mod tools;
pub mod transcript;
pub mod translate;
pub mod usage;
mod version;

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::acp::BoxFuture;
use crate::acp::v1::schema::{
    AuthMethod, AuthMethodTerminal, AvailableCommandsUpdate, SessionId, SessionUpdate,
};
use crate::adapter::{
    Adapter, AgentEvent, AgentInfo, AgentLink, Backend, ListQuery, Open, Opened, SessionPage,
};
use crate::command::{Env, LoginCommand};
use crate::links::{self, Images};
use tokio::sync::mpsc;

/// How Claude Code is given the image a prompt links to: its bytes, up to
/// what the Anthropic API it sends them to takes.
const IMAGES: Images = Images::Data {
    max: links::ANTHROPIC_IMAGE_MAX,
};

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
    /// Claude Code's configuration directory, where its login and
    /// transcripts are: every `claude` the adapter starts is given it as
    /// `CLAUDE_CONFIG_DIR`, over the one [`Self::env`] names. When unset,
    /// [`transcript::config_dir`] of [`Self::env`].
    pub config_dir: Option<PathBuf>,
    /// The terminal methods that sign Claude Code in, offered to clients
    /// that run them ([`auth::login_methods`]). None by default: their
    /// arguments go to the program the client starts, which only that
    /// program knows how to take.
    pub login_methods: Vec<AuthMethodTerminal>,
    /// Whether opening a session first asks `claude auth status` and refuses
    /// with `auth_required` when Claude Code is not signed in.
    pub check_sign_in: bool,
    /// The environment every `claude` the adapter starts runs with, over the
    /// inherited one: for sessions, the sign-in status, signing out and in
    /// ([`Self::login_command`]) and the usage read ([`Self::account`]).
    pub env: Env,
}

impl ClaudeConfig {
    /// The login command with this configuration's global arguments retained.
    pub fn configured_login_command(
        &self,
        console: bool,
    ) -> Result<LoginCommand, crate::acp::Error> {
        crate::command::configured_login(self.login_command(console), &self.args)
    }
    /// Whether the configured native account has credentials, without a conversation.
    pub async fn auth_status(&self) -> crate::auth::SignIn {
        process::sign_in_with_args(&self.program, &self.args, &self.process_env()).await
    }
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
            env: Env::new(),
        }
    }

    /// The environment Claude Code runs with: [`Self::env`], and the
    /// configuration directory given over the one it names.
    fn process_env(&self) -> Env {
        crate::command::with_dir(
            &self.env,
            transcript::CONFIG_DIR_VAR,
            self.config_dir.as_deref(),
        )
    }

    /// The command that signs this Claude Code in ([`auth::login_command`]),
    /// run as its sessions are.
    pub fn login_command(&self, console: bool) -> LoginCommand {
        let (program, args) = auth::login_command(&self.program, console);
        LoginCommand {
            program,
            args,
            env: self.process_env(),
        }
    }

    /// The account this Claude Code runs in, for [`crate::usage::read`].
    pub fn account(&self) -> crate::usage::Account {
        crate::usage::Account {
            agent: "claude".into(),
            home: self.config_dir.clone(),
            program: Some(self.program.clone()),
            env: self.env.clone(),
        }
    }
}

/// Claude Code behind the shared ACP agent.
pub struct ClaudeBackend {
    config: ClaudeConfig,
    /// The conversation the next new session continues, taken once.
    resume: Mutex<Option<String>>,
    /// Titles the user set before their session had a transcript.
    pending_titles: process::PendingTitles,
    /// The conversation each forked session copies, by the fork's id, so a
    /// fork opened again before Claude Code wrote its copy copies it again.
    forks: Arc<Mutex<HashMap<String, SessionId>>>,
}

impl ClaudeBackend {
    pub fn new(config: ClaudeConfig) -> Self {
        Self {
            resume: Mutex::new(config.resume.clone()),
            pending_titles: process::PendingTitles::default(),
            forks: Arc::default(),
            config,
        }
    }

    fn config_dir(&self) -> Option<PathBuf> {
        self.config
            .config_dir
            .clone()
            .or_else(|| transcript::config_dir(&self.config.env))
    }
}

/// The ACP Agent for Claude Code run as `config` says.
pub fn adapter(config: ClaudeConfig) -> Adapter<ClaudeBackend> {
    Adapter::new(ClaudeBackend::new(config))
}

impl Backend for ClaudeBackend {
    fn delivering(&self) -> crate::adapter::Delivering {
        crate::adapter::Delivering {
            now: crate::adapter::Delivery::Now,
            next: crate::adapter::Delivery::Next,
            recall: true,
        }
    }

    /// As `<system-reminder>` text in the user turn, as Claude Code adds its
    /// own, which a replay of its transcript leaves out of the user's
    /// messages.
    fn takes_context(&self) -> bool {
        true
    }

    fn tells_context(&self) -> bool {
        true
    }

    fn manages_mcp(&self) -> bool {
        true
    }

    fn supports_permissions(&self) -> bool {
        true
    }

    fn instructions(&self) -> Option<crate::adapter::instructions::Placement> {
        Some(crate::adapter::instructions::Placement::SystemPrompt)
    }

    fn validate_permissions(
        &self,
        profile: &crate::adapter::permissions::Profile,
        _cwd: &std::path::Path,
    ) -> Result<(), crate::acp::Error> {
        launch_permissions::validate(self.config.clone(), profile)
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
        let config = self.config.clone();
        let home = self.config_dir();
        let resume = request.session_id.or_else(|| {
            self.resume
                .lock()
                .ok()
                .and_then(|pending| pending.clone())
                .map(SessionId::new)
        });
        Box::pin(async move {
            let config = match profile {
                Some(profile) => {
                    let cwd = request.cwd.clone();
                    off_the_runtime(move || launch_permissions::configure(config, &profile, &cwd))
                        .await??
                }
                None => config,
            };
            let env = config.process_env();
            if config.check_sign_in
                && process::sign_in_with_args(&config.program, &config.args, &env).await
                    == auth::SignIn::SignedOut
            {
                return Err(crate::acp::Error::auth_required().data("Claude Code is not signed in"));
            }
            if let Some(session) = &resume
                && find_transcript(home, request.cwd.clone(), session)
                    .await
                    .is_none()
            {
                return Err(crate::acp::v2::schema::Error::session_not_found(
                    crate::acp::v2::schema::SessionId::new(session.0.to_string()),
                )
                .into());
            }
            process::read_options(&config, request.cwd, request.additional_directories, resume)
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
            Some(profile) => launch_permissions::configure(self.config.clone(), profile, cwd)?,
            None => self.config.clone(),
        };
        let mut args = config.args.clone();
        if profile.is_some()
            && let Some(mode) = &config.permission_mode
        {
            args.extend(["--permission-mode".into(), mode.into()]);
        }
        args.extend(["--resume".into(), session.0.as_ref().into()]);
        for (id, flag) in [
            (options::MODEL, "--model"),
            (options::THOUGHT_LEVEL, "--effort"),
            (options::MODE, "--permission-mode"),
        ] {
            if let Some(value) = crate::command::selected(options, id)
                .filter(|value| id != options::MODEL || *value != "default")
            {
                args.extend([flag.into(), value.into()]);
            }
        }
        let env = crate::command::with_dir(
            &self.config.env,
            "CLAUDE_CONFIG_DIR",
            self.config_dir().as_deref(),
        );
        crate::command::terminal(session, &self.config.program, args, env, cwd)
    }

    fn waits_for_configuration(&self) -> bool {
        true
    }

    fn checkpoint_ready(
        &self,
        session: SessionId,
        cwd: PathBuf,
    ) -> BoxFuture<'static, Result<(), crate::acp::Error>> {
        let config_dir = self.config_dir();
        Box::pin(async move {
            let path = find_transcript(config_dir, cwd.clone(), &session).await;
            let retained = match path {
                Some(path) => {
                    off_the_runtime(move || {
                        std::fs::read_to_string(path).ok().is_some_and(|jsonl| {
                            !transcript::read(&session, &cwd, &jsonl).entries.is_empty()
                        })
                    })
                    .await?
                }
                None => false,
            };
            if retained {
                Ok(())
            } else {
                Err(crate::acp::Error::invalid_params()
                    .data("Claude Code has not retained a conversation for this session yet"))
            }
        })
    }

    fn checkpoint_moves(&self) -> BoxFuture<'static, bool> {
        let config = self.config.clone();
        Box::pin(async move {
            let env = config.process_env();
            process::resumes_elsewhere(&config.program, &config.args, &env).await
        })
    }

    fn checkpoint_scope(&self) -> Option<String> {
        crate::command::checkpoint_scope("claude", self.config_dir()?)
    }

    fn info(&self) -> AgentInfo {
        AgentInfo {
            name: "acp-adapter".into(),
            title: Some("Claude Code (acp-adapter)".into()),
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

    fn new_session_id(&self) -> SessionId {
        // Claude Code takes a session id only as a UUID.
        let resume = self.resume.lock().ok().and_then(|mut resume| resume.take());
        SessionId::new(resume.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()))
    }

    fn logout(&self) -> BoxFuture<'static, Result<(), crate::acp::Error>> {
        let program = self.config.program.clone();
        let env = self.config.process_env();
        Box::pin(async move { process::logout(&program, &env).await })
    }

    fn list_sessions(
        &self,
        query: ListQuery,
    ) -> BoxFuture<'static, Result<SessionPage, crate::acp::Error>> {
        let config_dir = self.config_dir();
        Box::pin(async move {
            let Some(dir) = config_dir else {
                return Ok(SessionPage::default());
            };
            off_the_runtime(move || transcript::list(&dir, &query)).await?
        })
    }

    fn set_title(
        &self,
        session: SessionId,
        cwd: Option<PathBuf>,
        title: String,
    ) -> BoxFuture<'static, Result<String, crate::acp::Error>> {
        let config_dir = self.config_dir();
        let pending = self.pending_titles.clone();
        Box::pin(async move {
            let open = cwd.is_some();
            let cwd = cwd.unwrap_or_else(|| PathBuf::from("/"));
            let found = find_transcript(config_dir, cwd, &session).await;
            match found {
                Some(path) => process::append_title(&path, &session.0, &title)
                    .await
                    .map_err(|error| crate::acp::Error::internal_error().data(error.to_string()))?,
                None if !open => {
                    return Err(crate::acp::v1::schema::Error::session_not_found(session).into());
                }
                // No turn ran yet: the title is written once one made the
                // transcript.
                None => {
                    if let Ok(mut pending) = pending.lock() {
                        pending.insert(session.0.to_string(), title.clone());
                    }
                }
            }
            Ok(title)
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
        let config = match profile {
            Some(profile) => {
                match launch_permissions::configure(self.config.clone(), &profile, &open.cwd) {
                    Ok(config) => config,
                    Err(error) => return Box::pin(async move { Err(error) }),
                }
            }
            None => self.config.clone(),
        };
        let config_dir = self.config_dir();
        let env = self.config.process_env();
        let pending_titles = self.pending_titles.clone();
        let forks = self.forks.clone();
        Box::pin(async move {
            // A fork reads the conversation it copies; the copy has none yet.
            let mut fork = open.fork.clone();
            let mut recorded = fork.clone().unwrap_or_else(|| open.session_id.clone());
            let mut found = find_transcript(config_dir.clone(), open.cwd.clone(), &recorded).await;
            let remembered = forks
                .lock()
                .ok()
                .and_then(|forks| forks.get(&*open.session_id.0).cloned());
            if found.is_none()
                && fork.is_none()
                && open.load
                && let Some(original) = remembered
            {
                // Claude Code has not written the copy yet: it is copied
                // again, rather than resumed from nothing.
                found = find_transcript(config_dir.clone(), open.cwd.clone(), &original).await;
                recorded = original.clone();
                fork = Some(original);
            }
            if let Some(original) = &fork
                && let Ok(mut forks) = forks.lock()
            {
                forks.insert(open.session_id.0.to_string(), original.clone());
            }
            if config.check_sign_in
                && process::sign_in_with_args(&config.program, &config.args, &env).await
                    == auth::SignIn::SignedOut
            {
                return Err(crate::acp::Error::auth_required()
                    .data("Claude Code is not signed in".to_string()));
            }
            let (history, title) = match (&found, open.load || fork.is_some()) {
                (Some(path), true) => {
                    let jsonl = tokio::fs::read_to_string(path).await.map_err(|error| {
                        crate::acp::Error::internal_error().data(error.to_string())
                    })?;
                    let (session, cwd) = (open.session_id.clone(), open.cwd.clone());
                    off_the_runtime(move || {
                        (
                            transcript::read(&session, &cwd, &jsonl),
                            transcript::title(&jsonl),
                        )
                    })
                    .await?
                }
                (None, true) => {
                    return Err(crate::acp::Error::invalid_params()
                        .data(format!("Claude Code has no session {}", recorded.0)));
                }
                _ => (transcript::History::default(), None),
            };
            let mut args = config.args;
            // Claude Code otherwise records the system prompt of a conversation's
            // first request and sends that on every resume, whatever is appended
            // then. Asked for each session: the user may update Claude Code while
            // the adapter runs.
            if open.instructions.is_some()
                && process::takes_snapshot(&config.program, &args, &env, &open.cwd).await
            {
                args.extend(["--system-prompt-snapshot", "off"].map(OsString::from));
            }
            let (commands, commanded) = mpsc::unbounded_channel();
            let (events, received) = mpsc::unbounded_channel();
            let launch = process::Launch {
                program: config.program,
                cwd: open.cwd.clone(),
                session: open.session_id.0.to_string(),
                resume: found.is_some() && fork.is_none(),
                fork: fork.map(|original| original.0.to_string()),
                model: config.model,
                permission_mode: config.permission_mode,
                permission_helper: config.permission_helper,
                mcp_servers: open.mcp_servers,
                args,
                config_dir: config_dir.clone(),
                env,
                pending_titles,
                instructions: open.instructions,
            };
            if let Some((title, by_user)) = title {
                let _ = events.send(AgentEvent::Titled { title, by_user });
            }
            // The commands a client completes from until Claude Code runs and
            // says its own.
            let (dir, cwd) = (config_dir.clone(), open.cwd.clone());
            let known = off_the_runtime(move || commands::known(dir.as_deref(), &cwd)).await?;
            let _ = events.send(AgentEvent::Update {
                session: open.session_id.clone(),
                update: SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(
                    known.clone(),
                )),
            });
            let mut claude = translate::Claude::new(open.session_id, open.cwd);
            claude.knows(known);
            #[cfg(feature = "prompt-suggestions")]
            claude.suggest_prompts(open.prompt_suggestions);
            claude.configure(launch.model.clone(), launch.permission_mode.clone());
            // What the session starts with; Claude Code's own answers
            // update it once it runs.
            let config_options = claude.config_options();
            claude.set_account(usage::account(config_dir.as_deref()));
            tokio::spawn(process::drive(launch, claude, commanded, events));
            Ok(Opened {
                link: AgentLink {
                    commands: links::attaching(commands, IMAGES),
                    events: received,
                },
                history: history.entries,
                prompts: history.prompts,
                // Claude Code takes the id the adapter proposes.
                session_id: None,
                config_options,
            })
        })
    }
}

/// Runs `work`, which reads the disk or parses at length, on the blocking
/// pool, so that it holds up no task of the runtime the adapter serves on.
async fn off_the_runtime<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, crate::acp::Error> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| crate::acp::Error::internal_error().data(error.to_string()))
}

/// Where the transcript of `session` is, looked for on the blocking pool:
/// the search resolves paths and reads directories, which may be slow.
async fn find_transcript(
    config_dir: Option<PathBuf>,
    cwd: PathBuf,
    session: &SessionId,
) -> Option<PathBuf> {
    let dir = config_dir?;
    let session = session.0.to_string();
    tokio::task::spawn_blocking(move || transcript::find(&dir, &cwd, &session))
        .await
        .ok()
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_code_takes_a_prompt_s_context() {
        let backend = ClaudeBackend::new(ClaudeConfig::new(vec!["/bin/helper".into()]));
        assert!(backend.takes_context());
    }
}
