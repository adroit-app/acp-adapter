//! Pi's RPC mode, translated: what Pi writes becomes [`AgentEvent`]s, and
//! [`AgentCommand`]s become the commands it is sent. No IO.
//!
//! Pi reads one JSON command a line and writes responses, which repeat the
//! command's id, and session events, which have none. The translation opens
//! the session by asking Pi for its state, models, thinking levels and
//! commands, then sends each prompt with `prompt`. The prompt is taken once
//! Pi accepts it; the turn ends when Pi says it settled, after the session's
//! statistics are read for its usage.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::acp::v1::schema::{
    AvailableCommandsUpdate, ContentBlock, ContentChunk, Cost, EmbeddedResourceResource, MessageId,
    Meta, PermissionOption, PermissionOptionKind, SessionConfigOption, SessionConfigOptionCategory,
    SessionConfigOptionValue, SessionConfigSelectOption, SessionId, SessionUpdate, StopReason,
    ToolCall, ToolCallContent, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields, UsageUpdate,
};
use crate::adapter::{
    AgentCommand, AgentEvent, Answer, AskId, ChangeId, ChoiceOption, ChoiceQuestion, PromptId,
    Question,
};
use crate::claude::commands::command;
use crate::links::file_path;
use crate::pi::tools;
use serde_json::{Value, json};

/// The title of the confirmation acp-adapter's permission gate asks Pi's
/// RPC client for; `gate.ts` names it the same.
pub const GATE_TITLE: &str = "acp-adapter permission gate";

/// The config option that picks the model.
pub const MODEL: &str = "model";

/// The config option that picks how hard the model thinks.
pub const THOUGHT_LEVEL: &str = "thought_level";

/// The session's own command that compacts the conversation, which Pi's RPC
/// mode runs as a command rather than a prompt.
const COMPACT: &str = "compact";

/// What one message or command comes to.
#[derive(Debug, Default, PartialEq)]
pub struct Step {
    /// Commands to write to Pi, in order.
    pub send: Vec<Value>,
    /// What the agent did.
    pub events: Vec<AgentEvent>,
    /// Set once the session is open, or could not be opened.
    pub opened: Option<Result<Ready, String>>,
}

/// The session, once Pi has said what it is.
#[derive(Clone, Debug, PartialEq)]
pub struct Ready {
    /// Pi's id for the session.
    pub id: String,
    pub config_options: Vec<SessionConfigOption>,
}

#[derive(Debug)]
enum Call {
    State,
    Models,
    /// The thinking levels the model takes, read after the model changed
    /// for the change named, or as the session opens.
    Levels(Option<ChangeId>),
    Commands,
    Prompt(PromptId),
    Compact,
    /// The statistics read as the turn ends, for its usage.
    Stats(Ending),
    Abort,
    Model(ChangeId),
    Thinking(ChangeId, String),
}

#[derive(Debug)]
enum Ending {
    Stopped(StopReason),
    Failed(String),
}

#[derive(Debug, PartialEq)]
enum Phase {
    Opening,
    Open,
    /// Pi's process ended.
    Gone,
}

/// A model Pi can use.
#[derive(Clone, Debug, PartialEq)]
struct Model {
    provider: String,
    id: String,
    name: String,
}

impl Model {
    fn read(model: &Value) -> Option<Self> {
        let provider = model["provider"].as_str()?.to_string();
        let id = model["id"].as_str()?.to_string();
        let name = model["name"].as_str().unwrap_or(&id).to_string();
        Some(Self { provider, id, name })
    }

    /// The model's value as a config option: `provider/id`, as Pi's own
    /// `--model` names it.
    fn value(&self) -> String {
        format!("{}/{}", self.provider, self.id)
    }
}

#[derive(Debug)]
struct Tool {
    name: String,
    args: Value,
    started: u64,
}

/// A dialog an extension opened, waiting on the user's answer.
#[derive(Debug)]
enum Dialog {
    Confirm(String),
    Select(String),
}

/// One session's translation.
#[derive(Debug)]
pub struct Pi {
    session: SessionId,
    cwd: PathBuf,
    clock: fn() -> u64,
    phase: Phase,
    next: u64,
    calls: HashMap<String, Call>,
    /// The answers the opening still waits on.
    awaiting: usize,
    state: Value,
    models: Vec<Model>,
    model: Option<String>,
    levels: Vec<String>,
    level: Option<String>,
    commands: Vec<Value>,
    /// The prompt sent that Pi has not said it took.
    sending: Option<PromptId>,
    /// The prompt whose turn runs.
    turn: Option<PromptId>,
    /// Assistant messages started in the turn, which name their messages.
    messages: u32,
    /// The stop reason and error of the turn's last assistant message.
    stopped: Option<(String, Option<String>)>,
    /// The tokens the turn spent reasoning.
    reasoning: u64,
    tools: HashMap<String, Tool>,
    dialogs: HashMap<AskId, Dialog>,
}

/// Milliseconds since the epoch, now.
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

fn update(session: SessionId, update: SessionUpdate) -> AgentEvent {
    AgentEvent::Update { session, update }
}

impl Pi {
    /// The translation of session `session` in `cwd`.
    pub fn new(session: SessionId, cwd: PathBuf) -> Self {
        Self::with_clock(session, cwd, now)
    }

    /// A translation that reads the time from `clock`.
    pub fn with_clock(session: SessionId, cwd: PathBuf, clock: fn() -> u64) -> Self {
        Self {
            session,
            cwd,
            clock,
            phase: Phase::Opening,
            next: 0,
            calls: HashMap::new(),
            awaiting: 0,
            state: Value::Null,
            models: Vec::new(),
            model: None,
            levels: Vec::new(),
            level: None,
            commands: Vec::new(),
            sending: None,
            turn: None,
            messages: 0,
            stopped: None,
            reasoning: 0,
            tools: HashMap::new(),
            dialogs: HashMap::new(),
        }
    }

    fn request(&mut self, call: Call, mut command: Value) -> Value {
        self.next += 1;
        let id = self.next.to_string();
        command["id"] = json!(id);
        self.calls.insert(id, call);
        command
    }

    /// The first commands: what Pi says of the session.
    pub fn begin(&mut self) -> Step {
        let mut step = Step::default();
        for (call, kind) in [
            (Call::State, "get_state"),
            (Call::Models, "get_available_models"),
            (Call::Levels(None), "get_available_thinking_levels"),
            (Call::Commands, "get_commands"),
        ] {
            let command = self.request(call, json!({ "type": kind }));
            step.send.push(command);
            self.awaiting += 1;
        }
        step
    }

    /// The config options the session offers, as they now stand: the model,
    /// and the thinking level when the model has a choice of them.
    pub fn config_options(&self) -> Vec<SessionConfigOption> {
        let mut options = Vec::new();
        if let Some(model) = &self.model
            && !self.models.is_empty()
        {
            let choices: Vec<SessionConfigSelectOption> = self
                .models
                .iter()
                .map(|model| {
                    SessionConfigSelectOption::new(model.value(), model.name.clone())
                        .description(model.provider.clone())
                })
                .collect();
            options.push(
                SessionConfigOption::select(MODEL, "Model", model.clone(), choices)
                    .category(SessionConfigOptionCategory::Model),
            );
        }
        if let Some(level) = &self.level
            && self.levels.len() > 1
        {
            let choices: Vec<SessionConfigSelectOption> = self
                .levels
                .iter()
                .map(|level| SessionConfigSelectOption::new(level.clone(), level.clone()))
                .collect();
            options.push(
                SessionConfigOption::select(THOUGHT_LEVEL, "Thinking", level.clone(), choices)
                    .category(SessionConfigOptionCategory::ThoughtLevel),
            );
        }
        options
    }

    /// One record Pi wrote.
    pub fn message(&mut self, message: &Value) -> Step {
        let mut step = Step::default();
        match message["type"].as_str() {
            Some("response") => self.response(message, &mut step),
            Some("extension_ui_request") => self.dialog(message, &mut step),
            Some(kind) => self.event(kind, message, &mut step),
            None => {}
        }
        step
    }

    /// What to tell Pi for `command`.
    pub fn command(&mut self, command: AgentCommand) -> Step {
        let mut step = Step::default();
        match command {
            // Pi takes a prompt as one message, which its session replays as
            // the user's: context has no place in it the user would not see.
            AgentCommand::Prompt { id, prompt, .. } => {
                if self.phase == Phase::Gone {
                    step.events.push(AgentEvent::TurnFailed {
                        error: "Pi has ended".into(),
                    });
                    return step;
                }
                self.sending = Some(id.clone());
                let request = match compact(&prompt) {
                    Some(instructions) => {
                        let mut command = json!({ "type": "compact" });
                        if !instructions.is_empty() {
                            command["customInstructions"] = json!(instructions);
                        }
                        self.request(Call::Compact, command)
                    }
                    None => {
                        let mut command = json!({ "type": "prompt", "message": message(&prompt) });
                        let images = images(&prompt);
                        if !images.is_empty() {
                            command["images"] = json!(images);
                        }
                        self.request(Call::Prompt(id), command)
                    }
                };
                step.send.push(request);
            }
            AgentCommand::Interrupt => {
                if self.sending.is_some() || self.turn.is_some() {
                    let abort = self.request(Call::Abort, json!({ "type": "abort" }));
                    step.send.push(abort);
                }
            }
            // It honours no delivery during a turn, so it is delivered none,
            // and none to withdraw.
            AgentCommand::Deliver { .. } | AgentCommand::Withdraw { .. } => {}
            // It does not tell what fills its context, so it is not asked.
            AgentCommand::ReadContext { .. } => {}
            // Its MCP servers are not managed, so it is not asked for them.
            AgentCommand::Mcp { .. } => {}
            AgentCommand::Answer { ask, answer } => {
                // A dialog of an ended Pi has no one waiting on its answer.
                if let Some(dialog) = self.dialogs.remove(&ask) {
                    step.send.push(reply(&dialog, &answer));
                }
            }
            AgentCommand::SetConfigOption {
                change,
                config,
                value,
            } => {
                let value = match &value {
                    SessionConfigOptionValue::ValueId { value } => value.0.to_string(),
                    _ => String::new(),
                };
                let request = match config.0.as_ref() {
                    MODEL => value.split_once('/').map(|(provider, model)| {
                        self.request(
                            Call::Model(change),
                            json!({ "type": "set_model", "provider": provider, "modelId": model }),
                        )
                    }),
                    THOUGHT_LEVEL => Some(self.request(
                        Call::Thinking(change, value.clone()),
                        json!({ "type": "set_thinking_level", "level": value }),
                    )),
                    _ => None,
                };
                match request {
                    Some(request) => step.send.push(request),
                    None => step.events.push(AgentEvent::ConfigRefused {
                        change,
                        error: format!("Pi has no {} {value}", config.0),
                    }),
                }
            }
        }
        step
    }

    /// Pi's process ended.
    pub fn exited(&mut self) -> Step {
        let mut step = Step::default();
        if self.phase == Phase::Opening {
            step.opened = Some(Err("Pi ended before the session opened".into()));
        }
        let ended_something = self.turn.is_some() || self.sending.is_some();
        let changes: Vec<ChangeId> = self
            .calls
            .values()
            .filter_map(|call| match call {
                Call::Model(change) | Call::Thinking(change, _) | Call::Levels(Some(change)) => {
                    Some(*change)
                }
                _ => None,
            })
            .collect();
        for change in changes {
            step.events.push(AgentEvent::ConfigRefused {
                change,
                error: "Pi has ended".into(),
            });
        }
        let stats = self
            .calls
            .values()
            .any(|call| matches!(call, Call::Stats(_)));
        self.phase = Phase::Gone;
        self.calls.clear();
        self.dialogs.clear();
        self.sending = None;
        self.turn = None;
        if ended_something || stats {
            step.events.push(AgentEvent::Exited);
        }
        step
    }

    fn response(&mut self, message: &Value, step: &mut Step) {
        let Some(call) = message["id"].as_str().and_then(|id| self.calls.remove(id)) else {
            return;
        };
        let error = (message["success"] != true).then(|| {
            message["error"]
                .as_str()
                .filter(|error| !error.is_empty())
                .unwrap_or("Pi refused")
                .to_string()
        });
        let data = &message["data"];
        match call {
            Call::State | Call::Models | Call::Levels(None) | Call::Commands => {
                match (&call, error) {
                    (Call::State, Some(error)) => {
                        step.opened =
                            Some(Err(format!("Pi did not say what the session is: {error}")));
                        self.phase = Phase::Gone;
                        return;
                    }
                    (_, Some(error)) => {
                        tracing::debug!(%error, ?call, "Pi did not answer as the session opened");
                    }
                    (Call::State, None) => self.state = data.clone(),
                    (Call::Models, None) => {
                        self.models = data["models"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Model::read)
                            .collect();
                    }
                    (Call::Levels(_), None) => self.levels = levels(data),
                    (_, None) => {
                        self.commands = data["commands"].as_array().cloned().unwrap_or_default();
                    }
                }
                self.awaiting = self.awaiting.saturating_sub(1);
                if self.awaiting == 0 && self.phase == Phase::Opening {
                    self.ready(step);
                }
            }
            Call::Prompt(id) => match error {
                Some(error) => {
                    if self.sending.as_ref() == Some(&id) {
                        self.sending = None;
                        step.events.push(AgentEvent::TurnFailed { error });
                    }
                }
                None => {
                    self.taken(step);
                    if data["disposition"] == "handled" {
                        // An extension's command or input handler took it;
                        // no run started.
                        self.turn = None;
                        step.events.push(AgentEvent::TurnEnded {
                            stop: StopReason::EndTurn,
                        });
                    }
                }
            },
            Call::Compact => {
                self.taken(step);
                self.turn = None;
                match error {
                    Some(error) => step.events.push(AgentEvent::TurnFailed { error }),
                    None => self.end(Ending::Stopped(StopReason::EndTurn), step),
                }
            }
            Call::Stats(ending) => {
                if error.is_none() {
                    step.events.extend(self.usage(data));
                }
                step.events.push(match ending {
                    Ending::Stopped(stop) => AgentEvent::TurnEnded { stop },
                    Ending::Failed(error) => AgentEvent::TurnFailed { error },
                });
            }
            Call::Abort => {
                if let Some(error) = error {
                    tracing::debug!(%error, "Pi refused an abort");
                }
            }
            Call::Model(change) => match error {
                Some(error) => step
                    .events
                    .push(AgentEvent::ConfigRefused { change, error }),
                None => {
                    if let Some(model) = Model::read(data) {
                        self.model = Some(model.value());
                    }
                    // The levels a model takes are its own.
                    let levels = self.request(
                        Call::Levels(Some(change)),
                        json!({ "type": "get_available_thinking_levels" }),
                    );
                    step.send.push(levels);
                }
            },
            Call::Levels(Some(change)) => {
                if error.is_none() {
                    self.levels = levels(data);
                }
                step.events.push(AgentEvent::ConfigOptions {
                    options: self.config_options(),
                    change: Some(change),
                });
            }
            Call::Thinking(change, level) => match error {
                Some(error) => step
                    .events
                    .push(AgentEvent::ConfigRefused { change, error }),
                None => {
                    self.level = Some(level);
                    step.events.push(AgentEvent::ConfigOptions {
                        options: self.config_options(),
                        change: Some(change),
                    });
                }
            },
        }
    }

    /// Everything the opening asked for is answered.
    fn ready(&mut self, step: &mut Step) {
        let Some(id) = self.state["sessionId"].as_str().map(str::to_string) else {
            step.opened = Some(Err("Pi named no session".into()));
            self.phase = Phase::Gone;
            return;
        };
        self.phase = Phase::Open;
        self.session = SessionId::new(id.as_str());
        self.model = Model::read(&self.state["model"]).map(|model| model.value());
        self.level = self.state["thinkingLevel"].as_str().map(str::to_string);
        if let Some(name) = self.state["sessionName"]
            .as_str()
            .filter(|name| !name.trim().is_empty())
        {
            step.events.push(AgentEvent::Titled {
                title: name.trim().to_string(),
                by_user: true,
            });
        }
        let commands = AvailableCommandsUpdate::new(available(&self.commands));
        step.events.push(update(
            self.session.clone(),
            SessionUpdate::AvailableCommandsUpdate(commands),
        ));
        step.opened = Some(Ok(Ready {
            id,
            config_options: self.config_options(),
        }));
    }

    /// The prompt sent is now part of the conversation.
    fn taken(&mut self, step: &mut Step) {
        if let Some(id) = self.sending.take() {
            self.turn = Some(id.clone());
            self.messages = 0;
            self.stopped = None;
            self.reasoning = 0;
            step.events.push(AgentEvent::Taken { id });
        }
    }

    /// The turn is over: its usage is read before it is said to end.
    fn end(&mut self, ending: Ending, step: &mut Step) {
        let stats = self.request(Call::Stats(ending), json!({ "type": "get_session_stats" }));
        step.send.push(stats);
    }

    fn usage(&self, stats: &Value) -> Option<AgentEvent> {
        let context = &stats["contextUsage"];
        let size = context["contextWindow"].as_u64()?;
        let used = context["tokens"].as_u64()?;
        let mut usage = UsageUpdate::new(used, size);
        if let Some(cost) = stats["cost"].as_f64() {
            usage = usage.cost(Cost::new(cost, "USD"));
        }
        if self.reasoning > 0 {
            let mut meta = Meta::new();
            meta.insert(
                "acpAdapter".into(),
                json!({ "thinkingTokens": self.reasoning }),
            );
            usage = usage.meta(meta);
        }
        Some(update(
            self.session.clone(),
            SessionUpdate::UsageUpdate(usage),
        ))
    }

    /// The id of the assistant message streaming now.
    fn message_id(&self) -> String {
        let turn = self.turn.as_ref().map_or("pi", |id| id.0.as_str());
        format!("{turn}/{}", self.messages)
    }

    fn event(&mut self, kind: &str, message: &Value, step: &mut Step) {
        let session = self.session.clone();
        match kind {
            "agent_start" | "compaction_start" => self.taken(step),
            "agent_settled" => {
                if self.turn.take().is_none() {
                    return;
                }
                let ending = if message["aborted"] == true {
                    Ending::Stopped(StopReason::Cancelled)
                } else {
                    match self.stopped.take() {
                        Some((reason, error)) if reason == "error" => {
                            Ending::Failed(error.unwrap_or_else(|| "the turn failed".into()))
                        }
                        Some((reason, _)) if reason == "length" => {
                            Ending::Stopped(StopReason::MaxTokens)
                        }
                        Some((reason, _)) if reason == "aborted" => {
                            Ending::Stopped(StopReason::Cancelled)
                        }
                        _ => Ending::Stopped(StopReason::EndTurn),
                    }
                };
                self.end(ending, step);
            }
            "message_start" if message["message"]["role"] == "assistant" => {
                self.messages += 1;
            }
            "message_end" if message["message"]["role"] == "assistant" => {
                let ended = &message["message"];
                self.stopped = ended["stopReason"].as_str().map(|reason| {
                    (
                        reason.to_string(),
                        ended["errorMessage"].as_str().map(str::to_string),
                    )
                });
                self.reasoning += ended["usage"]["reasoning"].as_u64().unwrap_or(0);
            }
            "message_update" => {
                let delta = &message["assistantMessageEvent"];
                let Some(text) = delta["delta"].as_str().filter(|text| !text.is_empty()) else {
                    return;
                };
                let id = self.message_id();
                let chunk = |id: String| {
                    ContentChunk::new(ContentBlock::from(text.to_string()))
                        .message_id(MessageId::new(id))
                };
                match delta["type"].as_str() {
                    Some("text_delta") => step
                        .events
                        .push(update(session, SessionUpdate::AgentMessageChunk(chunk(id)))),
                    Some("thinking_delta") => step.events.push(update(
                        session,
                        SessionUpdate::AgentThoughtChunk(chunk(format!("{id}/thinking"))),
                    )),
                    _ => {}
                }
            }
            "tool_execution_start" => {
                let (Some(id), Some(name)) =
                    (message["toolCallId"].as_str(), message["toolName"].as_str())
                else {
                    return;
                };
                if self.tools.contains_key(id) {
                    return;
                }
                let started = (self.clock)();
                let args = message["args"].clone();
                let call = tool_call(
                    id,
                    name,
                    &args,
                    &self.cwd,
                    ToolCallStatus::InProgress,
                    timing(started, None),
                );
                self.tools.insert(
                    id.to_string(),
                    Tool {
                        name: name.to_string(),
                        args,
                        started,
                    },
                );
                step.events
                    .push(update(session, SessionUpdate::ToolCall(call)));
            }
            "tool_execution_update" => {
                let Some(id) = message["toolCallId"].as_str() else {
                    return;
                };
                let Some(tool) = self.tools.get(id) else {
                    return;
                };
                // A command's output so far; other tools' partial results
                // are their own to read.
                if !matches!(tool.name.as_str(), "bash" | "powershell") {
                    return;
                }
                let text = tools::result_text(&message["partialResult"]);
                if text.is_empty() {
                    return;
                }
                let shown = tools::shown_result(&tool.name, &tool.args, &text);
                let fields = ToolCallUpdateFields::new()
                    .content(vec![ToolCallContent::from(ContentBlock::from(shown))]);
                step.events.push(update(
                    session,
                    SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(id.to_string(), fields)),
                ));
            }
            "tool_execution_end" => {
                let Some(id) = message["toolCallId"].as_str() else {
                    return;
                };
                let at = (self.clock)();
                let failed = message["isError"] == true;
                let result = &message["result"];
                let ended = match self.tools.remove(id) {
                    Some(tool) => {
                        let fields = ended(&tool.name, &tool.args, result, failed);
                        SessionUpdate::ToolCallUpdate(
                            ToolCallUpdate::new(id.to_string(), fields)
                                .meta(timing(tool.started, Some(at))),
                        )
                    }
                    None => {
                        // Told only once it ended.
                        let name = message["toolName"].as_str().unwrap_or_default();
                        let args = &message["args"];
                        let mut call = tool_call(
                            id,
                            name,
                            args,
                            &self.cwd,
                            ToolCallStatus::InProgress,
                            timing(at, Some(at)),
                        );
                        let fields = ended(name, args, result, failed);
                        call.update(fields);
                        SessionUpdate::ToolCall(call)
                    }
                };
                step.events.push(update(session, ended));
            }
            "session_info_changed" => {
                if let Some(name) = message["name"]
                    .as_str()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                {
                    step.events.push(AgentEvent::Titled {
                        title: name.to_string(),
                        by_user: true,
                    });
                }
            }
            "thinking_level_changed" => {
                let level = message["level"].as_str().map(str::to_string);
                if level == self.level {
                    return;
                }
                self.level = level;
                // A change the client asked for is told in its answer.
                let changing = self.calls.values().any(|call| {
                    matches!(
                        call,
                        Call::Model(_) | Call::Thinking(..) | Call::Levels(Some(_))
                    )
                });
                if self.phase == Phase::Open && !changing {
                    step.events.push(AgentEvent::ConfigOptions {
                        options: self.config_options(),
                        change: None,
                    });
                }
            }
            "extension_error" => {
                tracing::warn!(
                    extension = message["extensionPath"].as_str().unwrap_or_default(),
                    error = message["error"].as_str().unwrap_or_default(),
                    "a Pi extension failed"
                );
            }
            _ => {}
        }
    }

    /// An extension's UI request: a dialog becomes a question for the user;
    /// what only shows something is not told.
    fn dialog(&mut self, message: &Value, step: &mut Step) {
        let Some(id) = message["id"].as_str() else {
            return;
        };
        let title = message["title"].as_str().unwrap_or_default();
        let ask = AskId(format!("ui-{id}"));
        let question = match message["method"].as_str() {
            Some("confirm") if title == GATE_TITLE => {
                let call: Value = message["message"]
                    .as_str()
                    .and_then(|call| serde_json::from_str(call).ok())
                    .unwrap_or_default();
                let name = call["toolName"].as_str().unwrap_or_default();
                let input = &call["input"];
                let described = tools::describe(name, input, &self.cwd);
                let tool_call = ToolCallUpdate::new(
                    call["toolCallId"].as_str().unwrap_or(&ask.0).to_string(),
                    ToolCallUpdateFields::new()
                        .title(described.title)
                        .kind(described.kind)
                        .locations(described.locations)
                        .content((!described.content.is_empty()).then_some(described.content))
                        .raw_input(input.clone()),
                );
                self.dialogs
                    .insert(ask.clone(), Dialog::Confirm(id.to_string()));
                Question::Permission {
                    session: self.session.clone(),
                    tool_call,
                    options: vec![
                        PermissionOption::new("allow", "Allow", PermissionOptionKind::AllowOnce),
                        PermissionOption::new(
                            "allow-always",
                            "Always allow",
                            PermissionOptionKind::AllowAlways,
                        ),
                        PermissionOption::new("reject", "Reject", PermissionOptionKind::RejectOnce),
                    ],
                    rule: Some(tools::rule(name, input)),
                }
            }
            Some("confirm") => {
                let mut fields = ToolCallUpdateFields::new().title(title.to_string());
                if let Some(text) = message["message"].as_str().filter(|text| !text.is_empty()) {
                    fields = fields.content(vec![ToolCallContent::from(ContentBlock::from(
                        text.to_string(),
                    ))]);
                }
                self.dialogs
                    .insert(ask.clone(), Dialog::Confirm(id.to_string()));
                Question::Permission {
                    session: self.session.clone(),
                    tool_call: ToolCallUpdate::new(ask.0.clone(), fields),
                    options: vec![
                        PermissionOption::new("allow", "Yes", PermissionOptionKind::AllowOnce),
                        PermissionOption::new("reject", "No", PermissionOptionKind::RejectOnce),
                    ],
                    rule: None,
                }
            }
            Some("select") => {
                let options = message["options"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(|label| ChoiceOption {
                        label: label.to_string(),
                        description: None,
                    })
                    .collect();
                self.dialogs
                    .insert(ask.clone(), Dialog::Select(id.to_string()));
                Question::Choice {
                    session: self.session.clone(),
                    tool_call: ToolCallUpdate::new(
                        ask.0.clone(),
                        ToolCallUpdateFields::new().title(title.to_string()),
                    ),
                    questions: vec![ChoiceQuestion {
                        question: title.to_string(),
                        header: None,
                        options,
                        multiple: false,
                    }],
                }
            }
            Some("input" | "editor") => {
                self.dialogs
                    .insert(ask.clone(), Dialog::Select(id.to_string()));
                Question::Choice {
                    session: self.session.clone(),
                    tool_call: ToolCallUpdate::new(
                        ask.0.clone(),
                        ToolCallUpdateFields::new().title(title.to_string()),
                    ),
                    questions: vec![ChoiceQuestion {
                        question: title.to_string(),
                        header: None,
                        options: Vec::new(),
                        multiple: false,
                    }],
                }
            }
            _ => return,
        };
        step.events.push(AgentEvent::Asked { ask, question });
    }
}

/// The thinking levels Pi listed.
fn levels(data: &Value) -> Vec<String> {
    data["levels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

/// The session's commands: Pi's own — its extensions' commands, prompt
/// templates and skills, which a prompt runs by name — and compaction.
fn available(commands: &[Value]) -> Vec<crate::acp::v1::schema::AvailableCommand> {
    let mut available = vec![command(
        COMPACT,
        "Compact the conversation to free context",
        Some("what the summary should keep"),
    )];
    available.extend(commands.iter().filter_map(|entry| {
        let name = entry["name"].as_str()?;
        Some(command(
            name,
            entry["description"].as_str().unwrap_or_default(),
            None,
        ))
    }));
    available
}

/// The instructions a `/compact` prompt gives, if the prompt is one.
fn compact(prompt: &[ContentBlock]) -> Option<String> {
    let [ContentBlock::Text(text)] = prompt else {
        return None;
    };
    let rest = text.text.trim().strip_prefix('/')?.strip_prefix(COMPACT)?;
    if !(rest.is_empty() || rest.starts_with(char::is_whitespace)) {
        return None;
    }
    Some(rest.trim().to_string())
}

/// A prompt's text as Pi's prompt message. A linked file is named by its
/// path, which Pi reads itself; an embedded file is given with its path.
pub(crate) fn message(prompt: &[ContentBlock]) -> String {
    prompt
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(text.text.clone()),
            ContentBlock::ResourceLink(link) => Some(match file_path(&link.uri) {
                Some(path) => path,
                None => format!("[{}]({})", link.name, link.uri),
            }),
            ContentBlock::Resource(resource) => match &resource.resource {
                EmbeddedResourceResource::TextResourceContents(contents) => Some(format!(
                    "<context ref=\"{}\">\n{}\n</context>",
                    file_path(&contents.uri).unwrap_or_else(|| contents.uri.clone()),
                    contents.text
                )),
                _ => None,
            },
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A prompt's images as Pi's image content.
fn images(prompt: &[ContentBlock]) -> Vec<Value> {
    prompt
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Image(image) if !image.data.is_empty() => {
                Some(json!({ "type": "image", "data": image.data, "mimeType": image.mime_type }))
            }
            _ => None,
        })
        .collect()
}

/// The answer to an extension's dialog.
fn reply(dialog: &Dialog, answer: &Answer) -> Value {
    match (dialog, answer) {
        (Dialog::Confirm(id), Answer::Selected { option }) => json!({
            "type": "extension_ui_response", "id": id, "confirmed": option.starts_with("allow"),
        }),
        (Dialog::Select(id), Answer::Chosen { answers }) => {
            match answers.first().and_then(|chosen| chosen.first()) {
                Some(label) => json!({ "type": "extension_ui_response", "id": id, "value": label }),
                None => json!({ "type": "extension_ui_response", "id": id, "cancelled": true }),
            }
        }
        (Dialog::Confirm(id) | Dialog::Select(id), _) => {
            json!({ "type": "extension_ui_response", "id": id, "cancelled": true })
        }
    }
}

/// `_meta` saying when a tool call started and, once it has, ended.
pub(crate) fn timing(started: u64, ended: Option<u64>) -> Meta {
    let mut times = json!({ "startedAt": started });
    if let Some(ended) = ended {
        times["endedAt"] = json!(ended);
    }
    let mut meta = Meta::new();
    meta.insert("acpAdapter".into(), times);
    meta
}

/// A call of Pi's tool `name` as a new tool call.
pub(crate) fn tool_call(
    id: &str,
    name: &str,
    args: &Value,
    cwd: &std::path::Path,
    status: ToolCallStatus,
    meta: Meta,
) -> ToolCall {
    let described = tools::describe(name, args, cwd);
    ToolCall::new(id.to_string(), described.title)
        .name(name.to_string())
        .kind(described.kind)
        .status(status)
        .locations(described.locations)
        .content(described.content)
        .raw_input(args.clone())
        .meta(meta)
}

/// How a call of `name` ended with `result`. A change to a file keeps its
/// diff unless it failed; other tools show their result.
pub(crate) fn ended(
    name: &str,
    args: &Value,
    result: &Value,
    failed: bool,
) -> ToolCallUpdateFields {
    let status = if failed {
        ToolCallStatus::Failed
    } else {
        ToolCallStatus::Completed
    };
    let mut fields = ToolCallUpdateFields::new()
        .status(status)
        .raw_output(result.clone());
    let text = tools::result_text(result);
    let edits = matches!(name, "edit" | "write");
    if (failed || !edits) && !text.is_empty() {
        // A failed command still shows its output; another tool that failed
        // says why in prose.
        let command = matches!(name, "bash" | "powershell");
        let shown = if failed && !command {
            text
        } else {
            tools::shown_result(name, args, &text)
        };
        fields = fields.content(vec![ToolCallContent::from(ContentBlock::from(shown))]);
    }
    fields
}

#[cfg(test)]
mod tests;
