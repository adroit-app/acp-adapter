//! The ACP v2 front: the same sessions as v1, told the v2 way. A prompt is
//! answered when the agent takes it, with the message id it was taken as;
//! the session reports `running`, `requires_action` and `idle`; a resent
//! prompt is recognised by its `idempotencyKey`; `session/resume` replays
//! the agent's history; `session/close` ends the session.
//!
//! What v2 has no equivalent for stays acp-adapter's own extension: the
//! queue methods and `_meta.acpAdapter.delivery`.

mod checkpoint;
#[cfg(feature = "session-options")]
mod options;
mod permissions;
mod tui;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use agent_client_protocol::v2::schema as v2;
use agent_client_protocol::v2::{ConnectionTo, Responder};
use agent_client_protocol::{Agent, Client, ConnectTo};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

use crate::acp::v1::schema as v1;
use crate::adapter::agent::{AgentCommand, AgentEvent, Answer, AskId, PromptId, Question};
use crate::adapter::convert;
use crate::adapter::ending::{self, AgentEnd, Running};
use crate::adapter::ext::{
    ActivityNotification, CONTEXT_BREAKDOWN, CheckpointRequest, CheckpointResponse, ContextRequest,
    ContextResponse, HeldPrompt, IdleRequest, IdleResponse, MCP, McpChangeRequest,
    McpChangeResponse, McpRequest, McpResponse, PromptMeta, QueueChangedNotification,
    QueueDeliverRequest, QueueDeliverResponse, QueueListRequest, QueueListResponse,
    QueueRemoveRequest, QueueRemoveResponse, RestoreRequest, RestoreResponse, TuiRequest,
    TuiResponse, UsageLimitsChangedNotification,
};
use crate::adapter::server::{
    Aborting, AgentLink, Backend, Done, GivenUp, HistoryEntry, Open, choice_elicitation,
    offered_auth_methods, revision_meta, sign_in, spawn_open_with_permissions,
};
use crate::adapter::session::{
    Activity, ClientView, Effect, Ending, Outcome, Protocol, RequestId, Session, Submit,
};
use crate::mcp::{McpAnswer, McpAsk};

/// The v2 implementation of the adapter's ACP Agent, for
/// [`crate::adapter::Adapter`] to route v2 connections to.
pub(crate) struct V2Front<B> {
    pub(crate) backend: Arc<B>,
    pub(crate) running: Running,
}

/// Who waits for an answer about the MCP servers.
enum McpResponder {
    List(Responder<McpResponse>),
    Change(Responder<McpChangeResponse>),
}

impl McpResponder {
    fn refuse(self, error: crate::acp::Error) -> crate::acp::Result<()> {
        match self {
            Self::List(responder) => responder.respond_with_error(error),
            Self::Change(responder) => responder.respond_with_error(error),
        }
    }
}

enum Inbox {
    Initialize(
        Box<v2::InitializeRequest>,
        Responder<v2::InitializeResponse>,
    ),
    /// Whether the agent resumes a conversation in another folder, and the
    /// answer to `initialize` that waited for it.
    MovesTold(
        bool,
        Box<(v2::InitializeResponse, v2::Meta)>,
        Responder<v2::InitializeResponse>,
    ),
    #[cfg(feature = "session-options")]
    Options(
        Box<v2::SessionOptionsRequest>,
        Responder<v2::SessionOptionsResponse>,
    ),
    #[cfg(feature = "session-options")]
    OptionsRead(
        u64,
        crate::acp::Result<Vec<v1::SessionConfigOption>>,
        Responder<v2::SessionOptionsResponse>,
    ),
    New(
        Box<v2::NewSessionRequest>,
        Responder<v2::NewSessionResponse>,
    ),
    Resume(
        Box<v2::ResumeSessionRequest>,
        Responder<v2::ResumeSessionResponse>,
    ),
    #[cfg(feature = "session-fork")]
    Fork(
        Box<v2::ForkSessionRequest>,
        Responder<v2::ForkSessionResponse>,
    ),
    Close(v2::CloseSessionRequest, Responder<v2::CloseSessionResponse>),
    List(
        Box<v2::ListSessionsRequest>,
        Responder<v2::ListSessionsResponse>,
    ),
    Prompt(v2::PromptRequest, Responder<v2::PromptResponse>),
    SetConfig(
        Box<v2::SetSessionConfigOptionRequest>,
        Responder<v2::SetSessionConfigOptionResponse>,
    ),
    Cancel(v2::CancelSessionNotification),
    Idle(IdleRequest, Responder<IdleResponse>),
    Context(ContextRequest, Responder<ContextResponse>),
    Mcp(McpRequest, Responder<McpResponse>),
    McpChange(McpChangeRequest, Responder<McpChangeResponse>),
    Checkpoint(CheckpointRequest, Responder<CheckpointResponse>),
    Tui(TuiRequest, Responder<TuiResponse>),
    TuiChecked(Box<tui::Checked>),
    CheckpointChecked(
        v1::SessionId,
        u64,
        String,
        crate::acp::Result<()>,
        Responder<CheckpointResponse>,
    ),
    Restore(RestoreRequest, Responder<RestoreResponse>),
    ConfigurationExpired(v1::SessionId, u64, u64),
    #[cfg(feature = "session-options")]
    InitialExpired(v1::SessionId, u64, u64),
    #[cfg(feature = "session-options")]
    InitialNext(v1::SessionId, u64, u64),
    QueueList(QueueListRequest, Responder<QueueListResponse>),
    QueueRemove(QueueRemoveRequest, Responder<QueueRemoveResponse>),
    QueueDeliver(QueueDeliverRequest, Responder<QueueDeliverResponse>),
    Agent(v1::SessionId, u64, Box<AgentEvent>),
    Answered(v1::SessionId, u64, AskId, Answer),
    #[cfg(feature = "session-title")]
    SetTitle(
        v2::SetSessionTitleRequest,
        Responder<v2::SetSessionTitleResponse>,
    ),
    /// The backend finished opening a session, off the receive loop.
    Opened(Box<Done>),
    /// The user's title was kept; the session takes it.
    #[cfg(feature = "session-title")]
    Retitled(v1::SessionId, u64, String),
    #[cfg(feature = "session-title")]
    RetitleFailed(v1::SessionId, u64),
}

/// A session the backend is opening, and the request that waits on it.
struct Opening {
    /// Tells this opening from a later one under the same id.
    generation: u64,
    cwd: PathBuf,
    then: Then,
    /// The task opening it, which ends with the connection or a close.
    task: Aborting,
    permissions: Option<super::permissions::Profile>,
    instructions: Option<String>,
}

/// The request an opening session answers once open.
enum Then {
    #[cfg(feature = "session-options")]
    Initial {
        then: Box<Then>,
        values: Vec<v2::InitialSessionConfigOption>,
    },
    New(Responder<v2::NewSessionResponse>),
    Resume {
        responder: Responder<v2::ResumeSessionResponse>,
        replay: bool,
    },
    #[cfg(feature = "session-fork")]
    Fork(Responder<v2::ForkSessionResponse>),
}

impl Then {
    #[cfg(feature = "session-options")]
    fn with_initial(self, values: Vec<v2::InitialSessionConfigOption>) -> Self {
        if values.is_empty() {
            self
        } else {
            Self::Initial {
                then: Box::new(self),
                values,
            }
        }
    }

    fn fail(self, error: crate::acp::Error) -> crate::acp::Result<()> {
        match self {
            #[cfg(feature = "session-options")]
            Then::Initial { then, .. } => then.fail(error),
            Then::New(responder) => responder.respond_with_error(error),
            Then::Resume { responder, .. } => responder.respond_with_error(error),
            #[cfg(feature = "session-fork")]
            Then::Fork(responder) => responder.respond_with_error(error),
        }
    }
}

fn deliver(inbox: &mpsc::UnboundedSender<Inbox>, message: Inbox) -> crate::acp::Result<()> {
    inbox
        .send(message)
        .map_err(|_| crate::acp::Error::internal_error().data("the adapter stopped"))
}

impl<B: Backend> ConnectTo<Client> for V2Front<B> {
    async fn connect_to(self, client: impl ConnectTo<Agent>) -> crate::acp::Result<()> {
        let (inbox, mut received) = mpsc::unbounded_channel::<Inbox>();
        macro_rules! forward {
            ($request:ty, $variant:expr) => {{
                let inbox = inbox.clone();
                async move |request: $request, responder, _cx| {
                    deliver(&inbox, $variant(request, responder))
                }
            }};
        }
        let backend = self.backend.clone();
        let builder = Agent
            .v2()
            .name("acp-adapter")
            .on_receive_request(
                forward!(v2::InitializeRequest, |request, responder| {
                    Inbox::Initialize(Box::new(request), responder)
                }),
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                forward!(v2::NewSessionRequest, |request, responder| Inbox::New(
                    Box::new(request),
                    responder
                )),
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                forward!(
                    v2::ResumeSessionRequest,
                    |request, responder| Inbox::Resume(Box::new(request), responder)
                ),
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                forward!(v2::CloseSessionRequest, Inbox::Close),
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                forward!(v2::ListSessionsRequest, |request, responder| Inbox::List(
                    Box::new(request),
                    responder
                )),
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                forward!(v2::PromptRequest, Inbox::Prompt),
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                forward!(v2::SetSessionConfigOptionRequest, |request, responder| {
                    Inbox::SetConfig(Box::new(request), responder)
                }),
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                forward!(IdleRequest, Inbox::Idle),
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                forward!(ContextRequest, Inbox::Context),
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                forward!(McpRequest, Inbox::Mcp),
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                forward!(McpChangeRequest, Inbox::McpChange),
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                forward!(CheckpointRequest, Inbox::Checkpoint),
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                forward!(RestoreRequest, Inbox::Restore),
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                forward!(TuiRequest, Inbox::Tui),
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                forward!(QueueListRequest, Inbox::QueueList),
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                forward!(QueueRemoveRequest, Inbox::QueueRemove),
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                forward!(QueueDeliverRequest, Inbox::QueueDeliver),
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                {
                    let backend = backend.clone();
                    async move |_request: v2::LogoutAuthRequest,
                                responder: Responder<v2::LogoutAuthResponse>,
                                _cx| {
                        if !backend.info().logout {
                            return responder
                                .respond_with_error(crate::acp::Error::method_not_found());
                        }
                        let logout = backend.logout();
                        tokio::spawn(async move {
                            let _ = match logout.await {
                                Ok(()) => responder.respond(v2::LogoutAuthResponse::new()),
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
                    let backend = backend.clone();
                    async move |request: v2::LoginAuthRequest,
                                responder: Responder<v2::LoginAuthResponse>,
                                _cx| {
                        let method = v1::AuthMethodId::new(request.method_id.0.to_string());
                        let signing_in = match sign_in(&*backend, method, request.meta) {
                            Ok(signing_in) => signing_in,
                            Err(error) => return responder.respond_with_error(error),
                        };
                        tokio::spawn(async move {
                            let _ = match signing_in.await {
                                Ok(()) => responder.respond(v2::LoginAuthResponse::new()),
                                Err(error) => responder.respond_with_error(error),
                            };
                        });
                        Ok(())
                    }
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_notification(
                {
                    let inbox = inbox.clone();
                    async move |notification: v2::CancelSessionNotification, _cx| {
                        deliver(&inbox, Inbox::Cancel(notification))
                    }
                },
                agent_client_protocol::on_receive_notification!(),
            );
        #[cfg(feature = "session-options")]
        let builder = builder.on_receive_request(
            forward!(v2::SessionOptionsRequest, |request, responder| {
                Inbox::Options(Box::new(request), responder)
            }),
            agent_client_protocol::on_receive_request!(),
        );
        #[cfg(feature = "session-title")]
        let builder = builder.on_receive_request(
            forward!(v2::SetSessionTitleRequest, Inbox::SetTitle),
            agent_client_protocol::on_receive_request!(),
        );
        #[cfg(feature = "session-fork")]
        let builder = builder.on_receive_request(
            forward!(v2::ForkSessionRequest, |request, responder| Inbox::Fork(
                Box::new(request),
                responder
            )),
            agent_client_protocol::on_receive_request!(),
        );
        let running = self.running;
        builder
            .connect_with(client, async move |cx| {
                let mut state = State {
                    backend,
                    cx: cx.clone(),
                    inbox,
                    running,
                    elicitation: false,
                    prompt_suggestions: false,
                    checkpoint_moves: false,
                    sessions: HashMap::new(),
                    opening: HashMap::new(),
                    generation: 0,
                    prompts: HashMap::new(),
                    configs: HashMap::new(),
                    contexts: HashMap::new(),
                    mcp: HashMap::new(),
                    removals: HashMap::new(),
                    redeliveries: HashMap::new(),
                    #[cfg(feature = "session-options")]
                    option_queries: HashMap::new(),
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

struct Live {
    permissions: Option<super::permissions::Profile>,
    /// The standing instructions the session was opened with.
    instructions: Option<String>,
    generation: u64,
    restoring: Option<checkpoint::Restoring>,
    configuration_ready: bool,
    #[cfg(feature = "session-options")]
    initial: Option<options::Setup>,
    checking: Option<checkpoint::Checking>,
    prompted: bool,
    retitling: usize,
    ended: bool,
    session: Session,
    commands: mpsc::UnboundedSender<AgentCommand>,
    end: AgentEnd,
    cwd: PathBuf,
    /// What the session said on this connection, replayed to a client that
    /// resumes it from the start while it is open.
    history: Vec<(v1::SessionId, v2::SessionUpdate)>,
    /// Its foreground state as last told, told again on a resume.
    activity: Activity,
    /// The tokens the turn in flight spent, told with its end.
    #[cfg(feature = "turn-usage")]
    turn_usage: Option<v2::Usage>,
    /// The tasks awaiting the client's answer to each open question.
    asks: HashMap<AskId, AbortHandle>,
}

impl Live {
    fn applying_initial(&self) -> bool {
        #[cfg(feature = "session-options")]
        {
            self.initial.is_some()
        }
        #[cfg(not(feature = "session-options"))]
        {
            false
        }
    }
}

struct State<B> {
    backend: Arc<B>,
    cx: ConnectionTo<Client>,
    inbox: mpsc::UnboundedSender<Inbox>,
    /// Given to each agent, so that the connection waits for its end.
    running: Running,
    elicitation: bool,
    /// The client offers the prompts the agent suggests.
    prompt_suggestions: bool,
    /// Whether the client was told that a checkpoint can be restored in
    /// another folder.
    checkpoint_moves: bool,
    sessions: HashMap<v1::SessionId, Live>,
    /// Sessions the backend is still opening, by the id they were asked under.
    opening: HashMap<v1::SessionId, Opening>,
    generation: u64,
    prompts: HashMap<RequestId, Responder<v2::PromptResponse>>,
    configs: HashMap<RequestId, (v1::SessionId, Responder<v2::SetSessionConfigOptionResponse>)>,
    contexts: HashMap<RequestId, (v1::SessionId, Responder<ContextResponse>)>,
    mcp: HashMap<RequestId, (v1::SessionId, McpResponder)>,
    removals: HashMap<RequestId, Responder<QueueRemoveResponse>>,
    redeliveries: HashMap<RequestId, Responder<QueueDeliverResponse>>,
    #[cfg(feature = "session-options")]
    option_queries: HashMap<u64, AbortHandle>,
    next_request: u64,
}

/// Whether a v2 client offers the prompts the agent suggests.
fn prompt_suggestions(capabilities: &v2::ClientCapabilities) -> bool {
    #[cfg(feature = "prompt-suggestions")]
    {
        capabilities
            .session
            .as_ref()
            .is_some_and(|session| session.prompt_suggestions.is_some())
    }
    #[cfg(not(feature = "prompt-suggestions"))]
    {
        let _ = capabilities;
        false
    }
}

fn session_id(id: &v2::SessionId) -> v1::SessionId {
    v1::SessionId::new(id.0.clone())
}

fn v2_session(id: &v1::SessionId) -> v2::SessionId {
    v2::SessionId::new(id.0.clone())
}

fn not_found(id: &v1::SessionId) -> crate::acp::Error {
    v2::Error::session_not_found(v2_session(id)).into()
}

fn already_open(id: &v1::SessionId) -> crate::acp::Error {
    crate::acp::Error::invalid_params().data(format!("session {} is already open", id.0))
}

/// A v2 prompt's content as the v1 blocks translations take. The block
/// shapes acp-adapter takes are the same in both.
fn prompt_v1(prompt: &[v2::ContentBlock]) -> Vec<v1::ContentBlock> {
    prompt
        .iter()
        .filter_map(|block| convert::from_json(serde_json::to_value(block).ok()?))
        .collect()
}

/// The `state_update` for `activity`.
pub fn state_update(activity: &Activity) -> Option<v2::SessionUpdate> {
    convert::from_json(state_value(activity))
}

/// Whether a change from `from` to `to` begins or ends a turn: a wait for
/// the user's answer does neither.
fn turn_bound(from: &Activity, to: &Activity) -> bool {
    matches!(from, Activity::Idle(_)) != matches!(to, Activity::Idle(_))
}

/// The `state_update` where a turn began or ended, as `activity` tells, at
/// `at` milliseconds since the epoch when known. Without `activity`, a turn
/// ended no one said how.
fn bound_update(activity: Option<&Activity>, at: Option<u64>) -> Option<v2::SessionUpdate> {
    let mut value = match activity {
        Some(activity) => state_value(activity),
        None => json!({ "sessionUpdate": "state_update", "state": "idle" }),
    };
    if let Some(at) = at {
        value["_meta"] = json!({ "acpAdapter": { "at": at } });
    }
    convert::from_json(value)
}

/// `update`, a turn's end, with the tokens the turn spent when known.
#[cfg(feature = "turn-usage")]
fn with_usage(update: v2::SessionUpdate, usage: Option<v2::Usage>) -> v2::SessionUpdate {
    let Some(usage) = usage else {
        return update;
    };
    let mut value = serde_json::to_value(&update).unwrap_or_default();
    value["usage"] = serde_json::to_value(usage).unwrap_or_default();
    convert::from_json(value).unwrap_or(update)
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

fn state_value(activity: &Activity) -> Value {
    match activity {
        Activity::Running => json!({ "sessionUpdate": "state_update", "state": "running" }),
        Activity::RequiresAction => {
            json!({ "sessionUpdate": "state_update", "state": "requires_action" })
        }
        Activity::Idle(Ending::Stopped(stop)) => {
            json!({ "sessionUpdate": "state_update", "state": "idle", "stopReason": stop })
        }
        Activity::Idle(Ending::Failed(error)) => json!({
            "sessionUpdate": "state_update", "state": "idle", "stopReason": "error",
            "error": { "code": -32603, "message": "Internal error", "data": error },
        }),
        Activity::Idle(Ending::AuthRequired(error)) => json!({
            "sessionUpdate": "state_update", "state": "idle", "stopReason": "error",
            "error": { "code": -32000, "message": "Authentication required", "data": error },
        }),
    }
}

impl<B: Backend> State<B> {
    /// What the client can be told. v2's subagent sessions and compactions
    /// need no capability, so every v2 client takes them.
    fn view(&self) -> ClientView {
        ClientView {
            subagents: true,
            compaction: true,
            prompt_suggestions: self.prompt_suggestions,
            protocol: Protocol::V2,
        }
    }

    fn refuse_restoring<T: agent_client_protocol::JsonRpcResponse>(
        &self,
        responder: Responder<T>,
    ) -> crate::acp::Result<()> {
        responder.respond_with_error(
            crate::acp::Error::invalid_params().data("the session is restoring its checkpoint"),
        )
    }

    async fn handle(&mut self, message: Inbox) {
        let result = match message {
            Inbox::Initialize(request, responder) => self.initialize(*request, responder),
            Inbox::MovesTold(moves, response, responder) => {
                let (response, meta) = *response;
                self.moves_told(moves, response, meta, responder)
            }
            Inbox::New(request, responder) => self.new_session(*request, responder),
            Inbox::Resume(request, responder) => self.resume(*request, responder),
            #[cfg(feature = "session-fork")]
            Inbox::Fork(request, responder) => self.fork(*request, responder),
            Inbox::Opened(done) => self.opened(*done),
            Inbox::Close(request, responder) => {
                let id = session_id(&request.session_id);
                if let Some(opening) = self.opening.remove(&id) {
                    // Dropping it stops the opening; the agent it may yet
                    // open ends with it.
                    let _ = opening.then.fail(
                        crate::acp::Error::request_cancelled()
                            .data("the session was closed while it opened"),
                    );
                }
                if let Some(restoring) = self
                    .sessions
                    .get_mut(&id)
                    .and_then(|live| live.restoring.take())
                {
                    let _ = restoring.cancel();
                }
                #[cfg(feature = "session-options")]
                let _ = self.fail_initial(
                    &id,
                    crate::acp::Error::request_cancelled()
                        .data("the session was closed while applying initial options"),
                );
                self.with_session(&id, Session::close);
                let pending: Vec<_> = self
                    .configs
                    .iter()
                    .filter(|(_, (session, _))| *session == id)
                    .map(|(request, _)| *request)
                    .collect();
                for request in pending {
                    if let Some((_, responder)) = self.configs.remove(&request) {
                        let _ =
                            responder.respond_with_error(crate::acp::Error::request_cancelled());
                    }
                }
                // Dropping the link ends the agent's process. The answer waits
                // for that end, so that a client resuming the session next does
                // not have two agents write its history.
                match self.forget(&id) {
                    Some(end) => {
                        tokio::spawn(async move {
                            end.ended().await;
                            let _ = responder.respond(v2::CloseSessionResponse::new());
                        });
                        Ok(())
                    }
                    None => responder.respond(v2::CloseSessionResponse::new()),
                }
            }
            #[cfg(feature = "session-options")]
            Inbox::Options(request, responder) => self.read_options(*request, responder),
            #[cfg(feature = "session-options")]
            Inbox::InitialNext(id, generation, key) => self.initial_continue(&id, generation, key),
            #[cfg(feature = "session-options")]
            Inbox::InitialExpired(id, generation, key) => {
                self.initial_expired(&id, generation, key)
            }
            #[cfg(feature = "session-options")]
            Inbox::OptionsRead(key, result, responder) => {
                self.option_queries.remove(&key);
                match result {
                    Ok(options) => responder.respond(
                        v2::SessionOptionsResponse::new()
                            .config_options(convert::config_options(&options)),
                    ),
                    Err(error) => responder.respond_with_error(error),
                }
            }
            Inbox::List(request, responder) => self.list(*request, responder),
            Inbox::Prompt(request, responder) => self.prompt(request, responder),
            Inbox::SetConfig(request, responder) => self.set_config_option(*request, responder),
            Inbox::Cancel(notification) => {
                let id = session_id(&notification.session_id);
                if self
                    .sessions
                    .get(&id)
                    .is_none_or(|live| live.restoring.is_none())
                {
                    self.with_session(&id, Session::cancel);
                }
                Ok(())
            }
            Inbox::Idle(request, responder) => match self.sessions.get(&request.session_id) {
                Some(live) => responder.respond(IdleResponse {
                    idle: live.configuration_ready
                        && live.restoring.is_none()
                        && !live.applying_initial()
                        && live.checking.is_none()
                        && live.retitling == 0
                        && !live.ended
                        && live.asks.is_empty()
                        && live.session.is_idle(),
                }),
                None => responder.respond_with_error(not_found(&request.session_id)),
            },
            Inbox::Context(request, responder) => self.read_context(request, responder),
            Inbox::Mcp(request, responder) => self.ask_mcp(
                request.session_id,
                McpAsk::List,
                McpResponder::List(responder),
            ),
            Inbox::McpChange(request, responder) => self.ask_mcp(
                request.session_id,
                McpAsk::Change {
                    server: request.server,
                    change: request.change,
                },
                McpResponder::Change(responder),
            ),
            Inbox::Checkpoint(request, responder) => self.begin_checkpoint(request, responder),
            Inbox::Tui(request, responder) => self.begin_tui(request, responder),
            Inbox::TuiChecked(checked) => self.tui_checked(*checked),
            Inbox::CheckpointChecked(id, generation, scope, result, responder) => {
                self.checkpoint_checked(id, generation, scope, result, responder)
            }
            Inbox::Restore(request, responder) => self.restore(request, responder),
            Inbox::ConfigurationExpired(id, generation, waiting) => {
                self.configuration_expired(id, generation, waiting)
            }
            Inbox::QueueList(request, responder) => match self.sessions.get(&request.session_id) {
                Some(live) => responder.respond(QueueListResponse {
                    prompts: live
                        .session
                        .held()
                        .into_iter()
                        .map(HeldPrompt::from)
                        .collect(),
                }),
                None => responder.respond_with_error(not_found(&request.session_id)),
            },
            Inbox::QueueRemove(request, responder) => {
                if !self.sessions.contains_key(&request.session_id) {
                    responder.respond_with_error(not_found(&request.session_id))
                } else {
                    let id = PromptId(request.prompt_id);
                    let request_id = RequestId(self.next_request);
                    self.next_request += 1;
                    self.removals.insert(request_id, responder);
                    self.with_session(&request.session_id, |session| {
                        session.remove(request_id, &id)
                    });
                    Ok(())
                }
            }
            Inbox::QueueDeliver(request, responder) => {
                if !self.sessions.contains_key(&request.session_id) {
                    responder.respond_with_error(not_found(&request.session_id))
                } else {
                    let id = PromptId(request.prompt_id);
                    let request_id = RequestId(self.next_request);
                    self.next_request += 1;
                    self.redeliveries.insert(request_id, responder);
                    self.with_session(&request.session_id, |session| {
                        session.deliver(request_id, &id, request.delivery)
                    });
                    Ok(())
                }
            }
            Inbox::Agent(session, generation, event) => {
                if self
                    .sessions
                    .get(&session)
                    .is_none_or(|live| live.generation != generation)
                {
                    return;
                }
                if let AgentEvent::ConfigurationReady { ready } = &*event {
                    let _ = self.configuration_ready(&session, *ready);
                    #[cfg(feature = "session-options")]
                    if *ready {
                        let _ = self.initial_next(&session);
                    }
                    return;
                }
                #[cfg(feature = "session-options")]
                if matches!(&*event, AgentEvent::Exited)
                    && self
                        .sessions
                        .get(&session)
                        .is_some_and(Live::applying_initial)
                {
                    let _ = self.fail_initial(
                        &session,
                        crate::acp::Error::internal_error()
                            .data("the agent exited while applying its initial options"),
                    );
                    if !self.sessions.contains_key(&session) {
                        return;
                    }
                }
                if matches!(&*event, AgentEvent::Exited)
                    && let Some(restoring) = self
                        .sessions
                        .get_mut(&session)
                        .and_then(|live| live.restoring.take())
                {
                    let _ = restoring.fail("the agent exited while restoring its checkpoint");
                    self.with_session(&session, Session::close);
                    self.forget(&session);
                    return;
                }
                if let Some(live) = self.sessions.get_mut(&session) {
                    match &*event {
                        AgentEvent::Exited => live.ended = true,
                        AgentEvent::Taken { .. } => live.ended = false,
                        _ => {}
                    }
                }
                self.with_session(&session, |live| live.agent(*event));
                Ok(())
            }
            Inbox::Answered(session, generation, ask, answer) => {
                if self
                    .sessions
                    .get(&session)
                    .is_none_or(|live| live.generation != generation)
                {
                    return;
                }
                if let Some(live) = self.sessions.get_mut(&session) {
                    live.asks.remove(&ask);
                }
                self.with_session(&session, |live| live.answered(ask, answer));
                Ok(())
            }
            #[cfg(feature = "session-title")]
            Inbox::SetTitle(request, responder) => {
                let id = session_id(&request.session_id);
                if self
                    .sessions
                    .get(&id)
                    .is_some_and(|live| live.restoring.is_some())
                {
                    let _ = self.refuse_restoring(responder);
                    return;
                }
                let cwd = self.sessions.get(&id).map(|live| live.cwd.clone());
                match crate::adapter::server::keep_title(
                    self.backend.as_ref(),
                    id.clone(),
                    cwd,
                    &request.title,
                ) {
                    Ok(keeping) => {
                        if let Some(live) = self.sessions.get_mut(&id) {
                            live.retitling += 1;
                        }
                        let generation = self.sessions.get(&id).map(|live| live.generation);
                        let inbox = self.inbox.clone();
                        tokio::spawn(async move {
                            match keeping.await {
                                Ok(title) => {
                                    let _ = responder
                                        .respond(v2::SetSessionTitleResponse::new(title.clone()));
                                    if let Some(generation) = generation {
                                        let _ = inbox.send(Inbox::Retitled(id, generation, title));
                                    }
                                }
                                Err(error) => {
                                    let _ = responder.respond_with_error(error);
                                    if let Some(generation) = generation {
                                        let _ = inbox.send(Inbox::RetitleFailed(id, generation));
                                    }
                                }
                            }
                        });
                        Ok(())
                    }
                    Err(error) => responder.respond_with_error(error),
                }
            }
            #[cfg(feature = "session-title")]
            Inbox::RetitleFailed(session, generation) => {
                if self
                    .sessions
                    .get(&session)
                    .is_none_or(|live| live.generation != generation)
                {
                    return;
                }
                if let Some(live) = self.sessions.get_mut(&session) {
                    live.retitling = live.retitling.saturating_sub(1);
                }
                Ok(())
            }
            #[cfg(feature = "session-title")]
            Inbox::Retitled(session, generation, title) => {
                if self
                    .sessions
                    .get(&session)
                    .is_none_or(|live| live.generation != generation)
                {
                    return;
                }
                if let Some(live) = self.sessions.get_mut(&session) {
                    live.retitling = live.retitling.saturating_sub(1);
                }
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
        request: v2::InitializeRequest,
        responder: Responder<v2::InitializeResponse>,
    ) -> crate::acp::Result<()> {
        let capabilities = &request.capabilities;
        self.elicitation = capabilities
            .elicitation
            .as_ref()
            .is_some_and(|elicitation| elicitation.form.is_some());
        self.prompt_suggestions = prompt_suggestions(capabilities);
        let terminal = capabilities
            .auth
            .as_ref()
            .is_some_and(|auth| auth.terminal.is_some());
        let info = self.backend.info();
        let titles = info.set_title;
        let forks = info.fork_session;
        let mcp = info.mcp_servers;
        let mut implementation = v2::Implementation::new(info.name, info.version);
        if let Some(title) = info.title {
            implementation = implementation.title(title);
        }
        let mut prompt = v2::PromptCapabilities::new();
        if info.image {
            prompt = prompt.image(v2::PromptImageCapabilities::new());
        }
        if info.embedded_context {
            prompt = prompt.embedded_context(v2::PromptEmbeddedContextCapabilities::new());
        }
        let auth_methods = offered_auth_methods(&info.auth_methods, terminal)
            .into_iter()
            .filter_map(|method| match method {
                v1::AuthMethod::Terminal(method) => Some(v2::AuthMethod::Terminal(
                    v2::AuthMethodTerminal::new(method.id.0.to_string(), method.name)
                        .description(method.description)
                        .args(method.args),
                )),
                v1::AuthMethod::Agent(method) => Some(v2::AuthMethod::Agent(
                    v2::AuthMethodAgent::new(method.id.0.to_string(), method.name)
                        .description(method.description)
                        .meta(method.meta),
                )),
                _ => None,
            })
            .collect();
        let mut meta = revision_meta(self.backend.as_ref());
        if self.backend.supports_permissions() {
            meta["acpAdapter"]
                .as_object_mut()
                .expect("revision metadata")
                .insert(super::permissions::KEY.into(), json!(1));
        }
        meta["acpAdapter"]
            .as_object_mut()
            .expect("revision metadata")
            .insert("idle".into(), json!(1));
        meta["acpAdapter"]
            .as_object_mut()
            .expect("revision metadata")
            .insert("turns".into(), json!(1));
        if self.backend.tells_context() {
            meta["acpAdapter"]
                .as_object_mut()
                .expect("revision metadata")
                .insert(CONTEXT_BREAKDOWN.into(), json!(1));
        }
        if self.backend.manages_mcp() {
            meta["acpAdapter"]
                .as_object_mut()
                .expect("revision metadata")
                .insert(MCP.into(), json!(1));
        }
        if self.backend.supports_tui() && self.backend.checkpoint_scope().is_some() {
            meta["acpAdapter"]
                .as_object_mut()
                .expect("revision metadata")
                .insert("tui".into(), json!(1));
        }
        if self.backend.checkpoint_scope().is_some() {
            meta["acpAdapter"]
                .as_object_mut()
                .expect("revision metadata")
                .insert("checkpoint".into(), json!(1));
        }
        let session = session_capabilities(titles, forks, mcp, prompt);
        #[cfg(feature = "session-options")]
        let session = session.options(
            self.backend
                .supports_options()
                .then(v2::SessionOptionsCapabilities::new),
        );
        let response = v2::InitializeResponse::new(request.protocol_version, implementation)
            .capabilities(v2::AgentCapabilities::new().session(session))
            .auth_methods(auth_methods);
        if self.backend.checkpoint_scope().is_none() {
            return responder.respond(response.meta(meta));
        }
        let moves = self.backend.checkpoint_moves();
        let inbox = self.inbox.clone();
        // Telling may take running the agent, which must not hold up the
        // receive loop.
        tokio::spawn(async move {
            let _ = inbox.send(Inbox::MovesTold(
                moves.await,
                Box::new((response, meta)),
                responder,
            ));
        });
        Ok(())
    }

    fn moves_told(
        &mut self,
        moves: bool,
        response: v2::InitializeResponse,
        mut meta: v2::Meta,
        responder: Responder<v2::InitializeResponse>,
    ) -> crate::acp::Result<()> {
        self.checkpoint_moves = moves;
        if moves {
            meta["acpAdapter"]
                .as_object_mut()
                .expect("revision metadata")
                .insert("checkpointMove".into(), json!(1));
        }
        responder.respond(response.meta(meta))
    }

    fn new_session(
        &mut self,
        request: v2::NewSessionRequest,
        responder: Responder<v2::NewSessionResponse>,
    ) -> crate::acp::Result<()> {
        let permissions = match self.launch_permissions(request.meta.as_ref(), &request.cwd.0) {
            Ok(profile) => profile,
            Err(error) => return responder.respond_with_error(error),
        };
        let instructions =
            match super::instructions::accept(request.meta.as_ref(), self.backend.instructions()) {
                Ok(instructions) => instructions,
                Err(error) => return responder.respond_with_error(error),
            };
        #[cfg(feature = "session-options")]
        if let Err(error) = self.validate_initial(&request.config_options) {
            return responder.respond_with_error(error);
        }
        let open = Open {
            session_id: self.backend.new_session_id(),
            cwd: request.cwd.into_inner(),
            mcp_servers: mcp_servers(&request.mcp_servers),
            load: false,
            fork: None,
            replay: false,
            given_up: GivenUp::default(),
            // v2 leaves the client's files and terminals to the agent.
            client: crate::adapter::ClientSide::default(),
            prompt_suggestions: self.prompt_suggestions,
            instructions,
        };
        let then = Then::New(responder);
        #[cfg(feature = "session-options")]
        let then = then.with_initial(request.config_options);
        self.open(open, then, permissions)
    }

    fn resume(
        &mut self,
        request: v2::ResumeSessionRequest,
        responder: Responder<v2::ResumeSessionResponse>,
    ) -> crate::acp::Result<()> {
        let permissions = match self.launch_permissions(request.meta.as_ref(), &request.cwd.0) {
            Ok(profile) => profile,
            Err(error) => return responder.respond_with_error(error),
        };
        let instructions =
            match super::instructions::accept(request.meta.as_ref(), self.backend.instructions()) {
                Ok(instructions) => instructions,
                Err(error) => return responder.respond_with_error(error),
            };
        #[cfg(feature = "session-options")]
        if let Err(error) = self.validate_initial(&request.config_options) {
            return responder.respond_with_error(error);
        }
        let replay = match &request.replay_from {
            None => false,
            Some(v2::ReplayFrom::Start(_)) => true,
            Some(_) => {
                return responder.respond_with_error(
                    crate::acp::Error::invalid_params()
                        .data("only replay from the start is supported"),
                );
            }
        };
        let id = session_id(&request.session_id);
        let then = Then::Resume { responder, replay };
        #[cfg(feature = "session-options")]
        let then = then.with_initial(request.config_options);
        if let Some(live) = self.sessions.get(&id) {
            if permissions
                .as_ref()
                .is_some_and(|profile| live.permissions.as_ref() != Some(profile))
            {
                return then.fail(
                    crate::acp::Error::invalid_params()
                        .data("an open session's launch permission profile cannot be replaced"),
                );
            }
            if instructions
                .as_ref()
                .is_some_and(|given| live.instructions.as_ref() != Some(given))
            {
                return then.fail(
                    crate::acp::Error::invalid_params()
                        .data("an open session's standing instructions cannot be replaced"),
                );
            }
            if live.restoring.is_some() {
                return then.fail(
                    crate::acp::Error::invalid_params()
                        .data("the session is restoring its checkpoint"),
                );
            }
            #[cfg(feature = "session-options")]
            if live.initial.is_some() {
                return then.fail(
                    crate::acp::Error::invalid_params()
                        .data("the session is applying initial options"),
                );
            }
            return self.complete_setup(&id, then, false);
        }
        let open = Open {
            session_id: id,
            cwd: request.cwd.into_inner(),
            mcp_servers: mcp_servers(&request.mcp_servers),
            load: true,
            fork: None,
            replay,
            given_up: GivenUp::default(),
            // v2 leaves the client's files and terminals to the agent.
            client: crate::adapter::ClientSide::default(),
            prompt_suggestions: self.prompt_suggestions,
            instructions,
        };
        self.open(open, then, permissions)
    }

    /// `session/fork`: a new session with a copy of the session's history,
    /// for an agent that forks.
    #[cfg(feature = "session-fork")]
    fn fork(
        &mut self,
        request: v2::ForkSessionRequest,
        responder: Responder<v2::ForkSessionResponse>,
    ) -> crate::acp::Result<()> {
        let permissions = match super::permissions::read(request.meta.as_ref()) {
            Ok(permissions) => permissions,
            Err(error) => return responder.respond_with_error(error),
        };
        if permissions.is_some()
            || self
                .sessions
                .get(&session_id(&request.session_id))
                .is_some_and(|live| live.permissions.is_some())
        {
            return responder.respond_with_error(crate::acp::Error::invalid_params().data("launch permission profiles are not supported when forking; start a new session instead"));
        }
        let instructions =
            match super::instructions::accept(request.meta.as_ref(), self.backend.instructions()) {
                Ok(instructions) => instructions,
                Err(error) => return responder.respond_with_error(error),
            };
        #[cfg(feature = "session-options")]
        if let Err(error) = self.validate_initial(&request.config_options) {
            return responder.respond_with_error(error);
        }
        if !self.backend.info().fork_session {
            return responder.respond_with_error(crate::acp::Error::method_not_found());
        }
        let open = Open {
            session_id: crate::adapter::server::fork_id(),
            cwd: request.cwd.into_inner(),
            mcp_servers: mcp_servers(&request.mcp_servers),
            load: false,
            fork: Some(session_id(&request.session_id)),
            replay: true,
            given_up: GivenUp::default(),
            // v2 leaves the client's files and terminals to the agent.
            client: crate::adapter::ClientSide::default(),
            prompt_suggestions: self.prompt_suggestions,
            instructions,
        };
        let then = Then::Fork(responder);
        #[cfg(feature = "session-options")]
        let then = then.with_initial(request.config_options);
        self.open(open, then, None)
    }

    /// `session/list`: the agent's own sessions when it lists them, with the
    /// sessions open on this connection it does not list yet first; the open
    /// sessions alone otherwise.
    fn list(
        &mut self,
        request: v2::ListSessionsRequest,
        responder: Responder<v2::ListSessionsResponse>,
    ) -> crate::acp::Result<()> {
        let cwd = request.cwd.map(v2::AbsolutePath::into_inner);
        let first_page = request.cursor.is_none();
        let open: Vec<Value> = self
            .sessions
            .iter()
            .filter(|(_, live)| cwd.as_ref().is_none_or(|cwd| *cwd == live.cwd))
            .map(|(id, live)| {
                let mut listed = json!({ "sessionId": id.0, "cwd": live.cwd });
                if let Some(title) = live.session.title() {
                    listed["title"] = json!(title);
                }
                listed
            })
            .collect();
        if !self.backend.info().list_sessions {
            let sessions = open.into_iter().filter_map(convert::from_json).collect();
            return responder.respond(v2::ListSessionsResponse::new(sessions));
        }
        let listing = self
            .backend
            .list_sessions(crate::adapter::server::ListQuery {
                cwd,
                cursor: request.cursor.map(|cursor| cursor.as_ref().to_string()),
            });
        tokio::spawn(async move {
            let page = match listing.await {
                Ok(page) => page,
                Err(error) => {
                    let _ = responder.respond_with_error(error);
                    return;
                }
            };
            let listed: Vec<Value> = page
                .sessions
                .iter()
                .filter_map(|session| serde_json::to_value(session).ok())
                .collect();
            let mut sessions: Vec<Value> = Vec::new();
            if first_page {
                sessions.extend(open.into_iter().filter(|session| {
                    !listed
                        .iter()
                        .any(|listed| listed["sessionId"] == session["sessionId"])
                }));
            }
            sessions.extend(listed);
            let sessions = sessions
                .into_iter()
                .filter_map(convert::from_json)
                .collect();
            let _ = responder.respond(
                v2::ListSessionsResponse::new(sessions)
                    .next_cursor(page.next_cursor.map(v2::SessionListCursor::new)),
            );
        });
        Ok(())
    }

    /// Asks the backend to open a session. Starting an agent can take long,
    /// so it runs off the receive loop and comes back as [`Inbox::Opened`];
    /// the other sessions are served meanwhile.
    fn open(
        &mut self,
        open: Open,
        then: Then,
        permissions: Option<super::permissions::Profile>,
    ) -> crate::acp::Result<()> {
        #[cfg(feature = "session-options")]
        if matches!(&then, Then::Initial { .. }) && !self.backend.supports_options() {
            return then.fail(
                crate::acp::Error::invalid_params()
                    .data("the agent does not accept initial options"),
            );
        }
        let proposed = open.session_id.clone();
        if self.sessions.contains_key(&proposed) || self.opening.contains_key(&proposed) {
            return then.fail(already_open(&proposed));
        }
        self.generation += 1;
        let cwd = open.cwd.clone();
        let instructions = open.instructions.clone();
        let inbox = self.inbox.clone();
        let task = spawn_open_with_permissions(
            &self.backend,
            open,
            permissions.clone(),
            self.generation,
            move |done| {
                let _ = inbox.send(Inbox::Opened(Box::new(done)));
            },
        );
        let opening = Opening {
            generation: self.generation,
            cwd,
            then,
            task,
            permissions,
            instructions,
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
    ) -> crate::acp::Result<()> {
        if self
            .opening
            .get(&proposed)
            .is_none_or(|opening| opening.generation != generation)
        {
            // Its request was closed or given up; the agent it opened ends
            // with it.
            return Ok(());
        }
        let Opening {
            cwd,
            then,
            task,
            permissions,
            instructions,
            ..
        } = self.opening.remove(&proposed).expect("just found");
        task.finished();
        let opened = match opened {
            Ok(opened) => opened,
            Err(error) => return then.fail(error),
        };
        let id = opened.session_id.clone().unwrap_or(proposed);
        if self.sessions.contains_key(&id) {
            return then.fail(already_open(&id));
        }
        let mut session =
            Session::new(id.clone(), self.view()).with_delivering(self.backend.delivering());
        session.offer(opened.config_options);
        session.remember(opened.prompts);
        let AgentLink { commands, events } = opened.link;
        let inbox = self.inbox.clone();
        let forwarded = id.clone();
        let end = AgentEnd(ending::forward(
            events,
            self.running.clone(),
            move |event| {
                inbox
                    .send(Inbox::Agent(forwarded.clone(), generation, Box::new(event)))
                    .is_ok()
            },
        ));
        let mut history = Vec::new();
        for entry in opened.history {
            match entry {
                HistoryEntry::Update { session, update } => {
                    if let Some(update) = convert::update(&update) {
                        retain(&mut history, session, update);
                    }
                }
                HistoryEntry::V2Update { session, update } => {
                    retain(&mut history, session, *update)
                }
                HistoryEntry::TurnBegan { at } => {
                    if let Some(update) = bound_update(Some(&Activity::Running), at) {
                        retain(&mut history, id.clone(), update);
                    }
                }
                HistoryEntry::TurnEnded { ending, at } => {
                    let ended = ending.map(Activity::Idle);
                    if let Some(update) = bound_update(ended.as_ref(), at) {
                        retain(&mut history, id.clone(), update);
                    }
                }
            }
        }
        self.sessions.insert(
            id.clone(),
            Live {
                permissions,
                instructions,
                generation,
                restoring: None,
                configuration_ready: !self.backend.waits_for_configuration(),
                #[cfg(feature = "session-options")]
                initial: None,
                checking: None,
                prompted: false,
                retitling: 0,
                ended: false,
                session,
                commands,
                end,
                cwd,
                history,
                activity: idle(),
                #[cfg(feature = "turn-usage")]
                turn_usage: None,
                asks: HashMap::new(),
            },
        );
        self.complete_setup(&id, then, true)
    }

    fn complete_setup(
        &mut self,
        id: &v1::SessionId,
        then: Then,
        newly_opened: bool,
    ) -> crate::acp::Result<()> {
        #[cfg(feature = "session-options")]
        let then = match then {
            Then::Initial { then, values } => {
                return self.begin_initial(id, *then, values, newly_opened);
            }
            then => then,
        };
        #[cfg(not(feature = "session-options"))]
        let _ = newly_opened;
        self.finish_setup(id, then)
    }

    fn finish_setup(&mut self, id: &v1::SessionId, then: Then) -> crate::acp::Result<()> {
        let Some(live) = self.sessions.get(id) else {
            return then.fail(not_found(id));
        };
        let config_options = convert::config_options(&live.session.config_options());
        let meta = live
            .permissions
            .as_ref()
            .map(super::permissions::Profile::meta);
        let activity = live.activity.clone();
        match then {
            #[cfg(feature = "session-options")]
            Then::Initial { then, .. } => then
                .fail(crate::acp::Error::internal_error().data("initial options were not applied")),
            Then::New(responder) => {
                responder.respond(
                    v2::NewSessionResponse::new(v2_session(id))
                        .config_options(config_options)
                        .meta(meta),
                )?;
                self.tell(id, activity)
            }
            Then::Resume { responder, replay } => {
                if replay {
                    self.replay(id)?;
                }
                self.tell(id, activity)?;
                responder.respond(
                    v2::ResumeSessionResponse::new()
                        .config_options(config_options)
                        .meta(meta),
                )
            }
            #[cfg(feature = "session-fork")]
            Then::Fork(responder) => {
                // The client learns the copy's id from the answer, so its
                // history follows the answer rather than going before it.
                responder.respond(
                    v2::ForkSessionResponse::new(v2_session(id)).config_options(config_options),
                )?;
                self.replay(id)?;
                self.tell(id, activity)
            }
        }
    }

    fn prompt(
        &mut self,
        request: v2::PromptRequest,
        responder: Responder<v2::PromptResponse>,
    ) -> crate::acp::Result<()> {
        let id = session_id(&request.session_id);
        if !self.sessions.contains_key(&id) {
            return responder.respond_with_error(not_found(&id));
        }
        if self.sessions.get(&id).is_some_and(Live::applying_initial) {
            return responder.respond_with_error(
                crate::acp::Error::invalid_params().data("the session is applying initial options"),
            );
        }
        if self
            .sessions
            .get(&id)
            .is_some_and(|live| live.restoring.is_some())
        {
            return self.refuse_restoring(responder);
        }
        self.sessions.get_mut(&id).expect("just found").prompted = true;
        let meta = PromptMeta::read(request.meta.as_ref());
        let delivery = match meta.delivery {
            Ok(delivery) => delivery,
            Err(error) => {
                return responder
                    .respond_with_error(crate::acp::Error::invalid_params().data(error));
            }
        };
        let context = match meta.context {
            Ok(context) => context,
            Err(error) => {
                return responder
                    .respond_with_error(crate::acp::Error::invalid_params().data(error));
            }
        };
        let request_id = RequestId(self.next_request);
        self.next_request += 1;
        self.prompts.insert(request_id, responder);
        let submit = Submit {
            prompt: prompt_v1(&request.prompt),
            key: request.idempotency_key.map(|key| key.as_ref().to_string()),
            delivery,
            context,
        };
        self.with_session(&id, |session| session.prompt(request_id, submit));
        Ok(())
    }

    /// `session/set_config_option`: the option set through the session,
    /// answered with every option as it then stands.
    fn set_config_option(
        &mut self,
        request: v2::SetSessionConfigOptionRequest,
        responder: Responder<v2::SetSessionConfigOptionResponse>,
    ) -> crate::acp::Result<()> {
        let id = session_id(&request.session_id);
        if !self.sessions.contains_key(&id) {
            return responder.respond_with_error(not_found(&id));
        }
        if self.sessions.get(&id).is_some_and(Live::applying_initial) {
            return responder.respond_with_error(
                crate::acp::Error::invalid_params().data("the session is applying initial options"),
            );
        }
        if self
            .sessions
            .get(&id)
            .is_some_and(|live| live.restoring.is_some())
        {
            return self.refuse_restoring(responder);
        }
        let Some(value) = serde_json::to_value(&request.value)
            .ok()
            .and_then(convert::from_json::<v1::SessionConfigOptionValue>)
        else {
            return responder.respond_with_error(
                crate::acp::Error::invalid_params().data("a value acp-adapter does not take"),
            );
        };
        let request_id = RequestId(self.next_request);
        self.next_request += 1;
        self.configs.insert(request_id, (id.clone(), responder));
        let config = v1::SessionConfigId::new(request.config_id.0.to_string());
        self.with_session(&id, |session| {
            session.set_config_option(request_id, config, value)
        });
        Ok(())
    }

    /// `_acp-adapter/session/context`: what fills the context window, as the
    /// agent says now.
    fn read_context(
        &mut self,
        request: ContextRequest,
        responder: Responder<ContextResponse>,
    ) -> crate::acp::Result<()> {
        if !self.backend.tells_context() {
            return responder.respond_with_error(crate::acp::Error::method_not_found());
        }
        let id = request.session_id;
        if !self.sessions.contains_key(&id) {
            return responder.respond_with_error(not_found(&id));
        }
        let request_id = RequestId(self.next_request);
        self.next_request += 1;
        self.contexts.insert(request_id, (id.clone(), responder));
        self.with_session(&id, |session| session.read_context(request_id));
        Ok(())
    }

    /// `_acp-adapter/session/mcp` and its `change`: asked of the agent, which
    /// answers for itself.
    fn ask_mcp(
        &mut self,
        id: v1::SessionId,
        ask: McpAsk,
        responder: McpResponder,
    ) -> crate::acp::Result<()> {
        if !self.backend.manages_mcp() {
            return responder.refuse(crate::acp::Error::method_not_found());
        }
        if !self.sessions.contains_key(&id) {
            return responder.refuse(not_found(&id));
        }
        let request_id = RequestId(self.next_request);
        self.next_request += 1;
        self.mcp.insert(request_id, (id.clone(), responder));
        self.with_session(&id, |session| session.ask_mcp(request_id, ask));
        Ok(())
    }

    /// Lets a session go. A reading its agent has not answered never will be,
    /// so it is given up here, whatever ended the session. Gives the end of its
    /// agent to wait for.
    fn forget(&mut self, id: &v1::SessionId) -> Option<AgentEnd> {
        let live = self.sessions.remove(id);
        for (_, (_, responder)) in self.contexts.extract_if(|_, (session, _)| session == id) {
            let _ = responder.respond_with_error(crate::acp::Error::request_cancelled());
        }
        for (_, (_, responder)) in self.mcp.extract_if(|_, (session, _)| session == id) {
            let _ = responder.refuse(crate::acp::Error::request_cancelled());
        }
        live.map(|live| live.end)
    }

    fn with_session(&mut self, id: &v1::SessionId, step: impl FnOnce(&mut Session) -> Vec<Effect>) {
        let Some(live) = self.sessions.get_mut(id) else {
            return;
        };
        for effect in step(&mut live.session) {
            if let Err(error) = self.carry_out(id, effect) {
                tracing::warn!(%error, "could not carry out an effect");
            }
        }
    }

    fn send(
        &self,
        session: &v1::SessionId,
        mut update: v2::SessionUpdate,
    ) -> crate::acp::Result<()> {
        if let v2::SessionUpdate::StateUpdate(state) = &mut update
            && let Some(work) = self
                .sessions
                .get(session)
                .and_then(|live| live.session.background())
        {
            match state {
                v2::StateUpdate::Running(state) => state.background = Some(work),
                v2::StateUpdate::Idle(state) => state.background = Some(work),
                v2::StateUpdate::RequiresAction(state) => state.background = Some(work),
                v2::StateUpdate::Unknown(state) => state.background = Some(work),
                _ => {}
            }
        }
        self.notify(session, update)
    }

    /// Sends `update` as it is: a `state_update` without the session's
    /// background work.
    fn notify(&self, session: &v1::SessionId, update: v2::SessionUpdate) -> crate::acp::Result<()> {
        self.cx
            .send_notification(v2::UpdateSessionNotification::new(
                v2_session(session),
                update,
            ))
    }

    /// Sends an update of what `id` said, and keeps it for a resume.
    fn said(
        &mut self,
        id: &v1::SessionId,
        session: v1::SessionId,
        update: v2::SessionUpdate,
    ) -> crate::acp::Result<()> {
        if let Some(live) = self.sessions.get_mut(id) {
            retain(&mut live.history, session.clone(), update.clone());
        }
        self.send(&session, update)
    }

    /// Replays what session `id` retains, then says the replay is complete.
    /// Its background work is the session's as it is now, told after.
    fn replay(&self, id: &v1::SessionId) -> crate::acp::Result<()> {
        if let Some(live) = self.sessions.get(id) {
            for (session, update) in &live.history {
                self.notify(session, update.clone())?;
            }
        }
        self.send(
            id,
            v2::SessionUpdate::ReplayComplete(v2::ReplayComplete::new()),
        )
    }

    fn tell(&self, session: &v1::SessionId, activity: Activity) -> crate::acp::Result<()> {
        match state_update(&activity) {
            Some(update) => self.send(session, update),
            None => Ok(()),
        }
    }

    fn carry_out(&mut self, id: &v1::SessionId, effect: Effect) -> crate::acp::Result<()> {
        match effect {
            Effect::Respond { request, outcome } => {
                let Some(responder) = self.prompts.remove(&request) else {
                    return Ok(());
                };
                match outcome {
                    Outcome::Inserted(message) => {
                        responder.respond(v2::PromptResponse::new(v2::MessageId::new(message.0)))
                    }
                    Outcome::Dropped | Outcome::Stopped(_) => {
                        responder.respond_with_error(crate::acp::Error::request_cancelled())
                    }
                    Outcome::Failed(error) => responder
                        .respond_with_error(crate::acp::Error::internal_error().data(error)),
                    Outcome::Invalid(error) => responder
                        .respond_with_error(crate::acp::Error::invalid_params().data(error)),
                    Outcome::AuthRequired(error) => {
                        responder.respond_with_error(crate::acp::Error::auth_required().data(error))
                    }
                }
            }
            Effect::Inserted {
                id: message,
                prompt,
            } => {
                let content: Vec<Value> = prompt
                    .iter()
                    .filter_map(|block| serde_json::to_value(block).ok())
                    .collect();
                match convert::from_json(json!({
                    "sessionUpdate": "user_message", "messageId": message.0, "content": content,
                    "_meta": { "acpAdapter": { "at": now() } },
                })) {
                    Some(update) => self.said(id, id.clone(), update),
                    None => Ok(()),
                }
            }
            Effect::Configured { request, result } => {
                #[cfg(feature = "session-options")]
                if let Some(initial) = self.initial_choice(id, request, &result) {
                    return initial;
                }
                if let Some(restored) = self.restored_choice(id, request, &result) {
                    return restored;
                }
                let Some((_, responder)) = self.configs.remove(&request) else {
                    return Ok(());
                };
                match result {
                    Ok(options) => responder.respond(v2::SetSessionConfigOptionResponse::new(
                        convert::config_options(&options),
                    )),
                    Err(error) => responder
                        .respond_with_error(crate::acp::Error::invalid_params().data(error)),
                }
            }
            Effect::ContextRead { request, result } => {
                let Some((_, responder)) = self.contexts.remove(&request) else {
                    return Ok(());
                };
                match result {
                    Ok(breakdown) => responder.respond(ContextResponse(breakdown)),
                    Err(error) => responder
                        .respond_with_error(crate::acp::Error::internal_error().data(error)),
                }
            }
            Effect::McpAnswered { request, result } => {
                let Some((_, responder)) = self.mcp.remove(&request) else {
                    return Ok(());
                };
                match (responder, result) {
                    (McpResponder::List(responder), Ok(McpAnswer::Servers(servers))) => {
                        responder.respond(McpResponse { servers })
                    }
                    (McpResponder::Change(responder), Ok(McpAnswer::Changed { sign_in_url })) => {
                        responder.respond(McpChangeResponse { sign_in_url })
                    }
                    (responder, Err(error)) => {
                        responder.refuse(crate::acp::Error::internal_error().data(error))
                    }
                    (responder, Ok(_)) => responder.refuse(crate::acp::Error::internal_error()),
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
            Effect::Background => {
                let activity = self
                    .sessions
                    .get(id)
                    .map(|live| live.activity.clone())
                    .unwrap_or_else(idle);
                self.tell(id, activity)
            }
            #[cfg(feature = "turn-usage")]
            Effect::TurnUsage(usage) => {
                if let Some(live) = self.sessions.get_mut(id) {
                    live.turn_usage = Some(usage);
                }
                Ok(())
            }
            Effect::State(activity) => {
                let Some(live) = self.sessions.get_mut(id) else {
                    return self.tell(id, activity);
                };
                let bound = turn_bound(&live.activity, &activity);
                live.activity = activity.clone();
                #[cfg(feature = "turn-usage")]
                let usage = match (&activity, bound) {
                    (Activity::Idle(_), true) => live.turn_usage.take(),
                    (_, true) => live.turn_usage.take().and(None),
                    _ => None,
                };
                let update = bound
                    .then(|| bound_update(Some(&activity), Some(now())))
                    .flatten();
                #[cfg(feature = "turn-usage")]
                let update = update.map(|update| with_usage(update, usage));
                match update {
                    Some(update) => {
                        live.history.push((id.clone(), update.clone()));
                        self.send(id, update)
                    }
                    None => self.tell(id, activity),
                }
            }
            Effect::Update {
                session: _,
                update: v1::SessionUpdate::ConfigOptionUpdate(_),
            } if self.sessions.get(id).is_some_and(Live::applying_initial) => Ok(()),
            Effect::Update { session, update } => match convert::update(&update) {
                Some(update) => self.said(id, session, update),
                None => Ok(()),
            },
            Effect::V2Update { session, update } => self.said(id, session, update),
            Effect::Agent(command) => {
                if let Some(live) = self.sessions.get(id) {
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
                let generation = self
                    .sessions
                    .get(id)
                    .map(|live| live.generation)
                    .unwrap_or(0);
                let asked = ask.clone();
                let task = tokio::spawn(async move {
                    let answer = ask_client(&cx, question, elicitation).await;
                    let _ = inbox.send(Inbox::Answered(session, generation, asked, answer));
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

/// The session capabilities a v2 client is told.
fn session_capabilities(
    titles: bool,
    forks: bool,
    mcp: bool,
    prompt: v2::PromptCapabilities,
) -> v2::SessionCapabilities {
    let capabilities = v2::SessionCapabilities::new()
        .prompt(prompt)
        .mcp(mcp.then(|| v2::McpCapabilities::new().stdio(v2::McpStdioCapabilities::new())));
    #[cfg(feature = "session-title")]
    let capabilities = capabilities.title(titles.then(v2::SessionTitleCapabilities::new));
    #[cfg(not(feature = "session-title"))]
    let _ = titles;
    #[cfg(feature = "session-fork")]
    let capabilities = capabilities.fork(forks.then(v2::SessionForkCapabilities::new));
    #[cfg(not(feature = "session-fork"))]
    let _ = forks;
    capabilities
}

/// Adds `update` to a session's retained history. Text that goes on the
/// message the last entry holds is merged into it, so the history keeps one
/// entry per message, tool call update or plan rather than one per chunk.
/// Prompt suggestions are no part of the history, and stay out of it.
fn retain(
    history: &mut Vec<(v1::SessionId, v2::SessionUpdate)>,
    session: v1::SessionId,
    update: v2::SessionUpdate,
) {
    use v2::SessionUpdate::{AgentMessageChunk, AgentThoughtChunk, UserMessageChunk};
    #[cfg(feature = "prompt-suggestions")]
    if let v2::SessionUpdate::PromptSuggestionsUpdate(_) = update {
        return;
    }
    if let Some((last_session, last)) = history.last_mut()
        && *last_session == session
        && let (AgentMessageChunk(last), AgentMessageChunk(next))
        | (AgentThoughtChunk(last), AgentThoughtChunk(next))
        | (UserMessageChunk(last), UserMessageChunk(next)) = (last, &update)
        && last.message_id == next.message_id
        && last.meta == next.meta
        && let (v2::ContentBlock::Text(text), v2::ContentBlock::Text(more)) =
            (&mut last.content, &next.content)
        && text.annotations == more.annotations
        && text.meta == more.meta
    {
        text.text.push_str(&more.text);
        return;
    }
    // Usage told as a turn goes on stands for the usage before it: a resume
    // replays only the latest of each turn.
    if let v2::SessionUpdate::UsageUpdate(_) = &update
        && let Some(earlier) = history
            .iter()
            .rposition(|(told, earlier)| {
                matches!(earlier, v2::SessionUpdate::StateUpdate(_))
                    || (*told == session && matches!(earlier, v2::SessionUpdate::UsageUpdate(_)))
            })
            .filter(|&at| matches!(history[at].1, v2::SessionUpdate::UsageUpdate(_)))
    {
        history.remove(earlier);
    }
    history.push((session, update));
}

fn idle() -> Activity {
    Activity::Idle(Ending::Stopped(v1::StopReason::EndTurn))
}

/// The client's MCP servers as the backend takes them. The shapes are the
/// same in both versions, except that v2 leaves an empty list out where v1
/// requires it.
fn mcp_servers(servers: &[v2::McpServer]) -> Vec<v1::McpServer> {
    servers
        .iter()
        .filter_map(|server| {
            let mut value = serde_json::to_value(server).ok()?;
            let lists: &[&str] = match value["type"].as_str()? {
                "stdio" => &["args", "env"],
                _ => &["headers"],
            };
            let fields = value.as_object_mut()?;
            for list in lists {
                fields.entry(*list).or_insert_with(|| json!([]));
            }
            convert::from_json(value)
        })
        .collect()
}

/// The v2 permission request for a v1 tool call and options.
pub fn permission_request(
    session: &v1::SessionId,
    tool_call: &v1::ToolCallUpdate,
    options: &[v1::PermissionOption],
) -> Option<v2::RequestPermissionRequest> {
    let call = convert::tool_call(tool_call)?;
    let title = tool_call
        .fields
        .title
        .clone()
        .unwrap_or_else(|| "Allow this tool call?".to_string());
    convert::from_json(json!({
        "sessionId": session.0,
        "title": title,
        "subject": { "type": "tool_call", "toolCall": call },
        "options": options,
    }))
}

/// The option the user picked in a v2 permission response, if any.
fn selected(response: &v2::RequestPermissionResponse) -> Option<String> {
    let value = serde_json::to_value(response).ok()?;
    (value["outcome"]["outcome"] == "selected")
        .then(|| value["outcome"]["optionId"].as_str().map(str::to_string))
        .flatten()
}

async fn ask_client(cx: &ConnectionTo<Client>, question: Question, elicitation: bool) -> Answer {
    match question {
        Question::Form { request, .. } => {
            if !elicitation {
                return Answer::Cancelled;
            }
            let value = serde_json::to_value(request).unwrap_or_default();
            let Some(request) = convert::from_json::<v2::CreateElicitationRequest>(value) else {
                return Answer::Cancelled;
            };
            match cx.send_request(request).block_task().await {
                Ok(response) => serde_json::to_value(response)
                    .ok()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .map(|response| Answer::Form { response })
                    .unwrap_or(Answer::Cancelled),
                Err(_) => Answer::Cancelled,
            }
        }

        Question::Permission {
            session,
            tool_call,
            options,
            ..
        } => {
            let Some(request) = permission_request(&session, &tool_call, &options) else {
                return Answer::Cancelled;
            };
            match cx.send_request(request).block_task().await {
                Ok(response) => match selected(&response) {
                    Some(option) => Answer::Selected { option },
                    None => Answer::Cancelled,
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
            let Some(request) = convert::from_json::<v2::CreateElicitationRequest>(request) else {
                return Answer::Cancelled;
            };
            match cx.send_request(request).block_task().await {
                Ok(response) => {
                    let response = serde_json::to_value(response).unwrap_or_default();
                    crate::adapter::server::choice_answer_value(&response, &questions)
                }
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
            let Some(first) = questions.first() else {
                return Answer::Chosen {
                    answers: Vec::new(),
                };
            };
            let mut options: Vec<v1::PermissionOption> = first
                .options
                .iter()
                .enumerate()
                .map(|(index, option)| {
                    v1::PermissionOption::new(
                        format!("choice-{index}"),
                        option.label.clone(),
                        v1::PermissionOptionKind::AllowOnce,
                    )
                })
                .collect();
            options.push(v1::PermissionOption::new(
                "dismiss",
                "Dismiss",
                v1::PermissionOptionKind::RejectOnce,
            ));
            let Some(request) = permission_request(&session, &tool_call, &options) else {
                return Answer::Cancelled;
            };
            match cx.send_request(request).block_task().await {
                Ok(response) => selected(&response)
                    .and_then(|option| {
                        option
                            .strip_prefix("choice-")
                            .and_then(|index| index.parse::<usize>().ok())
                    })
                    .and_then(|index| first.options.get(index))
                    .map(|option| {
                        let mut answers = vec![vec![option.label.clone()]];
                        answers.resize(questions.len(), Vec::new());
                        Answer::Chosen { answers }
                    })
                    .unwrap_or(Answer::Cancelled),
                Err(_) => Answer::Cancelled,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_s_history_keeps_only_the_latest_usage_of_a_turn() {
        let session = v1::SessionId::new("s");
        let usage = |used: u64| -> v2::SessionUpdate {
            convert::from_json(
                json!({ "sessionUpdate": "usage_update", "used": used, "size": 1000 }),
            )
            .unwrap()
        };
        let bound = |state: &str| -> v2::SessionUpdate {
            convert::from_json(json!({ "sessionUpdate": "state_update", "state": state })).unwrap()
        };
        let mut history = Vec::new();
        for update in [
            bound("running"),
            usage(10),
            usage(20),
            bound("idle"),
            bound("running"),
            usage(30),
            usage(40),
        ] {
            retain(&mut history, session.clone(), update);
        }
        let told: Vec<Value> = history
            .iter()
            .map(|(_, update)| {
                let value = serde_json::to_value(update).unwrap();
                value.get("used").cloned().unwrap_or(value["state"].clone())
            })
            .collect();
        assert_eq!(
            told,
            [
                json!("running"),
                json!(20),
                json!("idle"),
                json!("running"),
                json!(40)
            ]
        );
    }

    #[test]
    fn a_wait_for_the_user_is_not_kept_as_a_turn_boundary() {
        let stopped = Activity::Idle(Ending::Stopped(v1::StopReason::EndTurn));
        let failed = Activity::Idle(Ending::Failed("boom".into()));
        for (from, to, bound) in [
            (&stopped, &Activity::Running, true),
            (&Activity::Running, &stopped, true),
            (&Activity::RequiresAction, &failed, true),
            (&Activity::Running, &Activity::RequiresAction, false),
            (&Activity::RequiresAction, &Activity::Running, false),
            (&stopped, &failed, false),
            (&Activity::Running, &Activity::Running, false),
        ] {
            assert_eq!(turn_bound(from, to), bound, "{from:?} to {to:?}");
        }
    }

    #[test]
    fn a_server_with_its_lists_left_empty_reaches_the_backend() {
        let servers: Vec<v2::McpServer> = serde_json::from_value(json!([
            { "type": "stdio", "name": "bare", "command": "/bin/bare" },
            { "type": "stdio", "name": "full", "command": "/bin/full", "args": ["-v"], "env": [{ "name": "K", "value": "V" }] },
            { "type": "http", "name": "web", "url": "https://example.com/mcp" },
        ]))
        .unwrap();
        let value = serde_json::to_value(mcp_servers(&servers)).unwrap();
        assert_eq!(value[0]["name"], "bare");
        assert_eq!(value[0]["args"], json!([]));
        assert_eq!(value[0]["env"], json!([]));
        assert_eq!(value[1]["name"], "full");
        assert_eq!(value[1]["args"], json!(["-v"]));
        assert_eq!(value[1]["env"][0]["value"], "V");
        assert_eq!(value[2]["name"], "web");
        assert_eq!(value[2]["headers"], json!([]));
    }

    #[test]
    fn each_activity_has_a_v2_state_update() {
        for activity in [
            Activity::Running,
            Activity::RequiresAction,
            Activity::Idle(Ending::Stopped(v1::StopReason::Cancelled)),
            Activity::Idle(Ending::Failed("boom".into())),
            Activity::Idle(Ending::AuthRequired("Not logged in".into())),
        ] {
            assert!(state_update(&activity).is_some(), "{activity:?}");
        }
    }

    #[test]
    fn a_turn_that_needed_a_sign_in_ends_idle_with_auth_required() {
        let update = state_update(&Activity::Idle(Ending::AuthRequired(
            "Not logged in".into(),
        )))
        .unwrap();
        let value = serde_json::to_value(update).unwrap();
        assert_eq!(value["stopReason"], "error");
        assert_eq!(value["error"]["code"], -32000);
    }

    #[test]
    fn a_permission_request_names_its_tool_call_as_the_subject() {
        let request = permission_request(
            &v1::SessionId::new("s"),
            &v1::ToolCallUpdate::new(
                "t1",
                v1::ToolCallUpdateFields::new().title("Run ls".to_string()),
            ),
            &[v1::PermissionOption::new(
                "allow",
                "Allow",
                v1::PermissionOptionKind::AllowOnce,
            )],
        )
        .expect("a v2 request");
        let value = serde_json::to_value(request).unwrap();
        assert_eq!(value["title"], "Run ls");
        assert_eq!(value["subject"]["type"], "tool_call");
        assert_eq!(value["subject"]["toolCall"]["toolCallId"], "t1");
        assert_eq!(value["options"][0]["optionId"], "allow");
    }
}
