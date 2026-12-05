//! Codex's app-server protocol, translated: what the app server says becomes
//! [`AgentEvent`]s, and [`AgentCommand`]s become what it is sent. No IO.
//!
//! The app server speaks JSON-RPC over stdio, one message a line, without
//! the `jsonrpc` member. A session is one thread: the translation
//! initializes the server, starts or resumes the thread, and then runs each
//! prompt as a turn (`turn/start`). The prompt is taken once the server
//! answers `turn/start`, or says the turn started, whichever comes first;
//! `turn/completed` ends it.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use crate::acp::v1::schema::{
    ContentBlock, ContentChunk, McpServer, MessageId, SessionId, SessionUpdate, StopReason,
};
use crate::adapter::{AgentCommand, AgentEvent, PromptId};
use serde_json::{Value, json};

/// The name acp-adapter gives itself to the app server.
pub const CLIENT_NAME: &str = "acp-adapter";

/// What a session asks of its thread.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Start {
    pub cwd: PathBuf,
    pub model: Option<String>,
    /// The thread the session goes on with; a new thread starts without one.
    pub thread: Option<String>,
    /// Whether the thread's history is read back, for the session to replay.
    pub replay: bool,
    /// MCP servers the client gave the session, added to Codex's own.
    pub mcp_servers: Vec<McpServer>,
}

/// What one message or command comes to.
#[derive(Debug, Default, PartialEq)]
pub struct Step {
    /// Messages to write to the app server, in order.
    pub send: Vec<Value>,
    /// What the agent did.
    pub events: Vec<AgentEvent>,
    /// Set once the thread is open, or could not be opened.
    pub opened: Option<Result<Thread, Refused>>,
}

/// The session's thread, once open.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Thread {
    /// The thread's id, which is the session's.
    pub id: String,
    /// What the session replays, when [`Start::replay`] asked for it.
    pub history: Vec<(SessionId, SessionUpdate)>,
    /// The ids of the prompts the history holds.
    pub prompts: Vec<PromptId>,
}

/// Why the thread could not be opened.
#[derive(Clone, Debug, PartialEq)]
pub enum Refused {
    /// Codex has no thread by the id asked for.
    NoThread(String),
    /// The app server refused to start; its reason.
    Failed(String),
}

#[derive(Debug)]
enum Call {
    Initialize,
    Thread,
    /// A turn for this prompt.
    Turn(PromptId),
    Interrupt,
}

#[derive(Debug, PartialEq)]
enum Phase {
    Opening,
    Open,
    /// The app server ended.
    Gone,
}

/// One session's translation.
#[derive(Debug)]
pub struct Codex {
    start: Start,
    phase: Phase,
    /// The session, named after its thread once the thread is open.
    session: SessionId,
    thread: Option<String>,
    next: u64,
    calls: HashMap<u64, Call>,
    /// The prompt sent whose turn the server has not said it took.
    sending: Option<PromptId>,
    /// The turn in flight, once its id is known.
    turn: Option<String>,
    /// Whether a prompt's turn runs.
    in_turn: bool,
    /// An interrupt waits for the id of the turn it stops.
    interrupting: bool,
    /// Agent messages whose text came as deltas, so the whole item does not
    /// repeat it.
    streamed: HashSet<String>,
}

/// A JSON-RPC message's id as the number the translation gave it.
fn call_id(message: &Value) -> Option<u64> {
    message["id"].as_u64()
}

/// The reason a JSON-RPC error gives.
fn error_text(error: &Value) -> String {
    error["message"]
        .as_str()
        .filter(|message| !message.is_empty())
        .unwrap_or("the app server refused")
        .to_string()
}

impl Codex {
    pub fn new(start: Start) -> Self {
        Self {
            session: SessionId::new(start.thread.clone().unwrap_or_default()),
            start,
            phase: Phase::Opening,
            thread: None,
            next: 0,
            calls: HashMap::new(),
            sending: None,
            turn: None,
            in_turn: false,
            interrupting: false,
            streamed: HashSet::new(),
        }
    }

    /// The session's id: its thread's, once the thread is open.
    pub fn session(&self) -> &SessionId {
        &self.session
    }

    fn request(&mut self, call: Call, method: &str, params: Value) -> Value {
        self.next += 1;
        self.calls.insert(self.next, call);
        json!({ "id": self.next, "method": method, "params": params })
    }

    /// The first message: `initialize`.
    pub fn begin(&mut self) -> Step {
        let initialize = self.request(
            Call::Initialize,
            "initialize",
            json!({
                "clientInfo": {
                    "name": CLIENT_NAME,
                    "title": "acp-adapter",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "capabilities": { "experimentalApi": false },
            }),
        );
        Step {
            send: vec![initialize],
            ..Step::default()
        }
    }

    /// One message the app server wrote.
    pub fn message(&mut self, message: &Value) -> Step {
        let mut step = Step::default();
        match (message["method"].as_str(), message.get("id")) {
            (Some(method), Some(id)) => self.server_request(method, id.clone(), message, &mut step),
            (Some(method), None) => self.notification(method, &message["params"], &mut step),
            (None, Some(_)) => self.response(message, &mut step),
            (None, None) => {}
        }
        step
    }

    /// What to tell the app server for `command`.
    pub fn command(&mut self, command: AgentCommand) -> Step {
        let mut step = Step::default();
        match command {
            AgentCommand::Prompt { id, prompt } => {
                if self.phase == Phase::Gone {
                    step.events.push(AgentEvent::TurnFailed {
                        error: "Codex's app server has ended".into(),
                    });
                    return step;
                }
                let params = json!({
                    "threadId": self.thread,
                    "input": input(&prompt),
                    "clientUserMessageId": id.0,
                });
                self.sending = Some(id.clone());
                let request = self.request(Call::Turn(id), "turn/start", params);
                step.send.push(request);
            }
            AgentCommand::Interrupt => {
                if self.sending.is_none() && !self.in_turn {
                    return step;
                }
                self.interrupting = true;
                self.interrupt(&mut step);
            }
            AgentCommand::Answer { .. } => {}
        }
        step
    }

    /// The app server's process ended.
    pub fn exited(&mut self) -> Step {
        let mut step = Step::default();
        if self.phase == Phase::Opening {
            step.opened = Some(Err(Refused::Failed(
                "Codex's app server ended before the thread opened".into(),
            )));
        }
        let ended_something = self.in_turn || self.sending.is_some();
        self.phase = Phase::Gone;
        self.calls.clear();
        self.sending = None;
        self.turn = None;
        self.in_turn = false;
        self.interrupting = false;
        if ended_something {
            step.events.push(AgentEvent::Exited);
        }
        step
    }

    /// Sends `turn/interrupt` once the turn's id is known.
    fn interrupt(&mut self, step: &mut Step) {
        if !self.interrupting {
            return;
        }
        let Some(turn) = self.turn.clone() else {
            return;
        };
        self.interrupting = false;
        let params = json!({ "threadId": self.thread, "turnId": turn });
        let request = self.request(Call::Interrupt, "turn/interrupt", params);
        step.send.push(request);
    }

    fn thread_request(&mut self) -> Value {
        let mut params = json!({ "cwd": self.start.cwd });
        if let Some(model) = &self.start.model {
            params["model"] = json!(model);
        }
        let servers = mcp_config(&self.start.mcp_servers);
        if !servers.is_empty() {
            params["config"] = json!({ "mcp_servers": servers });
        }
        match self.start.thread.clone() {
            Some(thread) => {
                params["threadId"] = json!(thread);
                // The history is read in pages, with the times of its items.
                params["excludeTurns"] = json!(true);
                self.request(Call::Thread, "thread/resume", params)
            }
            None => self.request(Call::Thread, "thread/start", params),
        }
    }

    fn response(&mut self, message: &Value, step: &mut Step) {
        let Some(call) = call_id(message).and_then(|id| self.calls.remove(&id)) else {
            return;
        };
        let error = message.get("error").map(error_text);
        let result = &message["result"];
        match call {
            Call::Initialize => match error {
                Some(error) => {
                    step.opened = Some(Err(Refused::Failed(format!(
                        "Codex's app server did not start: {error}"
                    ))));
                }
                None => {
                    step.send.push(json!({ "method": "initialized" }));
                    let request = self.thread_request();
                    step.send.push(request);
                }
            },
            Call::Thread => match (error, result["thread"]["id"].as_str()) {
                (None, Some(id)) => {
                    self.thread = Some(id.to_string());
                    self.session = SessionId::new(id);
                    self.phase = Phase::Open;
                    step.opened = Some(Ok(Thread {
                        id: id.to_string(),
                        ..Thread::default()
                    }));
                }
                (error, _) => {
                    let error = error.unwrap_or_else(|| "the app server named no thread".into());
                    step.opened = Some(Err(match &self.start.thread {
                        Some(thread) => {
                            Refused::NoThread(format!("Codex has no thread {thread}: {error}"))
                        }
                        None => Refused::Failed(format!("Codex did not start a thread: {error}")),
                    }));
                }
            },
            Call::Turn(id) => match error {
                Some(error) => {
                    if self.sending.as_ref() == Some(&id) {
                        self.sending = None;
                        self.interrupting = false;
                        step.events.push(AgentEvent::TurnFailed { error });
                    }
                }
                None => {
                    if let Some(turn) = result["turn"]["id"].as_str() {
                        self.turn = Some(turn.to_string());
                    }
                    self.taken(step);
                    self.interrupt(step);
                }
            },
            Call::Interrupt => {
                if let Some(error) = error {
                    tracing::debug!(%error, "Codex refused an interrupt");
                }
            }
        }
    }

    /// The prompt sent is now part of the conversation.
    fn taken(&mut self, step: &mut Step) {
        if let Some(id) = self.sending.take() {
            self.in_turn = true;
            step.events.push(AgentEvent::Taken { id });
        }
    }

    /// Whether a notification is about the session's own thread.
    fn ours(&self, params: &Value) -> bool {
        self.thread.is_some() && params["threadId"].as_str() == self.thread.as_deref()
    }

    fn notification(&mut self, method: &str, params: &Value, step: &mut Step) {
        if !self.ours(params) {
            return;
        }
        match method {
            "turn/started" => {
                if let Some(turn) = params["turn"]["id"].as_str() {
                    self.turn = Some(turn.to_string());
                }
                self.taken(step);
                self.interrupt(step);
            }
            "turn/completed" => self.turn_completed(&params["turn"], step),
            "item/agentMessage/delta" => {
                let (Some(item), Some(delta)) =
                    (params["itemId"].as_str(), params["delta"].as_str())
                else {
                    return;
                };
                self.streamed.insert(item.to_string());
                if !delta.is_empty() {
                    let update = message_chunk(item, delta);
                    step.events.push(self.update(update));
                }
            }
            "item/completed" => {
                let item = &params["item"];
                if item["type"] == "agentMessage"
                    && let Some(id) = item["id"].as_str()
                    && !self.streamed.remove(id)
                    && let Some(text) = item["text"].as_str().filter(|text| !text.is_empty())
                {
                    let update = message_chunk(id, text);
                    step.events.push(self.update(update));
                }
            }
            _ => {}
        }
    }

    fn update(&self, update: SessionUpdate) -> AgentEvent {
        AgentEvent::Update {
            session: self.session.clone(),
            update,
        }
    }

    fn turn_completed(&mut self, turn: &Value, step: &mut Step) {
        // A turn the session did not start, such as one Codex runs on its
        // own, ends nothing the session waits on.
        if !self.in_turn && self.sending.is_none() {
            return;
        }
        self.taken(step);
        self.turn = None;
        self.in_turn = false;
        self.interrupting = false;
        self.streamed.clear();
        let event = match turn["status"].as_str() {
            Some("interrupted") => AgentEvent::TurnEnded {
                stop: StopReason::Cancelled,
            },
            Some("failed") => AgentEvent::TurnFailed {
                error: turn["error"]["message"]
                    .as_str()
                    .filter(|message| !message.is_empty())
                    .unwrap_or("the turn failed")
                    .to_string(),
            },
            _ => AgentEvent::TurnEnded {
                stop: StopReason::EndTurn,
            },
        };
        step.events.push(event);
    }

    fn server_request(&mut self, method: &str, id: Value, _message: &Value, step: &mut Step) {
        // What acp-adapter does not answer is refused, so the turn goes on.
        step.send.push(json!({
            "id": id,
            "error": { "code": -32601, "message": format!("acp-adapter does not answer {method}") },
        }));
    }
}

/// A chunk of the agent message `item`.
fn message_chunk(item: &str, text: &str) -> SessionUpdate {
    SessionUpdate::AgentMessageChunk(
        ContentChunk::new(text.to_string().into()).message_id(MessageId::new(item)),
    )
}

/// A prompt's content as the app server's user input.
fn input(prompt: &[ContentBlock]) -> Vec<Value> {
    prompt
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => {
                Some(json!({ "type": "text", "text": text.text, "text_elements": [] }))
            }
            _ => None,
        })
        .collect()
}

/// The client's MCP servers as Codex's `mcp_servers` configuration, by name.
/// Codex reaches servers over stdio or streamable HTTP; others are left out.
fn mcp_config(servers: &[McpServer]) -> serde_json::Map<String, Value> {
    let pairs = |list: &Value| -> Value {
        Value::Object(
            list.as_array()
                .into_iter()
                .flatten()
                .filter_map(|pair| {
                    Some((pair["name"].as_str()?.to_string(), pair["value"].clone()))
                })
                .collect(),
        )
    };
    let mut config = serde_json::Map::new();
    for server in servers {
        let Ok(server) = serde_json::to_value(server) else {
            continue;
        };
        let Some(name) = server["name"].as_str() else {
            continue;
        };
        let entry = if let Some(command) = server["command"].as_str() {
            json!({ "command": command, "args": server["args"], "env": pairs(&server["env"]) })
        } else if server["type"] == "http"
            && let Some(url) = server["url"].as_str()
        {
            json!({ "url": url, "http_headers": pairs(&server["headers"]) })
        } else {
            continue;
        };
        config.insert(name.to_string(), entry);
    }
    config
}

#[cfg(test)]
mod tests;
