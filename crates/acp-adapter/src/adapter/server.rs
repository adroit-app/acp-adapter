//! The ACP Agent a client connects to: it answers ACP requests, keeps a
//! [`Session`] for each session, and carries out what the sessions say
//! through the agent's [`Backend`].

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    AgentAuthCapabilities, AgentCapabilities, AuthMethod, AuthMethodId, AuthenticateRequest,
    AuthenticateResponse, CancelNotification, CreateElicitationRequest, CreateElicitationResponse,
    Implementation, InitializeRequest, InitializeResponse, ListSessionsRequest,
    ListSessionsResponse, LoadSessionRequest, LoadSessionResponse, LogoutCapabilities,
    LogoutRequest, LogoutResponse, McpServer, Meta, NewSessionRequest, NewSessionResponse,
    PermissionOption, PermissionOptionKind, PromptCapabilities, PromptRequest, PromptResponse,
    RequestPermissionOutcome, RequestPermissionRequest, SessionCapabilities, SessionConfigOption,
    SessionId, SessionInfo, SessionListCapabilities, SessionNotification, SessionUpdate,
    SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, StopReason,
};
use agent_client_protocol::v1::{ConnectionTo, Responder};
use agent_client_protocol::{Agent, BoxFuture, Client, ConnectTo};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

use crate::adapter::agent::{
    AgentCommand, AgentEvent, Answer, AskId, ChoiceQuestion, Delivering, PromptId, Question,
};
use crate::adapter::client::{ClientCall, ClientSide};
use crate::adapter::ending::{self, Agents, Running};
use crate::adapter::ext::{
    ActivityNotification, CONTEXT, DELIVERY, HeldPrompt, PromptMeta, QueueChangedNotification,
    QueueDeliverRequest, QueueDeliverResponse, QueueListRequest, QueueListResponse,
    QueueRemoveRequest, QueueRemoveResponse, UsageLimitsChangedNotification,
};
use crate::adapter::session::{
    ClientView, Effect, Ending, Outcome, Protocol, RequestId, Session, Submit,
};

/// What the adapter tells the client about the agent behind it.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentInfo {
    pub name: String,
    pub title: Option<String>,
    pub version: String,
    /// Whether the agent can reload a session's history (`session/load`).
    pub load_session: bool,
    pub image: bool,
    pub embedded_context: bool,
    /// How the user signs the agent in. A terminal method is offered to
    /// clients that run terminal logins; an agent method to every client,
    /// which signs in with it through [`Backend::authenticate`].
    pub auth_methods: Vec<AuthMethod>,
    /// Whether [`Backend::logout`] signs the agent out.
    pub logout: bool,
    /// Whether [`Backend::list_sessions`] lists the agent's sessions.
    pub list_sessions: bool,
    /// Whether [`Backend::set_title`] keeps a title the user sets.
    pub set_title: bool,
    /// Whether [`Backend::open`] forks a session the agent has a history of
    /// ([`Open::fork`], `session/fork`).
    pub fork_session: bool,
    /// Whether [`Backend::open`] gives the agent the client's MCP servers
    /// that run over stdio ([`Open::mcp_servers`]).
    pub mcp_servers: bool,
}

/// A session the backend is asked to open.
#[derive(Clone, Debug)]
pub struct Open {
    pub session_id: SessionId,
    pub cwd: PathBuf,
    pub mcp_servers: Vec<McpServer>,
    /// Whether the session continues one the agent has a history of
    /// (`session/load`), rather than starting new.
    pub load: bool,
    /// The session a new session is forked from (`session/fork`), when
    /// [`AgentInfo::fork_session`] says the backend forks: the new session
    /// starts with a copy of that session's history, which the client is
    /// given, and that session is left as it is. A backend whose agent names
    /// its sessions itself gives the copy's id in [`Opened::session_id`].
    pub fork: Option<SessionId>,
    /// With `load`, whether the client is given the session's history. A
    /// backend whose agent can continue a session without replaying it may
    /// do so when it is not.
    pub replay: bool,
    /// Set when the opening is given up, as the session was closed or the
    /// connection ended.
    pub given_up: GivenUp,
    /// What the client does for the agent on its side, for an agent that
    /// asks the client itself.
    pub client: ClientSide,
    /// The client offers the prompts the agent suggests, so an agent that
    /// suggests only when asked is asked to. Only ever set with the
    /// `prompt-suggestions` feature.
    pub prompt_suggestions: bool,
    /// Standing instructions for the whole session, which the backend gives
    /// the agent where [`Backend::instructions`] says. Only ever set for a
    /// backend that takes them.
    pub instructions: Option<String>,
}

/// Tells [`Backend::open`] that the session it opens is no longer wanted:
/// the session was closed while it opened, or the connection ended. An
/// opening that finished is never given up.
#[derive(Clone, Debug, Default)]
pub struct GivenUp(Arc<(Mutex<bool>, Condvar)>);

impl GivenUp {
    /// Whether the opening was given up.
    pub fn is_given_up(&self) -> bool {
        *self.flag()
    }

    /// Blocks until the opening is given up or `timeout` passes, and tells
    /// whether it was given up.
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        let (_, given_up) = &*self.0;
        let (flag, _) = given_up
            .wait_timeout_while(self.flag(), timeout, |given_up| !*given_up)
            .unwrap_or_else(PoisonError::into_inner);
        *flag
    }

    pub(crate) fn give_up(&self) {
        *self.flag() = true;
        self.0.1.notify_all();
    }

    fn flag(&self) -> MutexGuard<'_, bool> {
        self.0.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The two ends of the link to an agent for one session. Dropping
/// `commands` tells the backend the session is over.
#[derive(Debug)]
pub struct AgentLink {
    pub commands: mpsc::UnboundedSender<AgentCommand>,
    pub events: mpsc::UnboundedReceiver<AgentEvent>,
}

/// A session the backend opened.
#[derive(Debug)]
pub struct Opened {
    pub link: AgentLink,
    /// The session's history, replayed to the client on `session/load` and
    /// `session/fork`.
    pub history: Vec<HistoryEntry>,
    /// The ids of the prompts the history holds.
    pub prompts: Vec<PromptId>,
    /// The id the agent gave a new session, for an agent that names its
    /// sessions itself; the client knows the session by it instead of
    /// [`Open::session_id`].
    pub session_id: Option<SessionId>,
    /// The config options the agent offers the session, which the client
    /// sets with `session/set_config_option`.
    pub config_options: Vec<SessionConfigOption>,
}

/// One entry of an opened session's history, in the order it happened.
#[derive(Clone, Debug, PartialEq)]
pub enum HistoryEntry {
    /// An update on the session or on one of its subagents' sessions.
    Update {
        session: SessionId,
        update: Box<SessionUpdate>,
    },
    /// v2: an update only ACP v2 carries; a v1 client is not told.
    #[cfg(feature = "v2")]
    V2Update {
        session: SessionId,
        update: Box<agent_client_protocol::v2::schema::SessionUpdate>,
    },
    /// A turn began, `at` milliseconds since the epoch when known. A v1
    /// client is not told.
    TurnBegan { at: Option<u64> },
    /// The turn begun last ended: how, when known, and `at` milliseconds
    /// since the epoch when known. A v1 client is not told.
    TurnEnded {
        ending: Option<Ending>,
        at: Option<u64>,
    },
}

impl From<(SessionId, SessionUpdate)> for HistoryEntry {
    fn from((session, update): (SessionId, SessionUpdate)) -> Self {
        Self::Update {
            session,
            update: Box::new(update),
        }
    }
}

impl HistoryEntry {
    /// v2: that the user's message `message` was taken `at` milliseconds
    /// since the epoch.
    #[cfg(feature = "v2")]
    pub fn user_message_taken(session: SessionId, message: &str, at: u64) -> Self {
        let update = serde_json::from_value(serde_json::json!({
            "sessionUpdate": "user_message", "messageId": message,
            "_meta": { "acpAdapter": { "at": at } },
        }))
        .expect("a user_message upsert");
        Self::V2Update {
            session,
            update: Box::new(update),
        }
    }
}

/// An agent behind the adapter.
pub trait Backend: Send + Sync + 'static {
    fn info(&self) -> AgentInfo;

    /// Whether native launch profiles can be applied before opening a session.
    fn supports_permissions(&self) -> bool {
        false
    }

    /// Refuse unsupported policy before allocating an opening identity.
    fn validate_permissions(
        &self,
        _profile: &super::permissions::Profile,
        _cwd: &std::path::Path,
    ) -> Result<(), crate::acp::Error> {
        Err(crate::acp::Error::invalid_params()
            .data("this agent does not support launch permission profiles"))
    }

    /// Open with a launch profile without changing the backend's defaults.
    fn open_with_permissions(
        &self,
        open: Open,
        profile: Option<super::permissions::Profile>,
    ) -> BoxFuture<'static, Result<Opened, crate::acp::Error>> {
        if profile.is_some() {
            return Box::pin(async {
                Err(crate::acp::Error::invalid_params()
                    .data("this agent does not support launch permission profiles"))
            });
        }
        self.open(open)
    }

    /// Whether the backend resolves setup options without opening a session.
    #[cfg(feature = "session-options")]
    fn supports_options(&self) -> bool {
        false
    }

    /// Reads the options a new or resumed conversation would start with.
    /// This must not create, resume or change a conversation, or connect MCP servers.
    #[cfg(feature = "session-options")]
    fn session_options(
        &self,
        _request: crate::acp::v1::schema::SessionOptionsRequest,
    ) -> BoxFuture<'static, Result<Vec<SessionConfigOption>, agent_client_protocol::Error>> {
        Box::pin(async { Err(agent_client_protocol::Error::method_not_found()) })
    }

    /// Resolve setup choices under the same native launch configuration.
    #[cfg(feature = "session-options")]
    fn session_options_with_permissions(
        &self,
        request: crate::acp::v1::schema::SessionOptionsRequest,
        profile: Option<super::permissions::Profile>,
    ) -> BoxFuture<'static, Result<Vec<SessionConfigOption>, crate::acp::Error>> {
        if profile.is_some() {
            return Box::pin(async {
                Err(crate::acp::Error::invalid_params()
                    .data("this agent does not support launch permission profiles"))
            });
        }
        self.session_options(request)
    }

    /// Whether the backend can describe a native terminal continuation.
    fn supports_tui(&self) -> bool {
        false
    }

    /// Describes the native UI for this conversation, without starting it.
    /// The caller checks native history and idle state, then releases the ACP
    /// writer before running the command. Arguments and environment are private.
    fn tui_command(
        &self,
        _session: &SessionId,
        _cwd: &std::path::Path,
        _options: &[SessionConfigOption],
    ) -> Result<crate::acp::v1::schema::CreateTerminalRequest, crate::acp::Error> {
        Err(crate::acp::Error::method_not_found())
    }

    /// Keep the same launch restrictions when handing a conversation to its native UI.
    fn tui_command_with_permissions(
        &self,
        session: &SessionId,
        cwd: &std::path::Path,
        options: &[SessionConfigOption],
        profile: Option<&super::permissions::Profile>,
    ) -> Result<crate::acp::v1::schema::CreateTerminalRequest, crate::acp::Error> {
        if profile.is_some() {
            return Err(crate::acp::Error::invalid_params()
                .data("native continuation cannot retain this permission profile"));
        }
        self.tui_command(session, cwd, options)
    }

    /// Whether v2 restoration waits for an ordered ConfigurationReady event.
    /// Which deliveries of a prompt sent during a turn the agent honours.
    /// An agent that takes no prompt into a running turn holds them all
    /// until the turn ends.
    fn delivering(&self) -> Delivering {
        Delivering::HOLD
    }

    /// Whether the agent is given a prompt's context, apart from the user's
    /// message and never replayed as theirs. One that is not leaves it out.
    fn takes_context(&self) -> bool {
        false
    }

    /// Whether the agent tells what fills its context window
    /// ([`AgentCommand::ReadContext`]).
    fn tells_context(&self) -> bool {
        false
    }

    /// Whether the agent tells its MCP servers and changes them
    /// ([`AgentCommand::Mcp`]).
    fn manages_mcp(&self) -> bool {
        false
    }

    /// Where the agent puts a session's standing instructions
    /// ([`Open::instructions`]), or `None` when it takes none: a client's
    /// instructions are then refused rather than dropped.
    fn instructions(&self) -> Option<super::instructions::Placement> {
        None
    }

    fn waits_for_configuration(&self) -> bool {
        false
    }

    /// A stable namespace for this backend and its account directory. Checkpoint
    /// restoration is disabled unless the backend can bind grants to that scope.
    /// It must change when a different agent or account directory is selected.
    fn checkpoint_scope(&self) -> Option<String> {
        None
    }

    /// Whether the agent resumes a conversation in another folder than the one
    /// it ran in, so that its checkpoint can be restored there. Asked as a
    /// client initializes, whose answer waits for it.
    fn checkpoint_moves(&self) -> BoxFuture<'static, bool> {
        Box::pin(async { false })
    }

    /// Verifies that native history can reopen this exact session after the
    /// process ends. Checkpoint-capable backends opt in explicitly. The future
    /// runs outside the receive loop and must not block the runtime.
    fn checkpoint_ready(
        &self,
        _session: SessionId,
        _cwd: PathBuf,
    ) -> BoxFuture<'static, Result<(), agent_client_protocol::Error>> {
        Box::pin(async { Err(agent_client_protocol::Error::method_not_found()) })
    }

    /// The id of a new session. A backend whose agent keeps its own session
    /// ids returns one the agent takes.
    fn new_session_id(&self) -> SessionId {
        SessionId::new(uuid::Uuid::new_v4().to_string())
    }

    /// Opens the agent for a session.
    ///
    /// The adapter calls this on the blocking pool, so the call may do
    /// blocking work before it returns the future. Work that may wait long
    /// returns once [`Open::given_up`] is set: the session was closed or the
    /// connection ended, and a call still running holds up the runtime's
    /// shutdown, as Tokio waits for the blocking pool. The future runs on the
    /// async runtime with the connection's other tasks and must not block:
    /// it does blocking IO with `tokio::task::spawn_blocking` or async IO.
    fn open(&self, open: Open) -> BoxFuture<'static, Result<Opened, agent_client_protocol::Error>>;

    /// Signs the agent out (`logout`), when [`AgentInfo::logout`] says it can.
    fn logout(&self) -> BoxFuture<'static, Result<(), agent_client_protocol::Error>> {
        Box::pin(async { Err(agent_client_protocol::Error::method_not_found()) })
    }

    /// Signs the agent in with `method` (`authenticate`, `auth/login`), one
    /// of the agent methods [`AgentInfo::auth_methods`] offers, with the
    /// `_meta` the client sent along. Sessions opened after it succeeds use
    /// the sign-in.
    fn authenticate(
        &self,
        _method: AuthMethodId,
        _meta: Option<Meta>,
    ) -> BoxFuture<'static, Result<(), agent_client_protocol::Error>> {
        Box::pin(async { Err(agent_client_protocol::Error::method_not_found()) })
    }

    /// Keeps `title`, which the user chose, as the session's title where the
    /// agent keeps titles (`session/set_title`), when [`AgentInfo::set_title`]
    /// says it can. Gives the title as kept, or the not-found error of
    /// [`session_not_found`] for a session the agent does not have. `cwd` is
    /// the session's working directory when it is open on the connection.
    ///
    /// [`session_not_found`]: crate::acp::v1::schema::Error::session_not_found
    fn set_title(
        &self,
        _session: SessionId,
        _cwd: Option<PathBuf>,
        _title: String,
    ) -> BoxFuture<'static, Result<String, agent_client_protocol::Error>> {
        Box::pin(async { Err(agent_client_protocol::Error::method_not_found()) })
    }

    /// One page of the sessions the agent has a history of (`session/list`),
    /// when [`AgentInfo::list_sessions`] says it can, most recent first.
    fn list_sessions(
        &self,
        _query: ListQuery,
    ) -> BoxFuture<'static, Result<SessionPage, agent_client_protocol::Error>> {
        Box::pin(async { Err(agent_client_protocol::Error::method_not_found()) })
    }
}

/// Which sessions `session/list` asks for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ListQuery {
    /// Only sessions in this working directory.
    pub cwd: Option<PathBuf>,
    /// Where the previous page ended.
    pub cursor: Option<String>,
}

/// One page of sessions.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionPage {
    pub sessions: Vec<SessionInfo>,
    /// Where the next page starts; none after the last.
    pub next_cursor: Option<String>,
}

/// The ACP Agent in front of `B`. Connect it to a client like any ACP agent:
/// over stdio with [`agent_client_protocol::Stdio`], or in-process with
/// `Client.v1().connect_with(adapter, …)`.
pub struct Adapter<B> {
    backend: Arc<B>,
}

impl<B> Adapter<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend: Arc::new(backend),
        }
    }
}

impl<B: Backend> ConnectTo<Client> for Adapter<B> {
    async fn connect_to(
        self,
        client: impl ConnectTo<Agent>,
    ) -> Result<(), agent_client_protocol::Error> {
        let agents = Agents::new();
        let v1 = V1Front {
            backend: self.backend.clone(),
            running: agents.running(),
        };
        #[cfg(feature = "v2")]
        let served = {
            // The client's initialize picks the version for the connection.
            let v2 = crate::adapter::v2::V2Front {
                backend: self.backend,
                running: agents.running(),
            };
            Agent
                .protocol_router()
                .with_v1(v1)
                .with_v2(v2)
                .connect_to(client)
                .await
        };
        #[cfg(not(feature = "v2"))]
        let served = v1.connect_to(client).await;
        // Here rather than in a version's front, which the router drops as
        // soon as the client is gone.
        agents.ended().await;
        served
    }
}

/// Signs the agent in with `method` when it is one of the agent methods the
/// backend offers; a method it does not run itself is refused.
pub(crate) fn sign_in<B: Backend>(
    backend: &B,
    method: AuthMethodId,
    meta: Option<Meta>,
) -> Result<
    BoxFuture<'static, Result<(), agent_client_protocol::Error>>,
    agent_client_protocol::Error,
> {
    let offered = backend
        .info()
        .auth_methods
        .iter()
        .any(|offered| matches!(offered, AuthMethod::Agent(agent) if agent.id == method));
    if !offered {
        return Err(agent_client_protocol::Error::invalid_params().data(format!(
            "`{}` is not a method the agent signs in with itself",
            method.0
        )));
    }
    Ok(backend.authenticate(method, meta))
}

/// The methods offered to a client: the agent's own to every client, the
/// terminal ones to a client that runs terminal logins.
pub(crate) fn offered_auth_methods(methods: &[AuthMethod], terminal: bool) -> Vec<AuthMethod> {
    methods
        .iter()
        .filter(|method| terminal || !matches!(method, AuthMethod::Terminal(_)))
        .cloned()
        .collect()
}

/// The `_meta` of an `initialize` response: which ACP acp-adapter speaks,
/// which deliveries of a prompt sent during a turn the agent honours, and
/// whether it takes a prompt's context, and where it puts a session's
/// standing instructions.
pub(crate) fn revision_meta(backend: &impl Backend) -> serde_json::Map<String, Value> {
    let mut ours = json!({
        "acp": crate::revision::acp_revision().to_json(),
        DELIVERY: backend.delivering(),
    });
    if backend.takes_context() {
        ours[CONTEXT] = json!(1);
    }
    if let Some(placement) = backend.instructions() {
        ours[super::instructions::KEY] = json!(placement);
    }
    let mut meta = serde_json::Map::new();
    meta.insert("acpAdapter".into(), ours);
    meta
}

/// The v1 implementation of the adapter's ACP Agent.
struct V1Front<B> {
    backend: Arc<B>,
    running: Running,
}

impl<B: Backend> ConnectTo<Client> for V1Front<B> {
    async fn connect_to(
        self,
        client: impl ConnectTo<Agent>,
    ) -> Result<(), agent_client_protocol::Error> {
        let (inbox, mut received) = mpsc::unbounded_channel::<Inbox>();
        let builder = Agent
            .v1()
            .name("acp-adapter")
            .on_receive_request(
                {
                    let inbox = inbox.clone();
                    async move |request: InitializeRequest, responder, _cx| {
                        deliver(&inbox, Inbox::Initialize(Box::new(request), responder))
                    }
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                {
                    let inbox = inbox.clone();
                    async move |request: NewSessionRequest, responder, _cx| {
                        deliver(&inbox, Inbox::New(Box::new(request), responder))
                    }
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                {
                    let inbox = inbox.clone();
                    async move |request: LoadSessionRequest, responder, _cx| {
                        deliver(&inbox, Inbox::Load(Box::new(request), responder))
                    }
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                {
                    let inbox = inbox.clone();
                    async move |request: PromptRequest, responder, _cx| {
                        deliver(&inbox, Inbox::Prompt(request, responder))
                    }
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                {
                    let inbox = inbox.clone();
                    async move |request: QueueListRequest, responder, _cx| {
                        deliver(&inbox, Inbox::QueueList(request, responder))
                    }
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                {
                    let inbox = inbox.clone();
                    async move |request: QueueRemoveRequest, responder, _cx| {
                        deliver(&inbox, Inbox::QueueRemove(request, responder))
                    }
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                {
                    let inbox = inbox.clone();
                    async move |request: QueueDeliverRequest, responder, _cx| {
                        deliver(&inbox, Inbox::QueueDeliver(request, responder))
                    }
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                {
                    let inbox = inbox.clone();
                    async move |request: SetSessionConfigOptionRequest, responder, _cx| {
                        deliver(&inbox, Inbox::SetConfig(request, responder))
                    }
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_notification(
                {
                    let inbox = inbox.clone();
                    async move |notification: CancelNotification, _cx| {
                        deliver(&inbox, Inbox::Cancel(notification))
                    }
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .on_receive_request(
                {
                    let backend = self.backend.clone();
                    async move |_request: LogoutRequest,
                                responder: Responder<LogoutResponse>,
                                _cx| {
                        if !backend.info().logout {
                            return responder.respond_with_error(
                                agent_client_protocol::Error::method_not_found(),
                            );
                        }
                        // Signing out runs a program; it must not hold the
                        // other requests.
                        let logout = backend.logout();
                        tokio::spawn(async move {
                            let _ = match logout.await {
                                Ok(()) => responder.respond(LogoutResponse::new()),
                                Err(error) => responder.respond_with_error(error),
                            };
                        });
                        Ok(())
                    }
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                {
                    let backend = self.backend.clone();
                    async move |request: AuthenticateRequest,
                                responder: Responder<AuthenticateResponse>,
                                _cx| {
                        let signing_in = match sign_in(&*backend, request.method_id, request.meta) {
                            Ok(signing_in) => signing_in,
                            Err(error) => return responder.respond_with_error(error),
                        };
                        // Signing in may wait on the user; it must not hold
                        // the other requests.
                        tokio::spawn(async move {
                            let _ = match signing_in.await {
                                Ok(()) => responder.respond(AuthenticateResponse::new()),
                                Err(error) => responder.respond_with_error(error),
                            };
                        });
                        Ok(())
                    }
                },
                agent_client_protocol::on_receive_request!(),
            );
        #[cfg(feature = "session-title")]
        let builder =
            builder.on_receive_request(
                {
                    let inbox = inbox.clone();
                    async move |request: agent_client_protocol::v1::schema::SetSessionTitleRequest,
                            responder,
                            _cx| { deliver(&inbox, Inbox::SetTitle(request, responder)) }
                },
                agent_client_protocol::on_receive_request!(),
            );
        #[cfg(feature = "session-fork")]
        let builder = builder.on_receive_request(
            {
                let inbox = inbox.clone();
                async move |request: agent_client_protocol::v1::schema::ForkSessionRequest,
                            responder,
                            _cx| {
                    deliver(&inbox, Inbox::Fork(Box::new(request), responder))
                }
            },
            agent_client_protocol::on_receive_request!(),
        );
        let builder = builder.on_receive_request(
            {
                let backend = self.backend.clone();
                async move |request: ListSessionsRequest,
                            responder: Responder<ListSessionsResponse>,
                            _cx| {
                    if !backend.info().list_sessions {
                        return responder
                            .respond_with_error(agent_client_protocol::Error::method_not_found());
                    }
                    let listing = backend.list_sessions(ListQuery {
                        cwd: request.cwd,
                        cursor: request.cursor,
                    });
                    tokio::spawn(async move {
                        let _ = match listing.await {
                            Ok(page) => responder.respond(
                                ListSessionsResponse::new(page.sessions)
                                    .next_cursor(page.next_cursor),
                            ),
                            Err(error) => responder.respond_with_error(error),
                        };
                    });
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_request!(),
        );
        let backend = self.backend;
        let running = self.running;
        builder
            .connect_with(client, async move |cx| {
                let (calls, mut called) = mpsc::unbounded_channel::<ClientCall>();
                let caller = cx.clone();
                tokio::spawn(async move {
                    while let Some(call) = called.recv().await {
                        let cx = caller.clone();
                        tokio::spawn(async move {
                            let request = agent_client_protocol::UntypedMessage {
                                method: call.method,
                                params: call.params,
                            };
                            let _ = call.reply.send(cx.send_request(request).block_task().await);
                        });
                    }
                });
                let mut state = State {
                    backend,
                    cx: cx.clone(),
                    inbox,
                    running,
                    view: ClientView::default(),
                    client: ClientSide::default(),
                    calls,
                    elicitation: false,
                    sessions: HashMap::new(),
                    opening: HashMap::new(),
                    generation: 0,
                    prompts: HashMap::new(),
                    configs: HashMap::new(),
                    removals: HashMap::new(),
                    redeliveries: HashMap::new(),
                    next_request: 0,
                };
                loop {
                    tokio::select! {
                        message = received.recv() => match message {
                            Some(message) => state.handle(message).await,
                            None => break,
                        },
                        () = cx.incoming_closed() => break,
                    }
                }
                Ok(())
            })
            .await
    }
}

fn deliver(
    inbox: &mpsc::UnboundedSender<Inbox>,
    message: Inbox,
) -> agent_client_protocol::Result<()> {
    inbox
        .send(message)
        .map_err(|_| agent_client_protocol::Error::internal_error().data("the adapter stopped"))
}

enum Inbox {
    Initialize(Box<InitializeRequest>, Responder<InitializeResponse>),
    New(Box<NewSessionRequest>, Responder<NewSessionResponse>),
    Load(Box<LoadSessionRequest>, Responder<LoadSessionResponse>),
    #[cfg(feature = "session-fork")]
    Fork(
        Box<agent_client_protocol::v1::schema::ForkSessionRequest>,
        Responder<agent_client_protocol::v1::schema::ForkSessionResponse>,
    ),
    Prompt(PromptRequest, Responder<PromptResponse>),
    SetConfig(
        SetSessionConfigOptionRequest,
        Responder<SetSessionConfigOptionResponse>,
    ),
    Cancel(CancelNotification),
    QueueList(QueueListRequest, Responder<QueueListResponse>),
    QueueRemove(QueueRemoveRequest, Responder<QueueRemoveResponse>),
    QueueDeliver(QueueDeliverRequest, Responder<QueueDeliverResponse>),
    Agent(SessionId, Box<AgentEvent>),
    Answered(SessionId, AskId, Answer),
    #[cfg(feature = "session-title")]
    SetTitle(
        agent_client_protocol::v1::schema::SetSessionTitleRequest,
        Responder<agent_client_protocol::v1::schema::SetSessionTitleResponse>,
    ),
    /// The backend finished opening a session, off the receive loop.
    Opened(Box<Done>),
    /// The user's title was kept; the session takes it.
    #[cfg(feature = "session-title")]
    Retitled(SessionId, String),
}

/// A session the backend is opening, and the request that waits on it.
struct Opening {
    /// Tells this opening from a later one under the same id.
    generation: u64,
    #[cfg(feature = "session-title")]
    cwd: PathBuf,
    then: Then,
    /// The task opening it, which ends with the connection.
    task: Aborting,
}

/// The request an opening session answers once open.
enum Then {
    New(Responder<NewSessionResponse>),
    Load(Responder<LoadSessionResponse>),
    #[cfg(feature = "session-fork")]
    Fork(Responder<agent_client_protocol::v1::schema::ForkSessionResponse>),
}

impl Then {
    fn fail(self, error: agent_client_protocol::Error) -> agent_client_protocol::Result<()> {
        match self {
            Then::New(responder) => responder.respond_with_error(error),
            Then::Load(responder) => responder.respond_with_error(error),
            #[cfg(feature = "session-fork")]
            Then::Fork(responder) => responder.respond_with_error(error),
        }
    }
}

struct Live {
    session: Session,
    #[cfg(feature = "session-title")]
    cwd: PathBuf,
    commands: mpsc::UnboundedSender<AgentCommand>,
    /// The tasks awaiting the client's answer to each open question.
    asks: HashMap<AskId, AbortHandle>,
}

struct State<B> {
    backend: Arc<B>,
    cx: ConnectionTo<Client>,
    inbox: mpsc::UnboundedSender<Inbox>,
    /// Given to each agent, so that the connection waits for its end.
    running: Running,
    view: ClientView,
    /// What the client does for the agent, as its `initialize` said.
    client: ClientSide,
    /// Where requests for the client go to be sent.
    calls: mpsc::UnboundedSender<ClientCall>,
    /// The client takes form elicitations.
    elicitation: bool,
    sessions: HashMap<SessionId, Live>,
    /// Sessions the backend is still opening, by the id they were asked under.
    opening: HashMap<SessionId, Opening>,
    generation: u64,
    prompts: HashMap<RequestId, Responder<PromptResponse>>,
    configs: HashMap<RequestId, Responder<SetSessionConfigOptionResponse>>,
    removals: HashMap<RequestId, Responder<QueueRemoveResponse>>,
    redeliveries: HashMap<RequestId, Responder<QueueDeliverResponse>>,
    next_request: u64,
}

impl<B: Backend> State<B> {
    async fn handle(&mut self, message: Inbox) {
        let result = match message {
            Inbox::Initialize(request, responder) => self.initialize(*request, responder),
            Inbox::New(request, responder) => self.new_session(*request, responder),
            Inbox::Load(request, responder) => self.load_session(*request, responder),
            #[cfg(feature = "session-fork")]
            Inbox::Fork(request, responder) => {
                let instructions =
                    super::instructions::accept(request.meta.as_ref(), self.backend.instructions());
                match (self.backend.info().fork_session, instructions) {
                    (false, _) => responder
                        .respond_with_error(agent_client_protocol::Error::method_not_found()),
                    (true, Err(error)) => responder.respond_with_error(error),
                    (true, Ok(instructions)) => {
                        let open = Open {
                            session_id: fork_id(),
                            cwd: request.cwd,
                            mcp_servers: request.mcp_servers,
                            load: false,
                            fork: Some(request.session_id),
                            replay: true,
                            given_up: GivenUp::default(),
                            client: self.client.clone(),
                            prompt_suggestions: self.view.prompt_suggestions,
                            instructions,
                        };
                        self.open(open, Then::Fork(responder))
                    }
                }
            }
            Inbox::Opened(done) => self.opened(*done),
            Inbox::Prompt(request, responder) => self.prompt(request, responder),
            Inbox::SetConfig(request, responder) => self.set_config_option(request, responder),
            Inbox::Cancel(notification) => {
                self.with_session(&notification.session_id, Session::cancel);
                Ok(())
            }
            Inbox::QueueList(request, responder) => {
                let prompts = self.sessions.get(&request.session_id).map(|live| {
                    live.session
                        .held()
                        .into_iter()
                        .map(HeldPrompt::from)
                        .collect()
                });
                match prompts {
                    Some(prompts) => responder.respond(QueueListResponse { prompts }),
                    None => responder.respond_with_error(no_session(&request.session_id)),
                }
            }
            Inbox::QueueRemove(request, responder) => {
                if !self.sessions.contains_key(&request.session_id) {
                    responder.respond_with_error(no_session(&request.session_id))
                } else {
                    let id = PromptId(request.prompt_id);
                    let request_id = self.request_id();
                    self.removals.insert(request_id, responder);
                    self.with_session(&request.session_id, |session| {
                        session.remove(request_id, &id)
                    });
                    Ok(())
                }
            }
            Inbox::QueueDeliver(request, responder) => {
                if !self.sessions.contains_key(&request.session_id) {
                    responder.respond_with_error(no_session(&request.session_id))
                } else {
                    let id = PromptId(request.prompt_id);
                    let request_id = self.request_id();
                    self.redeliveries.insert(request_id, responder);
                    self.with_session(&request.session_id, |session| {
                        session.deliver(request_id, &id, request.delivery)
                    });
                    Ok(())
                }
            }
            Inbox::Agent(session, event) => {
                self.with_session(&session, |live| live.agent(*event));
                Ok(())
            }
            Inbox::Answered(session, ask, answer) => {
                if let Some(live) = self.sessions.get_mut(&session) {
                    live.asks.remove(&ask);
                }
                self.with_session(&session, |live| live.answered(ask, answer));
                Ok(())
            }
            #[cfg(feature = "session-title")]
            Inbox::SetTitle(request, responder) => {
                let inbox = self.inbox.clone();
                let id = request.session_id.clone();
                let cwd = self.sessions.get(&id).map(|live| live.cwd.clone());
                match keep_title(self.backend.as_ref(), id.clone(), cwd, &request.title) {
                    Ok(keeping) => {
                        tokio::spawn(async move {
                            match keeping.await {
                                Ok(title) => {
                                    let _ = responder.respond(
                                        agent_client_protocol::v1::schema::SetSessionTitleResponse::new(
                                            title.clone(),
                                        ),
                                    );
                                    let _ = inbox.send(Inbox::Retitled(id, title));
                                }
                                Err(error) => {
                                    let _ = responder.respond_with_error(error);
                                }
                            }
                        });
                        Ok(())
                    }
                    Err(error) => responder.respond_with_error(error),
                }
            }
            #[cfg(feature = "session-title")]
            Inbox::Retitled(session, title) => {
                self.with_session(&session, |live| live.retitle(title));
                Ok(())
            }
        };
        if let Err(error) = result {
            tracing::warn!(%error, "could not answer the client");
        }
    }

    fn initialize(
        &mut self,
        request: InitializeRequest,
        responder: Responder<InitializeResponse>,
    ) -> agent_client_protocol::Result<()> {
        let capabilities = &request.client_capabilities;
        self.view = ClientView {
            subagents: capabilities.subagents.is_some(),
            compaction: capabilities
                .session
                .as_ref()
                .is_some_and(|session| session.compaction.is_some()),
            prompt_suggestions: prompt_suggestions(capabilities.session.as_ref()),
            protocol: Protocol::V1,
        };
        self.client = ClientSide::new(
            capabilities.fs.read_text_file,
            capabilities.fs.write_text_file,
            capabilities.terminal,
            self.calls.clone(),
        );
        self.elicitation = capabilities
            .elicitation
            .as_ref()
            .is_some_and(|elicitation| elicitation.form.is_some());
        let terminal = capabilities.auth.terminal;
        let info = self.backend.info();
        let sessions = session_capabilities(&info);
        let mut auth = AgentAuthCapabilities::new();
        if info.logout {
            auth = auth.logout(LogoutCapabilities::new());
        }
        let auth_methods = offered_auth_methods(&info.auth_methods, terminal);
        let mut implementation = Implementation::new(info.name, info.version);
        if let Some(title) = info.title {
            implementation = implementation.title(title);
        }
        responder.respond(
            InitializeResponse::new(ProtocolVersion::V1)
                .agent_capabilities(
                    AgentCapabilities::new()
                        .load_session(info.load_session)
                        .prompt_capabilities(
                            PromptCapabilities::new()
                                .image(info.image)
                                .embedded_context(info.embedded_context),
                        )
                        .session_capabilities(sessions)
                        .auth(auth),
                )
                .auth_methods(auth_methods)
                .agent_info(implementation)
                .meta(revision_meta(self.backend.as_ref())),
        )
    }

    fn new_session(
        &mut self,
        request: NewSessionRequest,
        responder: Responder<NewSessionResponse>,
    ) -> agent_client_protocol::Result<()> {
        let instructions =
            match super::instructions::accept(request.meta.as_ref(), self.backend.instructions()) {
                Ok(instructions) => instructions,
                Err(error) => return responder.respond_with_error(error),
            };
        let open = Open {
            session_id: self.backend.new_session_id(),
            cwd: request.cwd,
            mcp_servers: request.mcp_servers,
            load: false,
            fork: None,
            replay: false,
            given_up: GivenUp::default(),
            client: self.client.clone(),
            prompt_suggestions: self.view.prompt_suggestions,
            instructions,
        };
        self.open(open, Then::New(responder))
    }

    fn load_session(
        &mut self,
        request: LoadSessionRequest,
        responder: Responder<LoadSessionResponse>,
    ) -> agent_client_protocol::Result<()> {
        let instructions =
            match super::instructions::accept(request.meta.as_ref(), self.backend.instructions()) {
                Ok(instructions) => instructions,
                Err(error) => return responder.respond_with_error(error),
            };
        let open = Open {
            session_id: request.session_id.clone(),
            cwd: request.cwd,
            mcp_servers: request.mcp_servers,
            load: true,
            fork: None,
            replay: true,
            given_up: GivenUp::default(),
            client: self.client.clone(),
            prompt_suggestions: self.view.prompt_suggestions,
            instructions,
        };
        self.open(open, Then::Load(responder))
    }

    /// Asks the backend to open a session. Starting an agent can take long,
    /// so it runs off the receive loop and comes back as [`Inbox::Opened`];
    /// the other sessions are served meanwhile.
    fn open(&mut self, open: Open, then: Then) -> agent_client_protocol::Result<()> {
        let proposed = open.session_id.clone();
        if self.sessions.contains_key(&proposed) || self.opening.contains_key(&proposed) {
            return then.fail(already_open(&proposed));
        }
        self.generation += 1;
        #[cfg(feature = "session-title")]
        let cwd = open.cwd.clone();
        let inbox = self.inbox.clone();
        let task = spawn_open(&self.backend, open, self.generation, move |done| {
            let _ = inbox.send(Inbox::Opened(Box::new(done)));
        });
        let opening = Opening {
            generation: self.generation,
            #[cfg(feature = "session-title")]
            cwd,
            then,
            task,
        };
        self.opening.insert(proposed, opening);
        Ok(())
    }

    /// Takes in a session the backend opened, starts listening to its
    /// agent, and answers the request that opened it.
    fn opened(
        &mut self,
        Done {
            proposed,
            generation,
            opened,
        }: Done,
    ) -> agent_client_protocol::Result<()> {
        if self
            .opening
            .get(&proposed)
            .is_none_or(|opening| opening.generation != generation)
        {
            // Its request was given up; the agent it opened ends with it.
            return Ok(());
        }
        let Opening {
            #[cfg(feature = "session-title")]
            cwd,
            then,
            task,
            ..
        } = self.opening.remove(&proposed).expect("just found");
        task.finished();
        let opened = match opened {
            Ok(opened) => opened,
            Err(error) => return then.fail(error),
        };
        let session_id = opened.session_id.clone().unwrap_or(proposed);
        if self.sessions.contains_key(&session_id) {
            return then.fail(already_open(&session_id));
        }
        let mut session =
            Session::new(session_id.clone(), self.view).with_delivering(self.backend.delivering());
        let config_options = opened.config_options;
        session.offer(config_options.clone());
        session.remember(opened.prompts);
        let mut history = Vec::new();
        for entry in opened.history {
            let event = match entry {
                HistoryEntry::Update { session, update } => AgentEvent::Update {
                    session,
                    update: *update,
                },
                #[cfg(feature = "v2")]
                HistoryEntry::V2Update { .. } => continue,
                HistoryEntry::TurnBegan { .. } | HistoryEntry::TurnEnded { .. } => continue,
            };
            // History goes through the same routing as live updates.
            for effect in session.agent(event) {
                if let Effect::Update { session, update } = effect {
                    history.push((session, update));
                }
            }
        }
        let AgentLink { commands, events } = opened.link;
        let inbox = self.inbox.clone();
        let id = session_id.clone();
        ending::forward(events, self.running.clone(), move |event| {
            inbox
                .send(Inbox::Agent(id.clone(), Box::new(event)))
                .is_ok()
        });
        self.sessions.insert(
            session_id.clone(),
            Live {
                session,
                #[cfg(feature = "session-title")]
                cwd,
                commands,
                asks: HashMap::new(),
            },
        );
        match then {
            Then::New(responder) => responder.respond(
                NewSessionResponse::new(session_id)
                    .config_options((!config_options.is_empty()).then_some(config_options)),
            ),
            Then::Load(responder) => {
                for (session, update) in history {
                    self.cx
                        .send_notification(SessionNotification::new(session, update))?;
                }
                responder.respond(
                    LoadSessionResponse::new()
                        .config_options((!config_options.is_empty()).then_some(config_options)),
                )
            }
            #[cfg(feature = "session-fork")]
            Then::Fork(responder) => {
                // The client learns the copy's id from the answer, so its
                // history follows the answer rather than going before it.
                responder.respond(
                    agent_client_protocol::v1::schema::ForkSessionResponse::new(session_id)
                        .config_options((!config_options.is_empty()).then_some(config_options)),
                )?;
                for (session, update) in history {
                    self.cx
                        .send_notification(SessionNotification::new(session, update))?;
                }
                Ok(())
            }
        }
    }

    fn prompt(
        &mut self,
        request: PromptRequest,
        responder: Responder<PromptResponse>,
    ) -> agent_client_protocol::Result<()> {
        if !self.sessions.contains_key(&request.session_id) {
            return responder.respond_with_error(no_session(&request.session_id));
        }
        let meta = PromptMeta::read(request.meta.as_ref());
        let delivery = match meta.delivery {
            Ok(delivery) => delivery,
            Err(error) => {
                return responder.respond_with_error(
                    agent_client_protocol::Error::invalid_params().data(error),
                );
            }
        };
        let context = match meta.context {
            Ok(context) => context,
            Err(error) => {
                return responder.respond_with_error(
                    agent_client_protocol::Error::invalid_params().data(error),
                );
            }
        };
        let id = self.request_id();
        self.prompts.insert(id, responder);
        let submit = Submit {
            prompt: request.prompt,
            key: meta.key,
            delivery,
            context,
        };
        self.with_session(&request.session_id, |session| session.prompt(id, submit));
        Ok(())
    }

    fn set_config_option(
        &mut self,
        request: SetSessionConfigOptionRequest,
        responder: Responder<SetSessionConfigOptionResponse>,
    ) -> agent_client_protocol::Result<()> {
        if !self.sessions.contains_key(&request.session_id) {
            return responder.respond_with_error(no_session(&request.session_id));
        }
        let id = RequestId(self.next_request);
        self.next_request += 1;
        self.configs.insert(id, responder);
        self.with_session(&request.session_id, |session| {
            session.set_config_option(id, request.config_id, request.value)
        });
        Ok(())
    }

    /// A number for a request the session answers later.
    fn request_id(&mut self) -> RequestId {
        let id = RequestId(self.next_request);
        self.next_request += 1;
        id
    }

    /// Runs `step` on a session and carries out its effects.
    fn with_session(&mut self, id: &SessionId, step: impl FnOnce(&mut Session) -> Vec<Effect>) {
        let Some(live) = self.sessions.get_mut(id) else {
            return;
        };
        let effects = step(&mut live.session);
        for effect in effects {
            if let Err(error) = self.carry_out(id, effect) {
                tracing::warn!(%error, "could not carry out an effect");
            }
        }
    }

    fn carry_out(&mut self, id: &SessionId, effect: Effect) -> agent_client_protocol::Result<()> {
        match effect {
            Effect::Respond { request, outcome } => {
                let Some(responder) = self.prompts.remove(&request) else {
                    return Ok(());
                };
                match outcome {
                    Outcome::Stopped(stop) => responder.respond(PromptResponse::new(stop)),
                    Outcome::Failed(error) => responder.respond_with_error(
                        agent_client_protocol::Error::internal_error().data(error),
                    ),
                    Outcome::Invalid(error) => responder.respond_with_error(
                        agent_client_protocol::Error::invalid_params().data(error),
                    ),
                    Outcome::AuthRequired(error) => responder.respond_with_error(
                        agent_client_protocol::Error::auth_required().data(error),
                    ),
                    // A v1 session answers neither way; kept total.
                    Outcome::Inserted(_) => {
                        responder.respond(PromptResponse::new(StopReason::EndTurn))
                    }
                    Outcome::Dropped => {
                        responder.respond(PromptResponse::new(StopReason::Cancelled))
                    }
                }
            }
            Effect::Configured { request, result } => {
                let Some(responder) = self.configs.remove(&request) else {
                    return Ok(());
                };
                match result {
                    Ok(options) => responder.respond(SetSessionConfigOptionResponse::new(options)),
                    Err(error) => responder.respond_with_error(
                        agent_client_protocol::Error::invalid_params().data(error),
                    ),
                }
            }
            Effect::Removed { request, removed } => match self.removals.remove(&request) {
                Some(responder) => responder.respond(QueueRemoveResponse { removed }),
                None => Ok(()),
            },
            Effect::Redelivered {
                request,
                redelivery,
            } => match self.redeliveries.remove(&request) {
                Some(responder) => responder.respond(QueueDeliverResponse { status: redelivery }),
                None => Ok(()),
            },
            // v2 only.
            Effect::Inserted { .. }
            | Effect::State(_)
            | Effect::ContextRead { .. }
            | Effect::McpAnswered { .. } => Ok(()),
            #[cfg(feature = "v2")]
            Effect::Background | Effect::V2Update { .. } => Ok(()),
            #[cfg(feature = "turn-usage")]
            Effect::TurnUsage(_) => Ok(()),
            Effect::Update { session, update } => self
                .cx
                .send_notification(SessionNotification::new(session, update)),
            Effect::Agent(command) => {
                if let Some(live) = self.sessions.get(id) {
                    // A closed link means the agent is gone; its end comes
                    // as an event.
                    let _ = live.commands.send(command);
                }
                Ok(())
            }
            Effect::QueueChanged => {
                let prompts = self
                    .sessions
                    .get(id)
                    .map(|live| {
                        live.session
                            .held()
                            .into_iter()
                            .map(HeldPrompt::from)
                            .collect()
                    })
                    .unwrap_or_default();
                self.cx.send_notification(QueueChangedNotification {
                    session_id: id.clone(),
                    prompts,
                })
            }
            Effect::Doing(activity) => self.cx.send_notification(ActivityNotification {
                session_id: id.clone(),
                activity,
            }),
            Effect::UsageLimits(usage) => {
                self.cx.send_notification(UsageLimitsChangedNotification {
                    session_id: id.clone(),
                    usage,
                })
            }
            Effect::Ask { ask, question } => {
                let cx = self.cx.clone();
                let inbox = self.inbox.clone();
                let session = id.clone();
                let elicitation = self.elicitation;
                let asked = ask.clone();
                let task = tokio::spawn(async move {
                    let answer = ask_client(&cx, question, elicitation).await;
                    let _ = inbox.send(Inbox::Answered(session, asked, answer));
                });
                if let Some(live) = self.sessions.get_mut(id) {
                    live.asks.insert(ask, task.abort_handle());
                }
                Ok(())
            }
            Effect::Withdraw { ask } => {
                // Dropping the request the task awaits sends the client
                // `$/cancel_request` for it.
                if let Some(task) = self
                    .sessions
                    .get_mut(id)
                    .and_then(|live| live.asks.remove(&ask))
                {
                    task.abort();
                }
                Ok(())
            }
        }
    }
}

/// The session capabilities the agent behind the adapter has.
fn session_capabilities(info: &AgentInfo) -> SessionCapabilities {
    let capabilities =
        SessionCapabilities::new().list(info.list_sessions.then(SessionListCapabilities::new));
    #[cfg(feature = "session-title")]
    let capabilities = capabilities.title(
        info.set_title
            .then(agent_client_protocol::v1::schema::SessionTitleCapabilities::new),
    );
    #[cfg(feature = "session-fork")]
    let capabilities = capabilities.fork(
        info.fork_session
            .then(agent_client_protocol::v1::schema::SessionForkCapabilities::new),
    );
    capabilities
}

/// Whether a v1 client offers the prompts the agent suggests.
fn prompt_suggestions(
    session: Option<&agent_client_protocol::v1::schema::ClientSessionCapabilities>,
) -> bool {
    #[cfg(feature = "prompt-suggestions")]
    {
        session.is_some_and(|session| session.prompt_suggestions.is_some())
    }
    #[cfg(not(feature = "prompt-suggestions"))]
    {
        let _ = session;
        false
    }
}

/// The id proposed for a fork. It is never the id a backend would hand out
/// for a new session, which may be one the backend was told to continue.
#[cfg(feature = "session-fork")]
pub(crate) fn fork_id() -> SessionId {
    SessionId::new(uuid::Uuid::new_v4().to_string())
}

#[cfg(feature = "session-title")]
/// Starts keeping a title the user set, once it is checked: trimmed, and
/// not empty.
pub(crate) fn keep_title<B: Backend + ?Sized>(
    backend: &B,
    session: SessionId,
    cwd: Option<PathBuf>,
    title: &str,
) -> Result<
    BoxFuture<'static, Result<String, agent_client_protocol::Error>>,
    agent_client_protocol::Error,
> {
    if !backend.info().set_title {
        return Err(agent_client_protocol::Error::method_not_found());
    }
    let title = title.trim();
    if title.is_empty() {
        return Err(agent_client_protocol::Error::invalid_params()
            .data("a session's title is not empty".to_string()));
    }
    Ok(backend.set_title(session, cwd, title.to_string()))
}

fn no_session(id: &SessionId) -> agent_client_protocol::Error {
    agent_client_protocol::Error::invalid_params().data(format!("no session {} is open", id.0))
}

/// A backend's opening of a session, as it finished.
pub(crate) struct Done {
    pub(crate) proposed: SessionId,
    pub(crate) generation: u64,
    pub(crate) opened: Result<Opened, agent_client_protocol::Error>,
}

/// An opening's task, which is aborted when dropped, so that an opening ends
/// with the close or the connection that gave it up. Aborting stops only the
/// task: the backend's call, on the blocking pool, runs on until it returns,
/// so dropping also gives the opening up, which tells the call to return.
pub(crate) struct Aborting {
    task: tokio::task::AbortHandle,
    /// `None` once the opening finished, which is then not given up.
    given_up: Option<GivenUp>,
}

impl Aborting {
    /// Drops the task of an opening that finished, without giving it up.
    pub(crate) fn finished(mut self) {
        self.given_up = None;
    }
}

impl Drop for Aborting {
    fn drop(&mut self) {
        if let Some(given_up) = &self.given_up {
            given_up.give_up();
        }
        self.task.abort();
    }
}

/// Opens a session on the backend in a task of its own, off the receive
/// loop. The call itself, whose synchronous part may look through the disk,
/// runs on the blocking pool, so it holds up nothing even on a runtime of one
/// thread; the opening it returns runs in the task. `done` is given the
/// outcome.
pub(crate) fn spawn_open<B: Backend>(
    backend: &Arc<B>,
    open: Open,
    generation: u64,
    done: impl FnOnce(Done) + Send + 'static,
) -> Aborting {
    spawn_open_with_permissions(backend, open, None, generation, done)
}

pub(crate) fn spawn_open_with_permissions<B: Backend>(
    backend: &Arc<B>,
    open: Open,
    profile: Option<super::permissions::Profile>,
    generation: u64,
    done: impl FnOnce(Done) + Send + 'static,
) -> Aborting {
    let backend = backend.clone();
    let proposed = open.session_id.clone();
    let given_up = open.given_up.clone();
    let task = tokio::spawn(async move {
        let opened =
            match tokio::task::spawn_blocking(move || backend.open_with_permissions(open, profile))
                .await
            {
                Ok(opening) => opening.await,
                Err(error) => {
                    Err(agent_client_protocol::Error::internal_error().data(error.to_string()))
                }
            };
        done(Done {
            proposed,
            generation,
            opened,
        });
    });
    Aborting {
        task: task.abort_handle(),
        given_up: Some(given_up),
    }
}

fn already_open(id: &SessionId) -> agent_client_protocol::Error {
    agent_client_protocol::Error::invalid_params().data(format!("session {} is already open", id.0))
}

/// Asks the client `question` and waits for the answer. A client that fails
/// the request has given no answer.
async fn ask_client(cx: &ConnectionTo<Client>, question: Question, elicitation: bool) -> Answer {
    match question {
        Question::Form { request, .. } => {
            if !elicitation {
                return Answer::Cancelled;
            }
            match cx.send_request(request).block_task().await {
                Ok(response) => Answer::Form { response },
                Err(_) => Answer::Cancelled,
            }
        }

        Question::Permission {
            session,
            tool_call,
            options,
            ..
        } => {
            let request = RequestPermissionRequest::new(session, tool_call, options);
            match cx.send_request(request).block_task().await {
                Ok(response) => match response.outcome {
                    RequestPermissionOutcome::Selected(selected) => Answer::Selected {
                        option: selected.option_id.0.to_string(),
                    },
                    _ => Answer::Cancelled,
                },
                Err(_) => Answer::Cancelled,
            }
        }
        Question::Choice {
            session,
            tool_call,
            questions,
        }
        | Question::Prompt {
            session,
            tool_call,
            questions,
        } if elicitation => {
            let request = choice_elicitation(&session, &tool_call.tool_call_id.0, &questions);
            let Ok(request) = serde_json::from_value::<CreateElicitationRequest>(request) else {
                return Answer::Cancelled;
            };
            match cx.send_request(request).block_task().await {
                Ok(response) => choice_answer(&response, &questions),
                Err(_) => Answer::Cancelled,
            }
        }
        Question::Choice {
            session,
            tool_call,
            questions,
        }
        | Question::Prompt {
            session,
            tool_call,
            questions,
        } => {
            // Without elicitation, the first question goes as a permission
            // request with one option per answer.
            let Some(first) = questions.first() else {
                return Answer::Chosen {
                    answers: Vec::new(),
                };
            };
            let mut options: Vec<PermissionOption> = first
                .options
                .iter()
                .enumerate()
                .map(|(index, option)| {
                    PermissionOption::new(
                        format!("choice-{index}"),
                        option.label.clone(),
                        PermissionOptionKind::AllowOnce,
                    )
                })
                .collect();
            options.push(PermissionOption::new(
                "dismiss",
                "Dismiss",
                PermissionOptionKind::RejectOnce,
            ));
            let request = RequestPermissionRequest::new(session, tool_call, options);
            match cx.send_request(request).block_task().await {
                Ok(response) => match response.outcome {
                    RequestPermissionOutcome::Selected(selected) => selected
                        .option_id
                        .0
                        .strip_prefix("choice-")
                        .and_then(|index| index.parse::<usize>().ok())
                        .and_then(|index| first.options.get(index))
                        .map(|option| {
                            let mut answers = vec![vec![option.label.clone()]];
                            answers.resize(questions.len(), Vec::new());
                            Answer::Chosen { answers }
                        })
                        .unwrap_or(Answer::Cancelled),
                    _ => Answer::Cancelled,
                },
                Err(_) => Answer::Cancelled,
            }
        }
    }
}

/// The form elicitation for `questions`: one field per question, named
/// `q<index>`, a single choice or a list of choices from its options.
pub fn choice_elicitation(
    session: &SessionId,
    tool_call: &str,
    questions: &[ChoiceQuestion],
) -> Value {
    let mut properties = serde_json::Map::new();
    let mut required = Vec::new();
    for (index, question) in questions.iter().enumerate() {
        let choices: Vec<Value> = question
            .options
            .iter()
            .map(|option| {
                let mut choice = json!({ "const": option.label, "title": option.label });
                if let Some(description) = &option.description {
                    choice["description"] = json!(description);
                }
                choice
            })
            .collect();
        let title = question
            .header
            .clone()
            .unwrap_or_else(|| question.question.clone());
        let field = if question.options.is_empty() {
            json!({ "type": "string", "title": title, "description": question.question })
        } else if question.multiple {
            json!({
                "type": "array", "title": title, "description": question.question,
                "items": { "anyOf": choices },
            })
        } else {
            json!({
                "type": "string", "title": title, "description": question.question,
                "oneOf": choices,
            })
        };
        let name = format!("q{index}");
        required.push(json!(name));
        properties.insert(name, field);
    }
    let message = match questions {
        [only] => only.question.clone(),
        _ => "The agent has questions for you.".to_string(),
    };
    json!({
        "sessionId": session.0,
        "toolCallId": tool_call,
        "mode": "form",
        "message": message,
        "requestedSchema": { "type": "object", "properties": properties, "required": required },
    })
}

/// The answer an elicitation response gives to `questions`.
pub fn choice_answer(response: &CreateElicitationResponse, questions: &[ChoiceQuestion]) -> Answer {
    choice_answer_value(
        &serde_json::to_value(response).unwrap_or_default(),
        questions,
    )
}

/// The answer an elicitation response, in its wire form, gives to
/// `questions`; the form is the same in both protocol versions.
pub(crate) fn choice_answer_value(response: &Value, questions: &[ChoiceQuestion]) -> Answer {
    if response["action"] != "accept" {
        return Answer::Cancelled;
    }
    let content = &response["content"];
    let answers = (0..questions.len())
        .map(|index| match &content[format!("q{index}")] {
            Value::String(label) => vec![label.clone()],
            Value::Array(labels) => labels
                .iter()
                .filter_map(|label| label.as_str().map(str::to_string))
                .collect(),
            _ => Vec::new(),
        })
        .collect();
    Answer::Chosen { answers }
}

/// A prompt response's stop reason, for tests that read one back.
pub fn stop_reason(response: &PromptResponse) -> StopReason {
    response.stop_reason
}
