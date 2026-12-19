//! The translation for an agent that speaks ACP itself: its JSON-RPC
//! messages in, the adapter's events and the messages to send it out, with
//! no IO.
//!
//! Most of what the agent says passes through as it is. What the adapter
//! fills in is what the shared session needs and the agent's ACP does not
//! carry: the message ids v2 clients need on every chunk, the agent's title
//! as a title the session keeps, the end of a turn as an event. The prompt
//! the agent is given is told by the adapter itself, so the agent's echo of
//! it during a turn is left out.

use std::collections::HashMap;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::acp::v1::schema::{
    AuthMethod, AuthMethodTerminal, ContentChunk, McpServer, MessageId, RequestPermissionRequest,
    SessionConfigOption, SessionId, SessionNotification, SessionUpdate, StopReason,
};
use crate::adapter::{
    AgentCommand, AgentEvent, AgentInfo, Answer, AskId, ChangeId, ClientSide, Question,
};

/// The ACP version spoken to the agent. Every turn's end, message and
/// permission is read the v1 way.
pub const PROTOCOL: u16 = 1;

/// How the adapter names itself to the agent.
pub const CLIENT_NAME: &str = "acp-adapter";

/// What the session opens.
#[derive(Clone, Debug, Default)]
pub struct Start {
    pub cwd: PathBuf,
    pub mcp_servers: Vec<McpServer>,
    /// The session to load, with its history; a new session without one.
    pub load: Option<SessionId>,
    /// The session to fork (`session/fork`): the session opened is the
    /// agent's copy of it, loaded for its history when the agent loads
    /// sessions.
    pub fork: Option<SessionId>,
    /// With `load`, whether the client is given the session's history. An
    /// agent that resumes sessions without replaying them is resumed when
    /// it is not, or when it cannot load them.
    pub replay: bool,
    /// What the client does for the agent on its side.
    pub client: ClientSide,
    /// The `authenticate` parameters of the client's last sign-in, sent
    /// again when the agent refuses to open the session as not signed in.
    pub sign_in: Option<Value>,
}

/// A request of the agent's for the client, to be forwarded.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    /// The agent's id for the request, to answer it under.
    pub id: Value,
    pub method: String,
    pub params: Value,
}

/// The session, once open.
#[derive(Clone, Debug, PartialEq)]
pub struct Opened {
    pub id: SessionId,
    /// What the agent replayed while it loaded the session.
    pub history: Vec<(SessionId, SessionUpdate)>,
    /// The session's configuration options, as the agent opened it with.
    pub config_options: Vec<SessionConfigOption>,
}

/// What one message or command came to.
#[derive(Debug, Default)]
pub struct Step {
    /// Messages to write to the agent, in order.
    pub send: Vec<Value>,
    /// What the agent did.
    pub events: Vec<AgentEvent>,
    /// The agent's requests for the client.
    pub calls: Vec<Call>,
    /// Set once the session is open, or could not be opened.
    pub opened: Option<Result<Opened, crate::acp::Error>>,
}

/// What a request the adapter sent the agent was.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Sent {
    Initialize,
    New,
    Load,
    Resume,
    Fork,
    Authenticate,
    Prompt,
    /// A config option the client asked to change.
    Configure(ChangeId),
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Opening,
    Open,
    /// Closed on the agent, waiting on its answer.
    Closing,
    Ended,
}

/// The kind of message chunk a message id was filled in for.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Said {
    User,
    Agent,
    Thought,
}

/// One session of an agent that speaks ACP. See the module documentation.
#[derive(Debug)]
pub struct Translation {
    start: Start,
    phase: Phase,
    session: Option<SessionId>,
    /// The agent closes sessions (`session/close`).
    closes: bool,
    /// The agent loads sessions (`session/load`).
    loads: bool,
    next_id: u64,
    sent: HashMap<u64, Sent>,
    /// The agent's requests waiting on the user, by the ask they went as.
    asks: HashMap<AskId, (Value, bool)>,
    history: Vec<(SessionId, SessionUpdate)>,
    /// The message chunks without an id go on, and the id they were given.
    message: Option<(Said, MessageId)>,
    /// Prefixes the message ids filled in, so they are unique beyond this
    /// translation.
    ids: String,
    filled: u64,
    /// Whether the client's sign-in was sent again while the session
    /// opened; it is sent once at most.
    signed_in_again: bool,
    /// The request that opens the session, sent again after a sign-in.
    opening: Sent,
}

impl Translation {
    pub fn new(start: Start) -> Self {
        Self::with_ids(start, uuid::Uuid::new_v4().simple().to_string())
    }

    /// A translation whose filled-in message ids start with `prefix`, for
    /// tests that compare them.
    pub fn with_ids(start: Start, prefix: impl Into<String>) -> Self {
        Self {
            start,
            phase: Phase::Opening,
            session: None,
            closes: false,
            loads: false,
            next_id: 0,
            sent: HashMap::new(),
            asks: HashMap::new(),
            history: Vec::new(),
            message: None,
            ids: prefix.into(),
            filled: 0,
            signed_in_again: false,
            opening: Sent::New,
        }
    }

    fn request(&mut self, sent: Sent, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.sent.insert(id, sent);
        json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
    }

    /// Starts the session: `initialize`, telling the agent what the client
    /// does for it.
    pub fn begin(&mut self) -> Step {
        let params = initialize_params(&self.start.client);
        Step {
            send: vec![self.request(Sent::Initialize, "initialize", params)],
            ..Step::default()
        }
    }

    /// A message the agent wrote.
    pub fn message(&mut self, message: &Value) -> Step {
        let mut step = Step::default();
        match (message["method"].as_str(), message.get("id")) {
            (Some(method), Some(id)) => self.agent_request(method, id.clone(), message, &mut step),
            (Some("session/update"), None) => self.notified(&message["params"], &mut step),
            (Some("$/cancel_request"), None) => {
                self.cancelled(&message["params"]["requestId"], &mut step);
            }
            (Some(_), None) => {}
            (None, Some(id)) => self.response(id, message, &mut step),
            (None, None) => {}
        }
        step
    }

    /// The adapter tells the agent `command`.
    pub fn command(&mut self, command: AgentCommand) -> Step {
        let mut step = Step::default();
        let Some(session) = self.session.clone().filter(|_| self.phase == Phase::Open) else {
            // A prompt or a change is answered, or the client would wait on
            // it forever; a cancel or an answer has no turn or question
            // left to reach.
            match command {
                AgentCommand::Prompt { .. } => step.events.push(AgentEvent::TurnFailed {
                    error: self.unreachable().into(),
                }),
                AgentCommand::SetConfigOption { change, .. } => {
                    step.events.push(AgentEvent::ConfigRefused {
                        change,
                        error: "the session is not open".into(),
                    });
                }
                AgentCommand::Interrupt
                | AgentCommand::Answer { .. }
                | AgentCommand::Deliver { .. }
                | AgentCommand::Withdraw { .. }
                | AgentCommand::ReadContext { .. }
                | AgentCommand::Mcp { .. } => {}
            }
            return step;
        };
        match command {
            // ACP has no place for context the agent would not replay as the
            // user's message, so it is left out.
            AgentCommand::Prompt { id, prompt, .. } => {
                self.message = None;
                let params = json!({ "sessionId": session.0, "prompt": prompt });
                step.send
                    .push(self.request(Sent::Prompt, "session/prompt", params));
                step.events.push(AgentEvent::Taken { id });
            }
            AgentCommand::Interrupt => step.send.push(json!({
                "jsonrpc": "2.0", "method": "session/cancel",
                "params": { "sessionId": session.0 },
            })),
            // It honours no delivery during a turn, so it is delivered none,
            // and none to withdraw.
            AgentCommand::Deliver { .. } | AgentCommand::Withdraw { .. } => {}
            // ACP has no request for what fills the context, so it is not
            // asked.
            AgentCommand::ReadContext { .. } => {}
            // Nor for the MCP servers.
            AgentCommand::Mcp { .. } => {}
            AgentCommand::Answer { ask, answer } => {
                if let Some((id, form)) = self.asks.remove(&ask) {
                    if form {
                        let response = match answer {
                            Answer::Form { response } => {
                                serde_json::to_value(response).unwrap_or_default()
                            }
                            _ => json!({ "action": "cancel" }),
                        };
                        step.send.push(result(id, response));
                        return step;
                    }
                    let outcome = match answer {
                        Answer::Selected { option } => {
                            json!({ "outcome": "selected", "optionId": option })
                        }
                        Answer::Chosen { .. } | Answer::Cancelled | Answer::Form { .. } => {
                            json!({ "outcome": "cancelled" })
                        }
                    };
                    step.send.push(result(id, json!({ "outcome": outcome })));
                }
            }
            AgentCommand::SetConfigOption {
                change,
                config,
                value,
            } => {
                let mut params = json!({ "sessionId": session.0, "configId": config.0 });
                if let (Value::Object(params), Ok(Value::Object(value))) =
                    (&mut params, serde_json::to_value(&value))
                {
                    params.extend(value);
                }
                step.send.push(self.request(
                    Sent::Configure(change),
                    "session/set_config_option",
                    params,
                ));
            }
        }
        step
    }

    /// The client answered a request of the agent's that was forwarded to
    /// it.
    pub fn replied(&mut self, id: Value, answer: Result<Value, crate::acp::Error>) -> Step {
        let reply = match answer {
            Ok(value) => result(id, value),
            Err(error) => failure(id, &error),
        };
        Step {
            send: vec![reply],
            ..Step::default()
        }
    }

    /// The session ends: an agent that closes sessions is asked to close it,
    /// and [`Translation::closing`] holds until it answers.
    pub fn close(&mut self) -> Step {
        let mut step = Step::default();
        let Some(session) = self.session.clone().filter(|_| self.phase == Phase::Open) else {
            return step;
        };
        if self.closes {
            self.phase = Phase::Closing;
            step.send.push(self.request(
                Sent::Close,
                "session/close",
                json!({ "sessionId": session.0 }),
            ));
        } else {
            self.phase = Phase::Ended;
        }
        step
    }

    /// Whether the session waits on the agent to answer its close.
    pub fn closing(&self) -> bool {
        self.phase == Phase::Closing
    }

    /// Why a command cannot reach the agent outside an open session.
    fn unreachable(&self) -> &'static str {
        match self.phase {
            Phase::Ended => "the agent has ended",
            Phase::Opening | Phase::Open | Phase::Closing => "the session is not open",
        }
    }

    /// The agent's process ended.
    pub fn exited(&mut self) -> Step {
        let mut step = Step::default();
        let mut changes: Vec<(u64, ChangeId)> = self
            .sent
            .iter()
            .filter_map(|(id, sent)| match sent {
                Sent::Configure(change) => Some((*id, *change)),
                _ => None,
            })
            .collect();
        changes.sort_unstable_by_key(|(id, _)| *id);
        for (_, change) in changes {
            step.events.push(AgentEvent::ConfigRefused {
                change,
                error: "the agent has ended".into(),
            });
        }
        self.sent.clear();
        match self.phase {
            Phase::Opening => {
                step.opened = Some(Err(crate::acp::Error::internal_error()
                    .data("the agent ended before the session opened")));
            }
            Phase::Open => step.events.push(AgentEvent::Exited),
            Phase::Closing | Phase::Ended => {}
        }
        self.phase = Phase::Ended;
        step
    }

    fn agent_request(&mut self, method: &str, id: Value, message: &Value, step: &mut Step) {
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        if method == "elicitation/create" && params["mode"] == "form" {
            match serde_json::from_value::<crate::acp::v1::schema::CreateElicitationRequest>(params)
            {
                Ok(request) => {
                    let session = match request.scope() {
                        crate::acp::v1::schema::ElicitationScope::Session(scope) => {
                            scope.session_id.clone()
                        }
                        _ => self.session.clone().unwrap_or_else(|| SessionId::new("")),
                    };
                    let ask = AskId(id.to_string());
                    self.asks.insert(ask.clone(), (id, true));
                    step.events.push(AgentEvent::Asked {
                        ask,
                        question: Question::Form { session, request },
                    });
                }
                Err(error) => step.send.push(failure(
                    id,
                    &crate::acp::Error::invalid_params().data(error.to_string()),
                )),
            }
        } else if method == "session/request_permission" {
            match serde_json::from_value::<RequestPermissionRequest>(params) {
                Ok(request) => {
                    let ask = AskId(id.to_string());
                    self.asks.insert(ask.clone(), (id, false));
                    step.events.push(AgentEvent::Asked {
                        ask,
                        question: Question::Permission {
                            session: request.session_id,
                            tool_call: request.tool_call,
                            options: request.options,
                            // The agent keeps what "always" allows itself.
                            rule: None,
                        },
                    });
                }
                Err(error) => step.send.push(failure(
                    id,
                    &crate::acp::Error::invalid_params().data(error.to_string()),
                )),
            }
        } else if self.start.client.offers(method) {
            step.calls.push(Call {
                id,
                method: method.to_string(),
                params,
            });
        } else {
            step.send.push(failure(
                id,
                &crate::acp::Error::method_not_found().data(method.to_string()),
            ));
        }
    }

    /// The agent cancelled its request `id`. A permission it asked is
    /// withdrawn, and answered as ACP answers a cancelled one.
    fn cancelled(&mut self, id: &Value, step: &mut Step) {
        let ask = AskId(id.to_string());
        let Some((id, form)) = self.asks.remove(&ask) else {
            return;
        };
        step.events.push(AgentEvent::Withdrawn { ask });
        let response = if form {
            json!({ "action": "cancel" })
        } else {
            json!({ "outcome": { "outcome": "cancelled" } })
        };
        step.send.push(result(id, response));
    }

    fn notified(&mut self, params: &Value, step: &mut Step) {
        let Ok(notification) = serde_json::from_value::<SessionNotification>(params.clone()) else {
            tracing::debug!(target: "acp_adapter::wrap", %params, "an update not read");
            return;
        };
        let session = notification.session_id;
        let loading = self.phase == Phase::Opening;
        if let Some(title) = title(&notification.update) {
            step.events.push(AgentEvent::Titled {
                title,
                by_user: false,
            });
            return;
        }
        if let SessionUpdate::ConfigOptionUpdate(update) = &notification.update
            && !loading
        {
            // The session keeps the options and tells the client.
            step.events.push(AgentEvent::ConfigOptions {
                options: update.config_options.clone(),
                change: None,
            });
            return;
        }
        let update = match notification.update {
            // The adapter tells the prompt it gave the agent itself.
            SessionUpdate::UserMessageChunk(_) if !loading => return,
            SessionUpdate::UserMessageChunk(chunk) => {
                SessionUpdate::UserMessageChunk(self.fill(Said::User, chunk))
            }
            SessionUpdate::AgentMessageChunk(chunk) => {
                SessionUpdate::AgentMessageChunk(self.fill(Said::Agent, chunk))
            }
            SessionUpdate::AgentThoughtChunk(chunk) => {
                SessionUpdate::AgentThoughtChunk(self.fill(Said::Thought, chunk))
            }
            update => {
                self.message = None;
                update
            }
        };
        if loading {
            self.history.push((session, update));
        } else {
            step.events.push(AgentEvent::Update { session, update });
        }
    }

    /// The chunk with a message id: its own, or the one the chunks before it
    /// of the same kind went under.
    fn fill(&mut self, said: Said, chunk: ContentChunk) -> ContentChunk {
        if chunk.message_id.is_some() {
            self.message = None;
            return chunk;
        }
        let id = match &self.message {
            Some((last, id)) if *last == said => id.clone(),
            _ => {
                self.filled += 1;
                let id = MessageId::new(format!("{}-{}", self.ids, self.filled));
                self.message = Some((said, id.clone()));
                id
            }
        };
        chunk.message_id(id)
    }

    fn response(&mut self, id: &Value, message: &Value, step: &mut Step) {
        let Some(sent) = id.as_u64().and_then(|id| self.sent.remove(&id)) else {
            return;
        };
        let error = message
            .get("error")
            .map(|error| serde_json::from_value::<crate::acp::Error>(error.clone()));
        let error = match error {
            Some(Ok(error)) => Some(error),
            Some(Err(_)) => {
                Some(crate::acp::Error::internal_error().data(message["error"].clone()))
            }
            None => None,
        };
        let result = &message["result"];
        match sent {
            Sent::Initialize => {
                if let Some(error) = error {
                    return self.refuse(error, step);
                }
                if result["protocolVersion"] != PROTOCOL {
                    return self.refuse(
                        crate::acp::Error::internal_error().data(format!(
                            "the agent speaks ACP {}; acp-adapter speaks v{PROTOCOL} to it",
                            result["protocolVersion"]
                        )),
                        step,
                    );
                }
                self.closes =
                    result["agentCapabilities"]["sessionCapabilities"]["close"].is_object();
                let capabilities = &result["agentCapabilities"];
                let loads = capabilities["loadSession"] == true;
                self.loads = loads;
                let resumes = capabilities["sessionCapabilities"]["resume"].is_object();
                let forks = capabilities["sessionCapabilities"]["fork"].is_object();
                if self.start.fork.is_some() && !forks {
                    return self.refuse(
                        crate::acp::Error::method_not_found()
                            .data("the agent does not fork sessions"),
                        step,
                    );
                }
                let request = match self.start.load {
                    _ if self.start.fork.is_some() => self.open_request(Sent::Fork),
                    Some(_) if loads && (self.start.replay || !resumes) => {
                        self.open_request(Sent::Load)
                    }
                    Some(_) if resumes => self.open_request(Sent::Resume),
                    Some(_) => {
                        return self.refuse(
                            crate::acp::Error::method_not_found()
                                .data("the agent neither loads nor resumes sessions"),
                            step,
                        );
                    }
                    None => self.open_request(Sent::New),
                };
                step.send.push(request);
            }
            Sent::New | Sent::Load | Sent::Resume | Sent::Fork => {
                if let Some(error) = error {
                    if error.code == crate::acp::Error::auth_required().code
                        && !self.signed_in_again
                        && let Some(sign_in) = self.start.sign_in.clone()
                    {
                        // Signed in on a connection of its own, the agent
                        // may keep part of the sign-in, such as a key the
                        // client gave, only for that connection.
                        self.signed_in_again = true;
                        self.history.clear();
                        step.send
                            .push(self.request(Sent::Authenticate, "authenticate", sign_in));
                        return;
                    }
                    return self.refuse(error, step);
                }
                let id = match sent {
                    Sent::New | Sent::Fork => result["sessionId"].as_str().map(SessionId::new),
                    _ => self.start.load.clone(),
                };
                let Some(id) = id else {
                    return self.refuse(
                        crate::acp::Error::internal_error().data("the agent named no session"),
                        step,
                    );
                };
                if sent == Sent::Fork && self.loads && self.start.replay {
                    // The agent's fork replays nothing: its copy is loaded
                    // for the history the client is given.
                    self.start.fork = None;
                    self.start.load = Some(id);
                    let request = self.open_request(Sent::Load);
                    step.send.push(request);
                    return;
                }
                self.session = Some(id.clone());
                self.phase = Phase::Open;
                self.message = None;
                let mut history = std::mem::take(&mut self.history);
                if matches!(sent, Sent::New | Sent::Fork) {
                    // A new session has no history: what the agent said
                    // while it opened, such as its commands, is told once
                    // the session is open.
                    step.events.extend(
                        history
                            .drain(..)
                            .map(|(session, update)| AgentEvent::Update { session, update }),
                    );
                }
                let config_options = config_options(&result["configOptions"]);
                step.opened = Some(Ok(Opened {
                    id,
                    history,
                    config_options,
                }));
            }
            Sent::Close => self.phase = Phase::Ended,
            Sent::Configure(change) => step.events.push(match error {
                Some(error) => AgentEvent::ConfigRefused {
                    change,
                    error: describe_error(&error),
                },
                None => AgentEvent::ConfigOptions {
                    options: config_options(&result["configOptions"]),
                    change: Some(change),
                },
            }),
            Sent::Authenticate => {
                if let Some(error) = error {
                    return self.refuse(error, step);
                }
                let request = self.open_request(self.opening);
                step.send.push(request);
            }
            Sent::Prompt => {
                self.message = None;
                let event = match error {
                    Some(error) if error.code == crate::acp::Error::auth_required().code => {
                        AgentEvent::SignInRequired {
                            error: describe_error(&error),
                        }
                    }
                    Some(error) => AgentEvent::TurnFailed {
                        error: describe_error(&error),
                    },
                    None => AgentEvent::TurnEnded {
                        stop: serde_json::from_value::<StopReason>(result["stopReason"].clone())
                            .unwrap_or(StopReason::EndTurn),
                    },
                };
                step.events.push(event);
            }
        }
    }

    /// `session/new`, `session/load` or `session/resume` of the session to
    /// load, or `session/fork` of the session to fork, remembered as the
    /// request that opens the session.
    fn open_request(&mut self, sent: Sent) -> Value {
        let mut params = json!({ "cwd": self.start.cwd, "mcpServers": self.start.mcp_servers });
        self.opening = sent;
        if let (Sent::Fork, Some(id)) = (sent, &self.start.fork) {
            params["sessionId"] = json!(id.0);
            return self.request(Sent::Fork, "session/fork", params);
        }
        match (sent, &self.start.load) {
            (Sent::Load, Some(id)) => {
                params["sessionId"] = json!(id.0);
                self.request(Sent::Load, "session/load", params)
            }
            (Sent::Resume, Some(id)) => {
                params["sessionId"] = json!(id.0);
                self.request(Sent::Resume, "session/resume", params)
            }
            _ => {
                self.opening = Sent::New;
                self.request(Sent::New, "session/new", params)
            }
        }
    }

    fn refuse(&mut self, error: crate::acp::Error, step: &mut Step) {
        self.phase = Phase::Ended;
        step.opened = Some(Err(error));
    }
}

/// The config options in `value`, leaving out any not read.
fn config_options(value: &Value) -> Vec<SessionConfigOption> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|option| serde_json::from_value(option.clone()).ok())
        .collect()
}

/// The title a `session_info_update` gives, if it gives one.
fn title(update: &SessionUpdate) -> Option<String> {
    let SessionUpdate::SessionInfoUpdate(info) = update else {
        return None;
    };
    serde_json::to_value(info).ok()?["title"]
        .as_str()
        .map(str::to_string)
}

/// An error as the text a failed turn carries.
fn describe_error(error: &crate::acp::Error) -> String {
    match &error.data {
        Some(Value::String(data)) => format!("{}: {data}", error.message),
        Some(data) => format!("{}: {data}", error.message),
        None => error.message.clone(),
    }
}

fn result(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn failure(id: Value, error: &crate::acp::Error) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": error })
}

/// The `initialize` parameters: the ACP version, and the client's files
/// and terminals as the client offered them.
pub fn initialize_params(client: &ClientSide) -> Value {
    json!({
        "protocolVersion": PROTOCOL,
        "clientCapabilities": {
            "fs": {
                "readTextFile": client.read_text_file,
                "writeTextFile": client.write_text_file,
            },
            "terminal": client.terminal,
            "elicitation": { "form": {} },
        },
        "clientInfo": { "name": CLIENT_NAME, "version": env!("CARGO_PKG_VERSION") },
    })
}

/// What the adapter tells clients about the agent, from the agent's
/// `initialize` result: what it can do, as it advertised it, and the
/// sign-in methods it runs itself. `login` are terminal methods that sign it
/// in besides, [`carried_logins`] among them; the agent's own terminal
/// methods are left out as it gives them, as a client would run them with
/// acp-adapter's program rather than the agent's.
pub fn describe(
    result: &Value,
    login: Vec<AuthMethodTerminal>,
) -> Result<AgentInfo, crate::acp::Error> {
    if result["protocolVersion"] != PROTOCOL {
        return Err(crate::acp::Error::internal_error().data(format!(
            "the agent speaks ACP {}; acp-adapter speaks v{PROTOCOL} to it",
            result["protocolVersion"]
        )));
    }
    let capabilities = &result["agentCapabilities"];
    let agent = &result["agentInfo"];
    let named = agent["title"]
        .as_str()
        .or_else(|| agent["name"].as_str())
        .unwrap_or("ACP agent");
    let own = result["authMethods"]
        .as_array()
        .into_iter()
        .flatten()
        // A terminal method with its type under `_meta` reads as one the
        // agent runs itself; the agent says it is to be run in a terminal.
        .filter(|method| method["_meta"]["type"] != "terminal")
        .filter_map(|method| serde_json::from_value::<AuthMethod>(method.clone()).ok())
        .filter(|method| matches!(method, AuthMethod::Agent(_)));
    Ok(AgentInfo {
        name: CLIENT_NAME.into(),
        title: Some(format!("{named} (acp-adapter)")),
        version: env!("CARGO_PKG_VERSION").into(),
        load_session: capabilities["loadSession"] == true,
        image: capabilities["promptCapabilities"]["image"] == true,
        embedded_context: capabilities["promptCapabilities"]["embeddedContext"] == true,
        auth_methods: own
            .chain(login.into_iter().map(AuthMethod::Terminal))
            .collect(),
        logout: capabilities["auth"]["logout"].is_object(),
        list_sessions: capabilities["sessionCapabilities"]["list"].is_object(),
        set_title: false,
        fork_session: capabilities["sessionCapabilities"]["fork"].is_object(),
        mcp_servers: true,
    })
}

/// The argument that runs the sign-in method it names, in a program that
/// offers an agent's sign-ins as its own: `--login=<id>`.
pub const LOGIN_FLAG: &str = "--login";

/// The terminal sign-in methods the agent advertises in its `initialize`
/// result: in ACP's shape (`type: "terminal"`), or with the type, arguments
/// and environment under `_meta`, as some agents give them. The agent's
/// other methods run inside its ACP connection and are left out.
pub fn terminal_logins(result: &Value) -> Vec<AuthMethodTerminal> {
    let Some(methods) = result["authMethods"].as_array() else {
        return Vec::new();
    };
    methods
        .iter()
        .filter_map(|method| {
            let terms = if method["type"] == "terminal" {
                method
            } else if method["_meta"]["type"] == "terminal" {
                &method["_meta"]
            } else {
                return None;
            };
            let mut login = AuthMethodTerminal::new(
                method["id"].as_str()?.to_string(),
                method["name"].as_str()?.to_string(),
            )
            .description(method["description"].as_str().map(str::to_string));
            if let Ok(args) = serde_json::from_value::<Vec<String>>(terms["args"].clone()) {
                login = login.args(args);
            }
            if let Ok(env) = serde_json::from_value(terms["env"].clone()) {
                login = login.env(env);
            }
            Some(login)
        })
        .collect()
}

/// The agent's terminal sign-ins as methods of the program that runs the
/// adapter: a client appends `prefix` and `--login=<id>` to the command it
/// starts the program with, and the program runs the agent's own method.
pub fn carried_logins(result: &Value, prefix: &[String]) -> Vec<AuthMethodTerminal> {
    terminal_logins(result)
        .into_iter()
        .map(|login| {
            let args = prefix
                .iter()
                .cloned()
                .chain([format!("{LOGIN_FLAG}={}", login.id.0)])
                .collect::<Vec<_>>();
            AuthMethodTerminal::new(login.id, login.name)
                .description(login.description)
                .args(args)
        })
        .collect()
}

#[cfg(test)]
mod tests;
