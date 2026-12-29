//! Claude Code's stream-json, translated: what it prints becomes
//! [`AgentEvent`]s, and [`AgentCommand`]s become what it reads. No IO.
//!
//! Claude Code runs as `claude -p --input-format stream-json --output-format
//! stream-json --verbose --include-partial-messages --replay-user-messages`
//! with a permission prompt tool. Each prompt is written as a user message
//! whose `uuid` is the prompt's id; Claude Code says it took the prompt with a
//! `command_lifecycle` message (`started`) or by replaying the user message
//! back, whichever comes first.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;

use crate::acp::v1::schema::{
    AvailableCommand, AvailableCommandInput, AvailableCommandsUpdate, CompactionStatus,
    CompactionUpdate, ContentBlock, ContentChunk, Cost, EmbeddedResourceResource, IdleStateUpdate,
    MessageId, Meta, PermissionOption, PermissionOptionKind, Plan, RunningStateUpdate, SessionId,
    SessionUpdate, StateUpdate, StopReason, SubagentUpdate, ToolCall, ToolCallStatus,
    ToolCallUpdate, ToolCallUpdateFields, UnstructuredCommandInput, UsageUpdate,
};
use crate::acp::v1::schema::{SessionConfigOption, SessionConfigOptionValue};
use crate::adapter::{
    AgentCommand, AgentEvent, Answer, AskId, ChangeId, ChoiceOption, ChoiceQuestion, Delivery,
    PromptId, Question, ReadId,
};
use serde_json::{Value, json};

use crate::claude::doing::Block;
use crate::claude::options::{self, Options};
use crate::claude::{auth, tools, usage};
use crate::links::file_path;
use crate::mcp::{McpAsk, McpChange};
use crate::usage::AccountUsage;

/// What the translation tells the process to do.
#[derive(Clone, Debug, PartialEq)]
pub enum ToClaude {
    /// Write this message to Claude Code's stdin, starting Claude Code first
    /// if it is not running.
    Write(Value),
    /// Write this message, which stops the turn in flight, to a Claude Code
    /// that runs; one that does not has nothing to stop.
    Interrupt(Value),
    /// Answer the permission prompt tool's call `ask` with `reply`, the
    /// tool's result.
    Reply { ask: AskId, reply: Value },
    /// Tell the session whether Claude Code gave back this prompt, without
    /// asking it: one not written, or already taken in, is kept; one a
    /// Claude Code that ended had not taken in is given back.
    Recalled { id: PromptId, recalled: bool },
    /// Tell the session this, without asking Claude Code.
    Told(Box<AgentEvent>),
}

/// A call of the permission prompt tool, as the tool received it.
#[derive(Clone, Debug, PartialEq)]
pub struct PermissionCall {
    pub tool_name: String,
    pub input: Value,
    pub tool_use_id: Option<String>,
}

impl PermissionCall {
    /// Reads the tool's arguments.
    pub fn from_arguments(arguments: &Value) -> Self {
        Self {
            tool_name: arguments["tool_name"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            input: arguments["input"].clone(),
            tool_use_id: arguments["tool_use_id"].as_str().map(str::to_string),
        }
    }
}

#[derive(Debug)]
struct Tool {
    name: String,
    session: SessionId,
    /// When the tool call started, in milliseconds since the epoch.
    started: u64,
    input: Value,
}

/// A subagent running apart from the turn: its result only says it was
/// launched, and its task tells when it ended.
#[derive(Debug)]
struct Detached {
    running: bool,
    /// The task's latest run, when Claude Code named one. A resumed task
    /// keeps its id and opens a run that sorts after the ones before.
    run: Option<String>,
    /// Whether the run's report, its summary and usage, was told.
    reported: bool,
    /// When the run ended, once it has and the time is known.
    ended: Option<u64>,
}

/// One Claude Code session's translation.
#[derive(Debug)]
pub struct Claude {
    #[cfg(feature = "v2")]
    initializing: bool,
    #[cfg(feature = "v2")]
    configured: bool,
    #[cfg(feature = "v2")]
    background: crate::claude::background::Background,
    session: SessionId,
    cwd: PathBuf,
    /// Prompts written that Claude Code has not said it took, with the
    /// message each was written as.
    pending: VecDeque<(PromptId, Value)>,
    /// Prompts written that Claude Code was asked to give back and has not
    /// answered for.
    recalling: HashSet<PromptId>,
    /// Prompts written that a cancel was to stop before Claude Code took them.
    interrupted: HashSet<PromptId>,
    /// A turn Claude Code started itself runs, and has taken in no prompt.
    own_turn: bool,
    tools: HashMap<String, Tool>,
    /// The child session of each subagent, by the tool use that started it.
    subagents: HashMap<String, SessionId>,
    /// The subagents running apart from the turn, by the tool use that
    /// started them.
    detached: HashMap<String, Detached>,
    /// The tool use that started each subagent, by Claude Code's task id.
    subagent_tasks: HashMap<String, String>,
    asks: HashMap<AskId, PermissionCall>,
    /// Messages whose text came as stream events, so the whole message does
    /// not repeat it.
    streamed: HashSet<String>,
    /// v2: the thoughts streaming, by the id of their message.
    #[cfg(feature = "v2")]
    thinking: HashMap<String, Thinking>,
    /// v2: the tool use that started each background shell, by its task id,
    /// which is its terminal's id.
    #[cfg(feature = "v2")]
    shells: HashMap<String, (String, SessionId)>,
    /// v2: the end of an ended shell's output, read for the task
    /// notification that comes next.
    #[cfg(feature = "v2")]
    output: Option<Vec<u8>>,
    /// The block of the session's own that the client was told streams.
    block: Option<Block>,
    /// The thinking tokens the turn's messages counted so far.
    thinking_tokens: u64,
    /// The tokens the context holds after the latest message.
    context_used: u64,
    context_size: Option<u64>,
    /// Whether a prompt was taken and its turn has not ended.
    in_turn: bool,
    /// What Claude Code told its terminal user when the turn could not
    /// start for lack of a sign-in.
    sign_in: Option<String>,
    /// The answers given to questions Claude Code asked, by the tool use
    /// that asked them, until its result comes.
    answers: HashMap<String, Value>,
    /// Commands described before Claude Code ran, by name, to describe the
    /// bare names its `init` lists.
    known: HashMap<String, AvailableCommand>,
    /// The session's model and permission mode.
    options: Options,
    /// Control requests written that Claude Code has not answered, by their
    /// id.
    controls: HashMap<String, Control>,
    /// How many control requests were written.
    controlled: u64,
    /// Control requests that Claude Code's answers call for, to write next.
    outbox: Vec<Value>,
    /// The time, in milliseconds since the epoch, for a message Claude Code
    /// did not stamp.
    clock: fn() -> u64,
    /// Which login the session's Claude Code runs under, as its usage
    /// limits name it.
    account: Option<String>,
    /// Whether Claude Code was asked for the usage limits and has not
    /// answered.
    usage_asked: bool,
    /// Where the latest compaction of the conversation stands.
    compaction: Option<Compaction>,
    /// When the latest compaction started and ended, as far as known.
    compaction_times: (Option<u64>, Option<u64>),
    /// How many compactions were given an id of the adapter's own.
    compactions: u64,
    /// Whether Claude Code is asked to suggest the user's next prompt.
    #[cfg(feature = "prompt-suggestions")]
    prompt_suggestions: bool,
}

/// Where a compaction stands, as far as Claude Code has said.
#[derive(Debug)]
enum Compaction {
    Running(String),
    /// Claude Code said it succeeded; its boundary is still to come.
    Succeeded(String),
    /// Its boundary came; its summary may follow.
    Bounded(String),
}

/// What a control request written to Claude Code asked.
#[derive(Debug)]
enum Control {
    /// The models it offers.
    Initialize,
    /// The settings it applies, its model among them.
    Settings,
    /// Set the model, for the client's change.
    Model { change: ChangeId, value: String },
    /// Set the permission mode, for the client's change.
    Mode { change: ChangeId, value: String },
    /// Set the effort level, for the client's change.
    Effort { change: ChangeId, value: String },
    /// Give back a prompt written that it has not taken in.
    Recall { id: PromptId },
    /// Say what fills the context window.
    Context { read: ReadId },
    /// Say the MCP servers, or change one.
    Mcp { read: ReadId, ask: McpAsk },
}

impl Control {
    /// The client's change the request makes, if it makes one.
    fn change(&self) -> Option<ChangeId> {
        match self {
            Self::Model { change, .. }
            | Self::Mode { change, .. }
            | Self::Effort { change, .. } => Some(*change),
            Self::Initialize
            | Self::Settings
            | Self::Recall { .. }
            | Self::Context { .. }
            | Self::Mcp { .. } => None,
        }
    }
}

/// Milliseconds since the epoch, now.
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

impl Claude {
    pub fn new(session: SessionId, cwd: PathBuf) -> Self {
        Self::with_clock(session, cwd, now)
    }

    /// A translation that reads the time from `clock` when a message has no
    /// timestamp of its own.
    pub fn with_clock(session: SessionId, cwd: PathBuf, clock: fn() -> u64) -> Self {
        Self {
            #[cfg(feature = "v2")]
            initializing: false,
            #[cfg(feature = "v2")]
            configured: false,
            #[cfg(feature = "v2")]
            background: Default::default(),
            session,
            cwd,
            pending: VecDeque::new(),
            recalling: HashSet::new(),
            interrupted: HashSet::new(),
            own_turn: false,
            tools: HashMap::new(),
            subagents: HashMap::new(),
            detached: HashMap::new(),
            subagent_tasks: HashMap::new(),
            asks: HashMap::new(),
            streamed: HashSet::new(),
            #[cfg(feature = "v2")]
            thinking: HashMap::new(),
            #[cfg(feature = "v2")]
            shells: HashMap::new(),
            #[cfg(feature = "v2")]
            output: None,
            block: None,
            thinking_tokens: 0,
            context_used: 0,
            context_size: None,
            in_turn: false,
            sign_in: None,
            answers: HashMap::new(),
            known: HashMap::new(),
            options: Options::default(),
            controls: HashMap::new(),
            controlled: 0,
            outbox: Vec::new(),
            clock,
            account: None,
            usage_asked: false,
            compaction: None,
            compaction_times: (None, None),
            compactions: 0,
            #[cfg(feature = "prompt-suggestions")]
            prompt_suggestions: false,
        }
    }

    /// The model and permission mode Claude Code is first started with;
    /// Claude Code's own default for one that is none.
    pub fn configure(&mut self, model: Option<String>, permission_mode: Option<String>) {
        self.options = Options::new(model, permission_mode);
    }

    /// Whether Claude Code is asked to suggest the user's next prompt after
    /// each turn, for a client that offers such suggestions.
    #[cfg(feature = "prompt-suggestions")]
    pub fn suggest_prompts(&mut self, suggest: bool) {
        self.prompt_suggestions = suggest;
    }

    /// The model Claude Code is to be started with: the one configured, or
    /// the one the client chose since.
    pub fn model(&self) -> Option<String> {
        self.options.model()
    }

    /// The permission mode Claude Code is to be started with: the one
    /// configured, or the one Claude Code was last in.
    pub fn permission_mode(&self) -> Option<String> {
        self.options.mode()
    }

    /// The effort level Claude Code is to be started with: the one the
    /// client chose, if it chose one.
    pub fn effort(&self) -> Option<String> {
        self.options.effort()
    }

    /// The session's config options as they now stand: the model, the
    /// effort level and the permission mode.
    pub fn config_options(&self) -> Vec<SessionConfigOption> {
        self.options.offered()
    }

    /// What Claude Code's answers since the last call ask to write to it.
    pub fn to_write(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.outbox)
    }

    /// Claude Code was started: what to write to it before anything else,
    /// to learn the models it offers and the one it runs.
    pub fn started(&mut self) -> Vec<Value> {
        #[cfg(feature = "v2")]
        {
            self.initializing = true;
            self.configured = false;
        }
        self.outbox.clear();
        vec![
            self.control(Control::Initialize, self.initialize_request()),
            self.settings_request(),
        ]
    }

    fn initialize_request(&self) -> Value {
        // Suggestions are asked for once, here. Claude Code's
        // `set_prompt_suggestions_paused` control is marked internal, so it
        // is not reached for even when a client cannot show one for a while.
        #[cfg(feature = "prompt-suggestions")]
        if self.prompt_suggestions {
            return json!({
                "subtype": "initialize", "perTaskStopAffordance": true, "promptSuggestions": true,
            });
        }
        // Without it an interrupt ends every background subagent too.
        json!({ "subtype": "initialize", "perTaskStopAffordance": true })
    }

    /// Asks Claude Code to stop its turn, whoever started it, and to go on
    /// running. A signal would end the process, and with it the background
    /// work the user left running and the account of what runs.
    ///
    /// What Claude Code queued for itself, such as a finished task it is still
    /// to answer, goes too, or it would start the next turn at once. A prompt
    /// it has not taken would go with it untold, its turn never ending, so
    /// then the queue is left, and the prompt is interrupted once it starts.
    fn interrupt_request(&mut self) -> Value {
        self.controlled += 1;
        let mut request = json!({ "subtype": "interrupt" });
        if self.pending.is_empty() {
            request["cancel_queued"] = json!(true);
        }
        json!({
            "type": "control_request",
            "request_id": format!("acp-adapter-{}", self.controlled),
            "request": request,
        })
    }

    fn settings_request(&mut self) -> Value {
        self.control(Control::Settings, json!({ "subtype": "get_settings" }))
    }

    /// Claude Code's process ended: a change it was asked for and did not
    /// answer is refused, for the client to ask again, and a subagent still
    /// running in the background was cut off with it, as a compaction is.
    pub fn ended(&mut self) -> Vec<AgentEvent> {
        let mut events = self.refuse_asked(
            "Claude Code ended before it made the change",
            "Claude Code ended before it said what fills the context window",
            "Claude Code ended before it answered about its MCP servers",
        );
        self.stop_doing(&mut events);
        let mut running: Vec<String> = self
            .detached
            .iter()
            .filter(|(_, detached)| detached.running)
            .map(|(id, _)| id.clone())
            .collect();
        running.sort();
        for id in running {
            self.end_detached(
                &id,
                None,
                Some(crate::acp::v1::schema::IdleStopReason::Cancelled),
                // Ended with Claude Code or the record of it, at no time
                // either says.
                None,
                &Value::Null,
                &mut events,
            );
        }
        events
    }

    /// Claude Code could not be started for what was written: the prompt
    /// fails and a change is refused, each with `error`.
    pub fn unstarted(&mut self, error: String) -> Vec<AgentEvent> {
        let prompted = !self.pending.is_empty();
        let _ = self.exited();
        let mut events = self.refuse_asked(&error, &error, &error);
        if prompted {
            events.push(AgentEvent::TurnFailed { error });
        }
        events
    }

    /// Takes back the readings Claude Code has not answered, to ask another
    /// process for them. A change to an MCP server is not asked again: it may
    /// have been made.
    pub fn take_unread(&mut self) -> Vec<AgentCommand> {
        let mut reads: Vec<(ReadId, AgentCommand)> = self
            .controls
            .extract_if(|_, control| {
                matches!(
                    control,
                    Control::Context { .. }
                        | Control::Mcp {
                            ask: McpAsk::List,
                            ..
                        }
                )
            })
            .filter_map(|(_, control)| match control {
                Control::Context { read } => Some((read, AgentCommand::ReadContext { read })),
                Control::Mcp { read, ask } => Some((read, AgentCommand::Mcp { read, ask })),
                _ => None,
            })
            .collect();
        reads.sort_by_key(|(read, _)| *read);
        reads.into_iter().map(|(_, command)| command).collect()
    }

    /// Answers what the client asked and Claude Code did not: each change is
    /// refused with `unchanged`, each reading fails with `unread` and each
    /// request about the MCP servers with `unanswered`.
    fn refuse_asked(&mut self, unchanged: &str, unread: &str, unanswered: &str) -> Vec<AgentEvent> {
        let mut changes = Vec::new();
        let mut reads = Vec::new();
        let mut asks = Vec::new();
        for (_, control) in self.controls.drain() {
            changes.extend(control.change());
            match control {
                Control::Context { read } => reads.push(read),
                Control::Mcp { read, .. } => asks.push(read),
                _ => {}
            }
        }
        asks.sort();
        changes.sort();
        reads.sort();
        let changes = changes.into_iter().map(|change| AgentEvent::ConfigRefused {
            change,
            error: unchanged.to_string(),
        });
        let reads = reads.into_iter().map(|read| AgentEvent::ContextRead {
            read,
            result: Err(unread.to_string()),
        });
        let asks = asks.into_iter().map(|read| AgentEvent::McpAnswered {
            read,
            result: Err(unanswered.to_string()),
        });
        changes.chain(reads).chain(asks).collect()
    }

    /// A control request for Claude Code, remembered until it answers.
    fn control(&mut self, control: Control, request: Value) -> Value {
        self.controlled += 1;
        let id = format!("acp-adapter-{}", self.controlled);
        self.controls.insert(id.clone(), control);
        json!({ "type": "control_request", "request_id": id, "request": request })
    }

    /// Tells the options when they differ from `before`.
    fn retell(&self, before: Vec<SessionConfigOption>, events: &mut Vec<AgentEvent>) {
        let options = self.options.offered();
        if options != before {
            events.push(AgentEvent::ConfigOptions {
                options,
                change: None,
            });
        }
    }

    /// Claude Code's answer to a control request.
    fn control_response(&mut self, response: &Value, events: &mut Vec<AgentEvent>) {
        let Some(control) = response["request_id"]
            .as_str()
            .and_then(|id| self.controls.remove(id))
        else {
            return;
        };
        let error = (response["subtype"] == "error").then(|| {
            response["error"]
                .as_str()
                .filter(|error| !error.is_empty())
                .unwrap_or("Claude Code refused the change")
                .to_string()
        });
        let answer = &response["response"];
        let before = self.options.offered();
        if let (Some(change), Some(error)) = (control.change(), &error) {
            events.push(AgentEvent::ConfigRefused {
                change,
                error: error.clone(),
            });
            return;
        }
        let change = match (control, error) {
            // Claude Code that cannot give it back may have taken it in.
            (Control::Recall { id }, error) => {
                self.recalling.remove(&id);
                let recalled =
                    error.is_none() && answer["cancelled"] == true && self.forget_pending(&id);
                events.push(AgentEvent::Recalled { id, recalled });
                return;
            }
            (Control::Context { read }, error) => {
                let result = match error {
                    Some(error) => Err(error),
                    None => super::context::breakdown(answer)
                        .ok_or_else(|| "Claude Code's answer was not understood".into()),
                };
                events.push(AgentEvent::ContextRead { read, result });
                return;
            }
            // Claude Code keeps what an address handed over gave it, but goes
            // on without the server until it is told to connect.
            (
                Control::Mcp {
                    read,
                    ask:
                        McpAsk::Change {
                            server,
                            change: McpChange::FinishSignIn { .. },
                        },
                },
                None,
            ) => {
                let out = self.command(AgentCommand::Mcp {
                    read,
                    ask: McpAsk::Change {
                        server,
                        change: McpChange::Reconnect,
                    },
                });
                for out in out {
                    match out {
                        ToClaude::Write(request) => self.outbox.push(request),
                        ToClaude::Told(event) => events.push(*event),
                        _ => {}
                    }
                }
                return;
            }
            (Control::Mcp { read, ask }, error) => {
                let result = match error {
                    Some(error) => Err(error),
                    None => super::mcp::answer(&ask, answer)
                        .ok_or_else(|| "Claude Code's answer was not understood".into()),
                };
                events.push(AgentEvent::McpAnswered { read, result });
                return;
            }
            // Claude Code that cannot say them keeps what the session
            // offered; a refused change was told above.
            (_, Some(_)) => return,
            (Control::Initialize, None) => {
                self.options.listed(&answer["models"]);
                None
            }
            (Control::Settings, None) => {
                self.options.running(answer["applied"]["model"].as_str());
                self.options
                    .applied_effort(answer["applied"]["effort"].as_str());
                self.options
                    .settled(answer["effective"]["permissions"]["defaultMode"].as_str());
                None
            }
            // What Claude Code then runs at is asked after the change took:
            // a model change moves the effort, and an answer to a request
            // written alongside it may come before the change took.
            (Control::Effort { change, value }, None) => {
                self.options.chose_effort(&value);
                let settings = self.settings_request();
                self.outbox.push(settings);
                Some(change)
            }
            (Control::Model { change, value }, None) => {
                self.options.chose(&value, answer["model"].as_str());
                let settings = self.settings_request();
                self.outbox.push(settings);
                Some(change)
            }
            (Control::Mode { change, value }, None) => {
                self.options
                    .entered(answer["mode"].as_str().unwrap_or(&value));
                Some(change)
            }
        };
        match change {
            Some(change) => events.push(AgentEvent::ConfigOptions {
                options: self.options.offered(),
                change: Some(change),
            }),
            None => self.retell(before, events),
        }
    }

    /// The login the session's Claude Code runs under, which the usage
    /// limits it tells are of ([`crate::claude::usage::account`]).
    pub fn set_account(&mut self, account: Option<String>) {
        self.account = account;
    }

    /// Commands described before Claude Code ran; a name Claude Code lists
    /// bare keeps its description and input.
    pub fn knows(&mut self, commands: impl IntoIterator<Item = AvailableCommand>) {
        self.known.extend(
            commands
                .into_iter()
                .map(|command| (command.name.clone(), command)),
        );
    }

    /// When `message` happened: its timestamp, or now.
    fn at(&self, message: &Value) -> u64 {
        // Claude Code stamps what it records `timestamp`, and what it only
        // streams `written_at`.
        message["timestamp"]
            .as_str()
            .or_else(|| message["written_at"].as_str())
            .and_then(millis)
            .unwrap_or_else(self.clock)
    }

    /// The session a message belongs to: a subagent's child session when
    /// it carries the subagent's tool use, the session itself otherwise.
    fn session_of(&self, message: &Value) -> SessionId {
        message["parent_tool_use_id"]
            .as_str()
            .and_then(|tool| self.subagents.get(tool))
            .cloned()
            .unwrap_or_else(|| self.session.clone())
    }

    fn child_id(&self, tool_use_id: &str) -> SessionId {
        SessionId::new(format!("{}/{tool_use_id}", self.session.0))
    }

    /// What to tell Claude Code for `command`.
    pub fn command(&mut self, command: AgentCommand) -> Vec<ToClaude> {
        match command {
            AgentCommand::Prompt {
                id,
                prompt,
                context,
            } => self.write_prompt(id, &prompt, &context, None),
            AgentCommand::Deliver {
                id,
                prompt,
                delivery,
                context,
            } => self.write_prompt(id, &prompt, &context, Some(delivery)),
            AgentCommand::Interrupt => {
                self.interrupted
                    .extend(self.pending.iter().map(|(id, _)| id.clone()));
                vec![ToClaude::Interrupt(self.interrupt_request())]
            }
            AgentCommand::Withdraw { ids } => ids
                .into_iter()
                .map(|id| {
                    if self.pending.iter().any(|(pending, _)| *pending == id) {
                        self.recalling.insert(id.clone());
                        let request = self.control(
                            Control::Recall { id: id.clone() },
                            json!({ "subtype": "cancel_async_message", "message_uuid": id.0 }),
                        );
                        ToClaude::Write(request)
                    } else {
                        ToClaude::Recalled {
                            id,
                            recalled: false,
                        }
                    }
                })
                .collect(),
            AgentCommand::SetConfigOption {
                change,
                config,
                value,
            } => {
                // The session refuses an option Claude Code's session does not
                // offer, and a value its selects do not list, before asking.
                let SessionConfigOptionValue::ValueId { value } = value else {
                    return Vec::new();
                };
                let value = value.0.to_string();
                let request = match config.0.as_ref() {
                    options::MODEL => self.control(
                        Control::Model {
                            change,
                            value: value.clone(),
                        },
                        json!({ "subtype": "set_model", "model": value }),
                    ),
                    options::MODE => self.control(
                        Control::Mode {
                            change,
                            value: value.clone(),
                        },
                        json!({ "subtype": "set_permission_mode", "mode": value }),
                    ),
                    // The session's level, in Claude Code's flag settings,
                    // as `--effort` would set it.
                    options::THOUGHT_LEVEL => self.control(
                        Control::Effort {
                            change,
                            value: value.clone(),
                        },
                        json!({ "subtype": "apply_flag_settings", "settings": { "effortLevel": value } }),
                    ),
                    _ => return Vec::new(),
                };
                // Written to Claude Code even when it is not running: it is
                // started for it, and the change is its to take or refuse.
                vec![ToClaude::Write(request)]
            }
            AgentCommand::ReadContext { read } => vec![ToClaude::Write(
                self.control(Control::Context { read }, super::context::request()),
            )],
            AgentCommand::Mcp { read, ask } => match super::mcp::request(&ask) {
                Ok(request) => vec![ToClaude::Write(
                    self.control(Control::Mcp { read, ask }, request),
                )],
                Err(error) => vec![ToClaude::Told(Box::new(AgentEvent::McpAnswered {
                    read,
                    result: Err(error),
                }))],
            },
            AgentCommand::Answer { ask, answer } => {
                let Some(call) = self.asks.remove(&ask) else {
                    return Vec::new();
                };
                if let (Answer::Chosen { answers }, Some(tool)) = (&answer, &call.tool_use_id)
                    && call.tool_name == tools::ASK_USER_QUESTION
                {
                    self.answers
                        .insert(tool.clone(), answered(&call.input, answers));
                }
                vec![ToClaude::Reply {
                    reply: reply(&call, &answer),
                    ask,
                }]
            }
        }
    }

    /// Writes a prompt as the user's message; one delivered during a turn
    /// carries its priority, which Claude Code orders its queue by.
    fn write_prompt(
        &mut self,
        id: PromptId,
        prompt: &[ContentBlock],
        context: &[String],
        delivery: Option<Delivery>,
    ) -> Vec<ToClaude> {
        let mut content = user_content(prompt);
        content.extend(context.iter().map(|item| reminder(item)));
        let mut message = json!({
            "type": "user",
            "message": { "role": "user", "content": content },
            "parent_tool_use_id": null,
            "uuid": id.0,
        });
        if let Some(delivery) = delivery {
            message["priority"] = json!(delivery);
        }
        self.pending.push_back((id, message.clone()));
        vec![ToClaude::Write(message)]
    }

    /// Forgets `id` as written and not taken. False when it was not.
    fn forget_pending(&mut self, id: &PromptId) -> bool {
        let before = self.pending.len();
        self.pending.retain(|(pending, _)| pending != id);
        self.interrupted.remove(id);
        self.pending.len() != before
    }

    /// Claude Code's permission prompt tool was called.
    pub fn asked(&mut self, ask: AskId, call: PermissionCall) -> Vec<AgentEvent> {
        let id = call.tool_use_id.clone().unwrap_or_else(|| ask.0.clone());
        let session = self
            .tools
            .get(&id)
            .map(|tool| tool.session.clone())
            .unwrap_or_else(|| self.session.clone());
        let described = tools::describe(&call.tool_name, &call.input, &self.cwd);
        let tool_call = ToolCallUpdate::new(
            id,
            ToolCallUpdateFields::new()
                .title(described.title)
                .kind(described.kind)
                .locations(described.locations)
                .content((!described.content.is_empty()).then_some(described.content))
                .raw_input(call.input.clone()),
        );
        let question = if call.tool_name == tools::ASK_USER_QUESTION {
            Question::Choice {
                session,
                tool_call,
                questions: choice_questions(&call.input),
            }
        } else {
            Question::Permission {
                session,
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
                rule: Some(tools::rule(&call.tool_name, &call.input)),
            }
        };
        self.asks.insert(ask.clone(), call);
        vec![AgentEvent::Asked { ask, question }]
    }

    /// Whether a prompt was written between turns that Claude Code has not
    /// taken. One written into a turn is not: the session sends it again
    /// once the turn has ended with the process.
    pub fn between_turns_untaken(&self) -> bool {
        !self.in_turn && !self.pending.is_empty()
    }

    /// Claude Code's process ended.
    pub fn exited(&mut self) -> Vec<AgentEvent> {
        // A process that ended between turns, with nothing written to it,
        // ended nothing the session waits on.
        let ended_something = self.in_turn || !self.pending.is_empty();
        #[cfg(feature = "v2")]
        let reported_background = self.background.reported();
        #[cfg(feature = "v2")]
        let had_configuration = self.initializing || self.configured;
        self.forget_process();
        self.pending.clear();
        self.recalling.clear();
        self.interrupted.clear();
        self.in_turn = false;
        let mut events = Vec::new();
        self.stop_doing(&mut events);
        self.abandon_compaction(&mut events);
        #[cfg(feature = "v2")]
        if had_configuration {
            events.push(AgentEvent::ConfigurationReady { ready: false });
        }
        #[cfg(feature = "v2")]
        if reported_background && !self.background.reported() {
            events.push(AgentEvent::Background { work: None });
        }
        if ended_something {
            events.push(AgentEvent::Exited);
        }
        events
    }

    /// Claude Code's process ended before it took the prompts written to it,
    /// and a new one is started: the prompts are written again, but for
    /// those it was asked to give back, which it gave back by ending. No
    /// turn ran.
    pub fn restarted(&mut self) -> Vec<ToClaude> {
        self.forget_process();
        let mut told: Vec<ToClaude> = std::mem::take(&mut self.recalling)
            .into_iter()
            .filter(|id| self.forget_pending(id))
            .map(|id| ToClaude::Recalled { id, recalled: true })
            .collect();
        told.extend(
            self.pending
                .iter()
                .map(|(_, message)| ToClaude::Write(message.clone())),
        );
        told
    }

    fn forget_process(&mut self) {
        #[cfg(feature = "v2")]
        {
            self.background.lost_process(self.in_turn);
            self.initializing = false;
            self.configured = false;
        }
        self.asks.clear();
        self.streamed.clear();
        #[cfg(feature = "v2")]
        self.thinking.clear();
        self.thinking_tokens = 0;
        self.usage_asked = false;
        self.own_turn = false;
    }

    fn update(&self, session: SessionId, update: SessionUpdate) -> AgentEvent {
        AgentEvent::Update { session, update }
    }

    fn taken(&mut self, id: &str, events: &mut Vec<AgentEvent>) {
        if let Some(index) = self.pending.iter().position(|(pending, _)| pending.0 == id) {
            let (id, _) = self.pending.remove(index).expect("found");
            self.in_turn = true;
            self.own_turn = false;
            if self.interrupted.remove(&id) {
                let request = self.interrupt_request();
                self.outbox.push(request);
            }
            events.push(AgentEvent::Taken { id });
        }
    }

    /// One message Claude Code printed.
    pub fn message(&mut self, message: &Value) -> Vec<AgentEvent> {
        let mut events = Vec::new();
        match message["type"].as_str() {
            Some("system") if message["subtype"] == "init" => {
                self.own_turn |= !self.in_turn && self.pending.is_empty();
                // Each turn starts with the model and the mode it runs in.
                let before = self.options.offered();
                self.options.running(message["model"].as_str());
                if let Some(mode) = message["permissionMode"].as_str() {
                    self.options.entered(mode);
                }
                self.retell(before, &mut events);
                let commands: Vec<AvailableCommand> = message["slash_commands"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(|name| {
                        self.known
                            .get(name)
                            .cloned()
                            .unwrap_or_else(|| AvailableCommand::new(name, ""))
                    })
                    .collect();
                if !commands.is_empty() {
                    events.push(self.update(
                        self.session.clone(),
                        SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(
                            commands,
                        )),
                    ));
                }
            }
            Some("system") if message["subtype"] == "commands_changed" => {
                // The described list: built-in commands, skills and plugin
                // commands, each with what it does and what it takes.
                let commands: Vec<AvailableCommand> = message["commands"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|command| {
                        let name = command["name"].as_str()?;
                        let description = command["description"].as_str().unwrap_or_default();
                        let hint = command["argumentHint"]
                            .as_str()
                            .filter(|hint| !hint.is_empty())
                            .map(|hint| {
                                AvailableCommandInput::Unstructured(UnstructuredCommandInput::new(
                                    hint,
                                ))
                            });
                        Some(AvailableCommand::new(name, description).input(hint))
                    })
                    .collect();
                events.push(self.update(
                    self.session.clone(),
                    SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(commands)),
                ));
            }
            Some("system") if message["subtype"] == "status" => {
                self.status(message, &mut events);
            }
            Some("system") if message["subtype"] == "compact_boundary" => {
                self.boundary(message, &mut events);
            }
            Some("system") if message["subtype"] == "task_started" => {
                self.task_started(message, &mut events);
            }
            Some("system") if message["subtype"] == "task_updated" => {
                self.task_updated(message, &mut events);
            }
            Some("system") if message["subtype"] == "task_notification" => {
                self.task_notification(message, &mut events);
            }
            Some("command_lifecycle") if message["state"] == "started" => {
                if let Some(id) = message["command_uuid"].as_str() {
                    self.taken(id, &mut events);
                }
            }
            Some("user") if message["isCompactSummary"] == true => {
                self.compact_summary(message, &mut events);
            }
            Some("user") => self.user(message, &mut events),
            Some("stream_event") => self.stream(message, &mut events),
            Some("assistant") => self.assistant(message, &mut events),
            Some("result") => self.result(message, &mut events),
            #[cfg(feature = "prompt-suggestions")]
            Some("prompt_suggestion") => events.extend(suggested(&message["suggestion"])),
            // The event tells one window, and its figures are not those
            // `get_usage` gives; it says the limits moved, and Claude Code is
            // asked for all of them.
            Some("rate_limit_event") => {
                if !self.usage_asked {
                    self.usage_asked = true;
                    self.outbox.push(usage::request());
                }
            }
            Some("control_response") => match usage::answer(message) {
                Some(Ok(limits)) => {
                    self.usage_asked = false;
                    events.push(AgentEvent::UsageLimits(AccountUsage {
                        agent: "claude".into(),
                        account: self.account.clone(),
                        limits,
                    }));
                }
                Some(Err(error)) => {
                    self.usage_asked = false;
                    tracing::debug!(%error, "Claude Code did not tell its usage limits");
                }
                None => self.control_response(&message["response"], &mut events),
            },
            _ => {}
        }
        self.follow(message, &mut events);
        #[cfg(feature = "v2")]
        if let Some(work) = self.background.receive(message, self.in_turn) {
            let before_end = events
                .iter()
                .position(|event| {
                    matches!(
                        event,
                        AgentEvent::TurnEnded { .. }
                            | AgentEvent::TurnFailed { .. }
                            | AgentEvent::SignInRequired { .. }
                    )
                })
                .unwrap_or(events.len());
            events.insert(before_end, AgentEvent::Background { work });
        }
        #[cfg(feature = "v2")]
        if self.initializing
            && !self
                .controls
                .values()
                .any(|control| matches!(control, Control::Initialize | Control::Settings))
        {
            self.initializing = false;
            self.configured = true;
            events.push(AgentEvent::ConfigurationReady { ready: true });
        }
        events
    }

    /// Follows the block of the session's own that streams, for what
    /// `message` says of it beside the `events` it was translated to.
    fn follow(&mut self, message: &Value, events: &mut Vec<AgentEvent>) {
        if !message["parent_tool_use_id"].is_null() {
            return;
        }
        let event = &message["event"];
        let index = event["index"].as_u64();
        match message["type"].as_str() {
            Some("stream_event") => match event["type"].as_str() {
                Some("content_block_start") => {
                    let block = Block::started(index, &event["content_block"], (self.clock)());
                    match block {
                        Some(block) => {
                            events.push(AgentEvent::Doing(Some(block.doing().clone())));
                            self.block = Some(block);
                        }
                        None => self.stop_doing(events),
                    }
                }
                Some("content_block_delta") if event["delta"]["type"] == "text_delta" => {
                    self.stop_doing(events);
                }
                Some("content_block_delta") => {
                    if let Some(block) = self.block.as_mut().filter(|block| block.is_at(index)) {
                        let told = block.delta(&event["delta"], &self.cwd, (self.clock)());
                        events.extend(told.map(|doing| AgentEvent::Doing(Some(doing))));
                    }
                }
                Some("content_block_stop") => {
                    if self.block.as_ref().is_some_and(|block| block.is_at(index)) {
                        self.stop_doing(events);
                    }
                }
                Some("message_start" | "message_stop") => self.stop_doing(events),
                _ => {}
            },
            // The whole message tells a call before its block stops, and
            // all of a message that comes in place of one cut off.
            Some("assistant") if !events.is_empty() => self.stop_doing(events),
            // The request failed with its message cut off; the next try may
            // be a while.
            Some("system") if message["subtype"] == "api_retry" => self.stop_doing(events),
            _ => {}
        }
    }

    /// Tells that the block streaming, if any, no longer is.
    fn stop_doing(&mut self, events: &mut Vec<AgentEvent>) {
        if self.block.take().is_some() {
            events.push(AgentEvent::Doing(None));
        }
    }

    fn user(&mut self, message: &Value, events: &mut Vec<AgentEvent>) {
        if message["isReplay"] == true
            && let Some(id) = message["uuid"].as_str()
        {
            self.taken(id, events);
            return;
        }
        let ended = self.at(message);
        // A background subagent's result says only that it was launched; the
        // live output and the transcript name the field differently.
        let launch = Some(&message["tool_use_result"])
            .filter(|result| result.is_object())
            .unwrap_or(&message["toolUseResult"]);
        let launched = launch["status"] == "async_launched";
        for block in message["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if block["type"] != "tool_result" {
                continue;
            }
            let Some(id) = block["tool_use_id"].as_str() else {
                continue;
            };
            let Some(tool) = self.tools.get(id) else {
                continue;
            };
            let failed = block["is_error"] == true;
            let text = tools::result_text(&block["content"]);
            let mut fields = ToolCallUpdateFields::new()
                .status(if failed {
                    ToolCallStatus::Failed
                } else {
                    ToolCallStatus::Completed
                })
                .raw_output(block["content"].clone());
            // An edit's diff already says what it did; its result only says
            // that it did.
            let shows_diff = matches!(tool.name.as_str(), "Edit" | "Write" | "MultiEdit");
            if let Some(answers) = self.answers.remove(id) {
                // The question and its answer, rather than Claude Code's
                // wording of them.
                fields = fields
                    .raw_output(answers.clone())
                    .content(vec![ContentBlock::from(answer_lines(&answers)).into()]);
            } else if !text.is_empty() && (failed || !shows_diff) {
                let shown = tools::shown_result(&tool.name, &tool.input, &text);
                fields = fields.content(vec![ContentBlock::from(shown).into()]);
            }
            let session = tool.session.clone();
            let subagent = tools::is_subagent(&tool.name);
            let timed = timing(tool.started, Some(ended));
            if subagent && launched {
                self.detached.entry(id.to_string()).or_insert(Detached {
                    running: true,
                    run: None,
                    reported: false,
                    ended: None,
                });
                if let Some(task) = launch["agentId"].as_str() {
                    self.subagent_tasks.insert(task.to_string(), id.to_string());
                    #[cfg(feature = "v2")]
                    if let Some(child) = self.subagents.get(id) {
                        self.background.subagent(task, &child.0);
                    }
                }
            }
            // A shell's start need not name the call that started it; the
            // call's result names the shell.
            #[cfg(feature = "v2")]
            if let Some(task) = launch["backgroundTaskId"].as_str()
                && self.background.running(task)
            {
                self.open_shell(task, id, events);
            }
            let Some(tool) = self.tools.get(id) else {
                continue;
            };
            let ended_subagent = subagent && !self.detached.contains_key(id);
            #[cfg(feature = "v2")]
            let shown = fields.content.clone().unwrap_or_default();
            events.push(self.update(
                session.clone(),
                SessionUpdate::ToolCallUpdate(
                    ToolCallUpdate::new(id.to_string(), fields).meta(timed),
                ),
            ));
            #[cfg(feature = "v2")]
            if let Some(task) = self
                .shells
                .iter()
                .find_map(|(task, (tool, _))| (tool == id).then_some(task))
            {
                let mut content = serde_json::to_value(&shown).unwrap_or_default();
                if let Some(content) = content.as_array_mut() {
                    content.push(json!({ "type": "terminal", "terminalId": task }));
                }
                events.push(v2_update(
                    session.clone(),
                    json!({ "sessionUpdate": "tool_call_update", "toolCallId": id, "content": content }),
                ));
            }
            if ended_subagent && let Some(child) = self.subagents.get(id) {
                events.push(
                    self.update(
                        session,
                        SessionUpdate::SubagentUpdate(
                            SubagentUpdate::new(child.clone())
                                .meta(timing(tool.started, Some(ended)))
                                .state(StateUpdate::Idle(IdleStateUpdate::new().stop_reason(
                                    if failed {
                                        None
                                    } else {
                                        Some(crate::acp::v1::schema::IdleStopReason::EndTurn)
                                    },
                                ))),
                        ),
                    ),
                );
            }
        }
    }

    fn stream(&mut self, message: &Value, events: &mut Vec<AgentEvent>) {
        let event = &message["event"];
        let id = message["api_message_id"]
            .as_str()
            .or(event["message"]["id"].as_str())
            .unwrap_or_default()
            .to_string();
        let session = self.session_of(message);
        match event["type"].as_str() {
            Some("message_start") => {
                self.streamed.insert(id);
                self.track_usage(&event["message"]["usage"]);
            }
            #[cfg(feature = "v2")]
            Some("content_block_start") if event["content_block"]["type"] == "thinking" => {
                let now = (self.clock)();
                let thinking = self.thinking.entry(id).or_insert(Thinking {
                    started: now,
                    told: false,
                    blocks: HashSet::new(),
                });
                thinking.blocks.extend(event["index"].as_u64());
            }
            #[cfg(feature = "v2")]
            Some("content_block_stop") => {
                let index = event["index"].as_u64();
                if let Some(thinking) = self.thinking.get_mut(&id)
                    && index.is_some_and(|index| thinking.blocks.remove(&index))
                    && thinking.told
                {
                    events.push(AgentEvent::thought_times(
                        session,
                        &format!("{id}/thinking"),
                        Some(thinking.started),
                        Some((self.clock)()),
                    ));
                }
            }
            Some("content_block_delta") => {
                let delta = &event["delta"];
                match delta["type"].as_str() {
                    Some("text_delta") => {
                        if let Some(text) = delta["text"].as_str().filter(|text| !text.is_empty()) {
                            events.push(self.update(session, message_chunk(&id, text)));
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(text) =
                            delta["thinking"].as_str().filter(|text| !text.is_empty())
                        {
                            events.push(self.update(session.clone(), thought_chunk(&id, text)));
                            #[cfg(feature = "v2")]
                            if let Some(thinking) = self.thinking.get_mut(&id)
                                && !std::mem::replace(&mut thinking.told, true)
                            {
                                events.push(AgentEvent::thought_times(
                                    session,
                                    &format!("{id}/thinking"),
                                    Some(thinking.started),
                                    None,
                                ));
                            }
                        }
                    }
                    _ => {}
                }
            }
            Some("message_delta") => {
                let usage = &event["usage"];
                self.track_usage(usage);
                // Short thinking comes as an empty block and only a tally of
                // tokens. No thought is told for it, as a thought carries
                // only what the agent wrote; the tally goes with the turn's
                // usage.
                self.thinking_tokens += usage["output_tokens_details"]["thinking_tokens"]
                    .as_u64()
                    .unwrap_or(0);
                // A subagent's messages fill its own context, not the
                // session's.
                if session == self.session {
                    events.extend(self.usage_update(None));
                }
            }
            _ => {}
        }
    }

    /// The context the session uses as it now stands, once its size is
    /// known, with what the turn cost when it ended.
    fn usage_update(&self, cost: Option<f64>) -> Option<AgentEvent> {
        let size = self.context_size?;
        let mut usage = UsageUpdate::new(self.context_used, size);
        if let Some(cost) = cost {
            usage = usage.cost(Cost::new(cost, "USD"));
        }
        if self.thinking_tokens > 0 {
            let mut meta = Meta::new();
            meta.insert(
                "acpAdapter".into(),
                json!({ "thinkingTokens": self.thinking_tokens }),
            );
            usage = usage.meta(meta);
        }
        Some(self.update(self.session.clone(), SessionUpdate::UsageUpdate(usage)))
    }

    fn track_usage(&mut self, usage: &Value) {
        let count = |key: &str| usage[key].as_u64().unwrap_or(0);
        let used = count("input_tokens")
            + count("cache_creation_input_tokens")
            + count("cache_read_input_tokens")
            + count("output_tokens");
        if used > 0 {
            self.context_used = used;
        }
    }

    fn assistant(&mut self, message: &Value, events: &mut Vec<AgentEvent>) {
        if let Some(advice) = auth::sign_in_message(message) {
            // Advice for Claude Code's own terminal; the client is told
            // auth_required when the turn ends.
            self.sign_in = Some(advice);
            return;
        }
        let at = self.at(message);
        let id = message["message"]["id"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let streamed = self.streamed.contains(&id);
        let session = self.session_of(message);
        for block in message["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
        {
            match block["type"].as_str() {
                Some("text") if !streamed => {
                    if let Some(text) = block["text"].as_str().filter(|text| !text.is_empty()) {
                        events.push(self.update(session.clone(), message_chunk(&id, text)));
                    }
                }
                Some("thinking") if !streamed => {
                    if let Some(text) = block["thinking"].as_str().filter(|text| !text.is_empty()) {
                        events.push(self.update(session.clone(), thought_chunk(&id, text)));
                        // A recorded thought is stamped when it was written
                        // out, after it ended; when it started is unknown.
                        #[cfg(feature = "v2")]
                        events.push(AgentEvent::thought_times(
                            session.clone(),
                            &format!("{id}/thinking"),
                            None,
                            Some(at),
                        ));
                    }
                }
                Some("tool_use") => self.tool_use(block, &session, at, events),
                _ => {}
            }
        }
    }

    fn tool_use(
        &mut self,
        block: &Value,
        session: &SessionId,
        started: u64,
        events: &mut Vec<AgentEvent>,
    ) {
        let Some(id) = block["id"].as_str() else {
            return;
        };
        let name = block["name"].as_str().unwrap_or_default().to_string();
        let input = &block["input"];
        if self.tools.contains_key(id) {
            return;
        }
        self.tools.insert(
            id.to_string(),
            Tool {
                name: name.clone(),
                session: session.clone(),
                started,
                input: input.clone(),
            },
        );
        if name == tools::TODO_WRITE {
            events.push(self.update(
                session.clone(),
                SessionUpdate::Plan(Plan::new(tools::plan(input))),
            ));
        }
        let described = tools::describe(&name, input, &self.cwd);
        events.push(
            self.update(
                session.clone(),
                SessionUpdate::ToolCall(
                    ToolCall::new(id.to_string(), described.title.clone())
                        .name(name.clone())
                        .kind(described.kind)
                        .status(ToolCallStatus::InProgress)
                        .locations(described.locations)
                        .content(described.content)
                        .raw_input(input.clone())
                        .meta(timing(started, None)),
                ),
            ),
        );
        if tools::is_subagent(&name) {
            let child = self.child_id(id);
            self.subagents.insert(id.to_string(), child.clone());
            let mut update = SubagentUpdate::new(child)
                .title(described.title)
                .cwd(self.cwd.clone())
                .state(StateUpdate::Running(RunningStateUpdate::new()))
                .meta(timing(started, None));
            if let Some(kind) = input["subagent_type"].as_str() {
                update = update.description(kind.to_string());
            }
            events.push(self.update(session.clone(), SessionUpdate::SubagentUpdate(update)));
        }
    }

    /// A task Claude Code started: a subagent's tells its task id, and
    /// whether it runs in the background.
    fn task_started(&mut self, message: &Value, events: &mut Vec<AgentEvent>) {
        #[cfg(feature = "v2")]
        if message["task_type"] == "local_bash" {
            if let (Some(task), Some(id)) =
                (message["task_id"].as_str(), message["tool_use_id"].as_str())
            {
                self.open_shell(task, id, events);
            }
            return;
        }
        // A resumed run names the call that resumed it; the task keeps its
        // id, and with it the subagent it is.
        let Some(id) = message["tool_use_id"]
            .as_str()
            .filter(|id| self.subagents.contains_key(*id))
            .or_else(|| {
                message["task_id"]
                    .as_str()
                    .and_then(|task| self.subagent_tasks.get(task))
                    .map(String::as_str)
            })
            .map(str::to_string)
        else {
            return;
        };
        let id = id.as_str();
        if let Some(task) = message["task_id"].as_str() {
            self.subagent_tasks.insert(task.to_string(), id.to_string());
            #[cfg(feature = "v2")]
            self.background.subagent(task, &self.subagents[id].0);
        }
        if message["is_backgrounded"] == true {
            self.detach(id, message["run_id"].as_str(), events);
        }
    }

    /// The shell of the task `task`, which the tool use `id` started: shown
    /// as a terminal of its own, whose id is its task's.
    #[cfg(feature = "v2")]
    fn open_shell(&mut self, task: &str, id: &str, events: &mut Vec<AgentEvent>) {
        let Some(tool) = self.tools.get(id) else {
            return;
        };
        if self.shells.contains_key(task) {
            return;
        }
        let mut terminal = json!({ "sessionUpdate": "terminal_update", "terminalId": task,
            "cwd": self.cwd });
        if let Some(command) = tool.input["command"].as_str() {
            terminal["command"] = json!(command);
        }
        events.push(v2_update(tool.session.clone(), terminal));
        self.shells
            .insert(task.to_string(), (id.to_string(), tool.session.clone()));
        self.background.terminal(task);
    }

    /// The file the output of the shell a task notification ends went to,
    /// for the process to read the end of before it is translated.
    #[cfg(feature = "v2")]
    pub fn output_file(&self, message: &Value) -> Option<PathBuf> {
        if message["subtype"] != "task_notification" {
            return None;
        }
        message["task_id"]
            .as_str()
            .filter(|task| self.shells.contains_key(*task))?;
        message["output_file"].as_str().map(PathBuf::from)
    }

    /// The end of the output of the shell the next task notification ends.
    #[cfg(feature = "v2")]
    pub fn read_output(&mut self, output: Vec<u8>) {
        self.output = Some(output);
    }

    /// A task changed: a subagent's moved to the background, or ended.
    fn task_updated(&mut self, message: &Value, events: &mut Vec<AgentEvent>) {
        let Some(id) = message["task_id"]
            .as_str()
            .and_then(|task| self.subagent_tasks.get(task))
            .cloned()
        else {
            return;
        };
        let run = message["run_id"].as_str();
        let patch = &message["patch"];
        if patch["is_backgrounded"] == true {
            self.detach(&id, run, events);
        }
        if let Some(reason) = stop_reason(&patch["status"]) {
            let ended = self.at(message);
            self.end_detached(&id, run, reason, Some(ended), &Value::Null, events);
        }
    }

    /// Whether a frame of the run `run` is late for the subagent of the tool
    /// use `id`: one of a run that sorts before the latest it has seen. A
    /// frame or a subagent without a run cannot tell, and is not.
    fn late(&self, id: &str, run: Option<&str>) -> bool {
        let latest = self.detached.get(id).and_then(|d| d.run.as_deref());
        matches!((run, latest), (Some(run), Some(latest)) if run < latest)
    }

    /// The subagent of the tool use `id` runs in the background, in the run
    /// `run`: its result no longer ends it. One that had ended runs again
    /// when Claude Code resumes its task in a new run.
    fn detach(&mut self, id: &str, run: Option<&str>, events: &mut Vec<AgentEvent>) {
        if self.late(id, run) {
            return;
        }
        let revived = match self.detached.get(id) {
            None => false,
            Some(detached) if detached.running => false,
            // The run that ended, told again, does not reopen it.
            Some(detached) if run.is_some() && detached.run.as_deref() == run => return,
            Some(_) => true,
        };
        let detached = self.detached.entry(id.to_string()).or_insert(Detached {
            running: true,
            run: None,
            reported: false,
            ended: None,
        });
        detached.running = true;
        detached.reported = false;
        detached.ended = None;
        if let Some(run) = run {
            detached.run = Some(run.to_string());
        }
        if revived && let (Some(child), Some(tool)) = (self.subagents.get(id), self.tools.get(id)) {
            events.push(
                self.update(
                    tool.session.clone(),
                    SessionUpdate::SubagentUpdate(
                        SubagentUpdate::new(child.clone())
                            .state(StateUpdate::Running(RunningStateUpdate::new()))
                            .meta(timing(tool.started, None)),
                    ),
                ),
            );
        }
    }

    /// A task ended: a background subagent's ends the subagent, for the
    /// reason its status gives.
    fn task_notification(&mut self, message: &Value, events: &mut Vec<AgentEvent>) {
        #[cfg(feature = "v2")]
        if let Some(task) = message["task_id"].as_str()
            && terminal_status(&message["status"])
            && let Some((_, session)) = self.shells.remove(task)
        {
            let output = self.output.take().unwrap_or_default();
            events.push(shell_exited(&session, task, &output, message));
            return;
        }
        let Some(id) = message["tool_use_id"]
            .as_str()
            .filter(|id| self.subagents.contains_key(*id))
            .or_else(|| {
                message["task_id"]
                    .as_str()
                    .and_then(|task| self.subagent_tasks.get(task))
                    .map(String::as_str)
            })
            .map(str::to_string)
        else {
            return;
        };
        if let Some(reason) = stop_reason(&message["status"]) {
            let ended = self.at(message);
            self.end_detached(
                &id,
                message["run_id"].as_str(),
                reason,
                Some(ended),
                message,
                events,
            );
        }
    }

    /// Ends the background subagent of the tool use `id` with its run `run`,
    /// unless it is no longer running or the run is late.
    fn end_detached(
        &mut self,
        id: &str,
        run: Option<&str>,
        reason: Option<crate::acp::v1::schema::IdleStopReason>,
        ended: Option<u64>,
        report: &Value,
        events: &mut Vec<AgentEvent>,
    ) {
        if self.late(id, run) {
            return;
        }
        let reports = report["summary"].is_string() || report["usage"].is_object();
        let Some(detached) = self.detached.get_mut(id) else {
            return;
        };
        // Claude Code ends a task with its update before the notification
        // that reports what it did, so a run that ended still takes its
        // report once.
        if !detached.running
            && (!reports
                || detached.reported
                || run.is_some() && detached.run.is_some() && detached.run.as_deref() != run)
        {
            return;
        }
        // A late report tells only what the run did: its end was told.
        let late = !detached.running;
        if !late {
            detached.ended = ended;
        }
        let ended = detached.ended;
        detached.running = false;
        detached.reported |= reports;
        if let Some(run) = run {
            detached.run = Some(run.to_string());
        }
        if let (Some(child), Some(tool)) = (self.subagents.get(id), self.tools.get(id)) {
            let mut update = SubagentUpdate::new(child.clone())
                .meta(reported(timing(tool.started, ended), report));
            if !late {
                update = update.state(StateUpdate::Idle(
                    IdleStateUpdate::new().stop_reason(reason),
                ));
            }
            events.push(self.update(tool.session.clone(), SessionUpdate::SubagentUpdate(update)));
        }
    }

    /// An id for a compaction: the uuid of the message that told of it, or
    /// one of the adapter's own.
    fn compaction_id(&mut self, message: &Value) -> String {
        match message["uuid"].as_str() {
            Some(uuid) => uuid.to_string(),
            None => {
                self.compactions += 1;
                format!("compaction-{}", self.compactions)
            }
        }
    }

    fn compaction_update(&self, mut update: CompactionUpdate) -> AgentEvent {
        let (started, ended) = self.compaction_times;
        if let Some(times) = span(started, ended) {
            update = update.meta(times);
        }
        self.update(
            self.session.clone(),
            SessionUpdate::CompactionUpdate(update),
        )
    }

    /// Claude Code's status: `compacting` while it compacts, and how the
    /// compaction ended once it stops.
    fn status(&mut self, message: &Value, events: &mut Vec<AgentEvent>) {
        let running = match &self.compaction {
            Some(Compaction::Running(id)) => Some(id.clone()),
            _ => None,
        };
        if message["status"] == "compacting" {
            // Claude Code repeats the status while it compacts.
            if running.is_none() {
                self.compaction_times = (Some(self.at(message)), None);
                let id = self.compaction_id(message);
                events.push(self.compaction_update(CompactionUpdate::new(
                    id.clone(),
                    CompactionStatus::InProgress,
                )));
                self.compaction = Some(Compaction::Running(id));
            }
            return;
        }
        // A status that does not say how compacting ended, as one telling a
        // permission mode, leaves it to the boundary or the turn's end.
        let Some(id) = running else { return };
        if message["compact_result"].is_string() {
            self.compaction_times.1 = Some(self.at(message));
        }
        match message["compact_result"].as_str() {
            Some("success") => {
                events.push(self.compaction_update(CompactionUpdate::new(
                    id.clone(),
                    CompactionStatus::Completed,
                )));
                self.compaction = Some(Compaction::Succeeded(id));
            }
            Some("failed") => {
                let error = message["compact_error"].as_str().unwrap_or_default();
                let update = match error {
                    "aborted" => CompactionUpdate::new(id, CompactionStatus::Cancelled),
                    "" => CompactionUpdate::new(id, CompactionStatus::Failed),
                    error => {
                        CompactionUpdate::new(id, CompactionStatus::Failed).error(error.to_string())
                    }
                };
                events.push(self.compaction_update(update));
                self.compaction = None;
            }
            _ => {}
        }
    }

    /// The boundary Claude Code puts where the conversation was compacted.
    fn boundary(&mut self, message: &Value, events: &mut Vec<AgentEvent>) {
        let at = self.at(message);
        let id = match self.compaction.take() {
            Some(Compaction::Succeeded(id)) => id,
            Some(Compaction::Running(id)) => {
                self.compaction_times.1 = Some(at);
                events.push(self.compaction_update(CompactionUpdate::new(
                    id.clone(),
                    CompactionStatus::Completed,
                )));
                id
            }
            Some(Compaction::Bounded(_)) | None => {
                // A boundary alone, as a transcript records it, is stamped
                // when the compaction ended; how long it ran tells when it
                // started.
                let metadata = &message["compactMetadata"];
                let duration = metadata["durationMs"]
                    .as_u64()
                    .or(message["compact_metadata"]["duration_ms"].as_u64());
                self.compaction_times = (duration.and_then(|ms| at.checked_sub(ms)), Some(at));
                let id = self.compaction_id(message);
                events.push(self.compaction_update(CompactionUpdate::new(
                    id.clone(),
                    CompactionStatus::Completed,
                )));
                id
            }
        };
        self.compaction = Some(Compaction::Bounded(id));
    }

    /// The summary the compacted conversation goes on from, which Claude
    /// Code records as a user message the user never wrote.
    fn compact_summary(&mut self, message: &Value, events: &mut Vec<AgentEvent>) {
        let id = match self.compaction.take() {
            Some(Compaction::Running(id) | Compaction::Succeeded(id) | Compaction::Bounded(id)) => {
                id
            }
            None => {
                self.compaction_times = (None, None);
                self.compaction_id(message)
            }
        };
        let summary: Vec<ContentBlock> = match &message["message"]["content"] {
            Value::String(text) => vec![ContentBlock::from(text.clone())],
            Value::Array(blocks) => blocks
                .iter()
                .filter(|block| block["type"] == "text")
                .filter_map(|block| block["text"].as_str())
                .map(|text| ContentBlock::from(text.to_string()))
                .collect(),
            _ => Vec::new(),
        };
        events.push(self.compaction_update(
            CompactionUpdate::new(id, CompactionStatus::Completed).summary(summary),
        ));
    }

    /// A compaction still running when its turn or process ended never
    /// finished.
    fn abandon_compaction(&mut self, events: &mut Vec<AgentEvent>) {
        if let Some(Compaction::Running(id)) = &self.compaction {
            self.compaction_times.1 = Some((self.clock)());
            events.push(self.compaction_update(CompactionUpdate::new(
                id.clone(),
                CompactionStatus::Cancelled,
            )));
            self.compaction = None;
        }
    }

    fn result(&mut self, message: &Value, events: &mut Vec<AgentEvent>) {
        // A prompt that waits behind a turn of Claude Code's own is yet to
        // start: this result ends that turn, not the prompt's. A cancelled one
        // is known to start, whichever turns come before it.
        let own = !self.in_turn && (self.own_turn || !self.interrupted.is_empty());
        self.own_turn = false;
        self.in_turn = false;
        self.stop_doing(events);
        self.abandon_compaction(events);
        if let Some(size) = message["modelUsage"].as_object().and_then(|models| {
            models
                .values()
                .find_map(|model| model["contextWindow"].as_u64())
        }) {
            self.context_size = Some(size);
        }
        if let Some(thinking) =
            message["usage"]["output_tokens_details"]["thinking_tokens"].as_u64()
        {
            self.thinking_tokens = thinking;
        }
        events.extend(self.usage_update(message["total_cost_usd"].as_f64()));
        #[cfg(feature = "turn-usage")]
        events.extend(turn_usage(&message["usage"]));
        self.streamed.clear();
        #[cfg(feature = "v2")]
        self.thinking.clear();
        self.thinking_tokens = 0;
        let sign_in = self.sign_in.take();
        if let Some(error) = auth::sign_in_result(message).or(sign_in) {
            events.push(AgentEvent::SignInRequired { error });
            return;
        }
        if own {
            return;
        }
        let subtype = message["subtype"].as_str().unwrap_or_default();
        if subtype == "success" && message["is_error"] != true {
            let stop = match message["stop_reason"].as_str() {
                Some("max_tokens") => StopReason::MaxTokens,
                Some("refusal") => StopReason::Refusal,
                _ => StopReason::EndTurn,
            };
            events.push(AgentEvent::TurnEnded { stop });
        } else if subtype == "error_max_turns" {
            events.push(AgentEvent::TurnEnded {
                stop: StopReason::MaxTurnRequests,
            });
        } else {
            let error = message["errors"]
                .as_array()
                .and_then(|errors| errors.first())
                .and_then(Value::as_str)
                .or(message["result"].as_str())
                .filter(|error| !error.is_empty())
                .unwrap_or(if subtype.is_empty() {
                    "the turn failed"
                } else {
                    subtype
                })
                .to_string();
            events.push(AgentEvent::TurnFailed { error });
        }
    }
}

/// A chunk of the model message `id`; Claude Code names every message.
fn message_chunk(id: &str, text: &str) -> SessionUpdate {
    SessionUpdate::AgentMessageChunk(
        ContentChunk::new(text.to_string().into())
            .message_id((!id.is_empty()).then(|| MessageId::new(id))),
    )
}

/// A chunk of the thinking of the model message `id`, which is a message of
/// its own beside the text.
/// v2: a thought streaming.
#[cfg(feature = "v2")]
#[derive(Debug)]
struct Thinking {
    started: u64,
    /// Whether the client was told it started: once it had text.
    told: bool,
    /// The indexes of its blocks still streaming.
    blocks: HashSet<u64>,
}

fn thought_chunk(id: &str, text: &str) -> SessionUpdate {
    SessionUpdate::AgentThoughtChunk(
        ContentChunk::new(text.to_string().into())
            .message_id((!id.is_empty()).then(|| MessageId::new(format!("{id}/thinking")))),
    )
}

/// Why a task whose status is `status` ended, when that status ends it; a
/// failed one ends with no stop reason.
fn stop_reason(status: &Value) -> Option<Option<crate::acp::v1::schema::IdleStopReason>> {
    use crate::acp::v1::schema::IdleStopReason;
    match status.as_str()? {
        "completed" => Some(Some(IdleStopReason::EndTurn)),
        "stopped" | "killed" => Some(Some(IdleStopReason::Cancelled)),
        "failed" => Some(None),
        _ => None,
    }
}

/// `_meta` saying when a tool call started and, once it has, ended.
/// When something ran, as far as known; `None` when neither is.
fn span(started: Option<u64>, ended: Option<u64>) -> Option<Meta> {
    let mut times = serde_json::Map::new();
    if let Some(started) = started {
        times.insert("startedAt".into(), started.into());
    }
    if let Some(ended) = ended {
        times.insert("endedAt".into(), ended.into());
    }
    if times.is_empty() {
        return None;
    }
    let mut meta = Meta::new();
    meta.insert("acpAdapter".into(), Value::Object(times));
    Some(meta)
}

/// The prompt Claude Code suggests the user sends next, unless it says
/// nothing: ACP takes no prompt of blank text.
#[cfg(feature = "prompt-suggestions")]
fn suggested(suggestion: &Value) -> Option<AgentEvent> {
    let text = suggestion.as_str().filter(|text| !text.trim().is_empty())?;
    Some(AgentEvent::Suggested {
        prompt: vec![ContentBlock::from(text.to_string())],
    })
}

/// What a turn spent, from the usage its result counts: the tokens read
/// from and written to the cache are input too.
#[cfg(feature = "turn-usage")]
fn turn_usage(usage: &Value) -> Option<AgentEvent> {
    let count = |key: &str| usage[key].as_u64();
    let output = count("output_tokens")?;
    let read = count("cache_read_input_tokens");
    let written = count("cache_creation_input_tokens");
    let input = count("input_tokens")? + read.unwrap_or(0) + written.unwrap_or(0);
    let usage = serde_json::from_value(json!({
        "totalTokens": input + output, "inputTokens": input, "outputTokens": output,
        "thoughtTokens": usage["output_tokens_details"]["thinking_tokens"],
        "cachedReadTokens": read, "cachedWriteTokens": written,
    }))
    .ok()?;
    Some(AgentEvent::TurnUsage { usage })
}

/// A v2-only update of the session `session`, from its JSON.
#[cfg(feature = "v2")]
fn v2_update(session: SessionId, update: Value) -> AgentEvent {
    AgentEvent::V2Update {
        session,
        update: serde_json::from_value(update).expect("a v2 session update"),
    }
}

#[cfg(feature = "v2")]
fn terminal_status(status: &Value) -> bool {
    matches!(
        status.as_str(),
        Some("completed" | "failed" | "stopped" | "killed")
    )
}

/// The exit of the background shell `task`, with the end of its `output`
/// and the exit code that output or its `notification` gives.
#[cfg(feature = "v2")]
fn shell_exited(
    session: &SessionId,
    task: &str,
    output: &[u8],
    notification: &Value,
) -> AgentEvent {
    use base64::Engine as _;
    const TRAILER: &[u8] = b"[exited with code ";
    let (output, code) = match output
        .windows(TRAILER.len())
        .rposition(|window| window == TRAILER)
    {
        Some(at) => {
            let code = std::str::from_utf8(&output[at + TRAILER.len()..])
                .ok()
                .and_then(|rest| rest.split(']').next())
                .and_then(|code| code.parse::<i64>().ok());
            let output = &output[..at];
            // Claude Code puts a blank line between the output and its exit.
            (output.strip_suffix(b"\n").unwrap_or(output), code)
        }
        None => (output, None),
    };
    let code = code.or_else(|| {
        let summary = notification["summary"].as_str()?;
        let (_, rest) = summary.rsplit_once("(exit code ")?;
        rest.split(')').next()?.parse().ok()
    });
    let mut exit = json!({});
    if let Some(code) = code {
        exit["exitCode"] = json!(code);
    }
    // An exit code is not always known, so how the shell ended is told too.
    let mut ended = json!({ "status": notification["status"] });
    if let Some(duration) = notification["duration_ms"].as_u64() {
        ended["durationMs"] = json!(duration);
    }
    v2_update(
        session.clone(),
        json!({ "sessionUpdate": "terminal_update", "terminalId": task,
            "output": { "data": base64::engine::general_purpose::STANDARD.encode(output) },
            "exitStatus": exit, "_meta": { "acpAdapter": ended } }),
    )
}

/// `meta` with what a task's end `report` says the subagent did: its
/// summary and usage. The file its output went to is a local path, and is
/// left out.
fn reported(mut meta: Meta, report: &Value) -> Meta {
    let Some(told) = meta.get_mut("acpAdapter") else {
        return meta;
    };
    if let Some(summary) = report["summary"].as_str() {
        told["summary"] = json!(summary);
    }
    let usage = task_usage(&report["usage"]);
    if !usage.is_empty() {
        told["usage"] = Value::Object(usage);
    }
    meta
}

/// What a task's `usage` counts, as acp-adapter tells it; empty when it
/// counts nothing.
pub(super) fn task_usage(usage: &Value) -> serde_json::Map<String, Value> {
    [
        ("totalTokens", "total_tokens"),
        ("toolUses", "tool_uses"),
        ("durationMs", "duration_ms"),
    ]
    .into_iter()
    .filter_map(|(key, field)| Some((key.to_string(), json!(usage[field].as_u64()?))))
    .collect()
}

fn timing(started: u64, ended: Option<u64>) -> Meta {
    let mut times = json!({ "startedAt": started });
    if let Some(ended) = ended {
        times["endedAt"] = json!(ended);
    }
    let mut meta = Meta::new();
    meta.insert("acpAdapter".into(), times);
    meta
}

/// An RFC 3339 time in UTC, as Claude Code stamps its messages
/// (`2026-12-05T16:53:49.033Z`), in milliseconds since the epoch.
pub(crate) fn millis(time: &str) -> Option<u64> {
    let time = time.strip_suffix('Z')?;
    let (date, clock) = time.split_once('T')?;
    let mut date = date.split('-').map(str::parse::<i64>);
    let (year, month, day) = (date.next()?.ok()?, date.next()?.ok()?, date.next()?.ok()?);
    let (clock, fraction) = clock.split_once('.').unwrap_or((clock, ""));
    let mut clock = clock.split(':').map(str::parse::<i64>);
    let (hour, minute, second) = (
        clock.next()?.ok()?,
        clock.next()?.ok()?,
        clock.next()?.ok()?,
    );
    let millis: i64 = if fraction.is_empty() {
        0
    } else {
        format!("{:0<3}", &fraction[..fraction.len().min(3)])
            .parse()
            .ok()?
    };
    // Days from 1970-01-01 to the date, by the civil-from-days algorithm.
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    let total = ((days * 24 + hour) * 60 + minute) * 60 + second;
    u64::try_from(total * 1000 + millis).ok()
}

/// Text that is not the user's, as Claude Code itself adds it to a user
/// message: the transcript keeps it, and it is never replayed as the user's.
fn reminder(text: &str) -> Value {
    json!({ "type": "text", "text": format!("<system-reminder>\n{text}\n</system-reminder>") })
}

/// A prompt's content as Claude Code's user message content.
fn user_content(prompt: &[ContentBlock]) -> Vec<Value> {
    prompt
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(json!({ "type": "text", "text": text.text })),
            ContentBlock::Image(image) => Some(json!({
                "type": "image",
                "source": { "type": "base64", "media_type": image.mime_type, "data": image.data },
            })),
            ContentBlock::ResourceLink(link) => {
                let text = match file_path(&link.uri) {
                    Some(path) => mention(&path),
                    None => format!("[{}]({})", link.name, link.uri),
                };
                Some(json!({ "type": "text", "text": text }))
            }
            ContentBlock::Resource(resource) => match &resource.resource {
                EmbeddedResourceResource::TextResourceContents(contents) => Some(json!({
                    "type": "text",
                    "text": format!(
                        "<context ref=\"{}\">\n{}\n</context>",
                        file_path(&contents.uri).unwrap_or_else(|| contents.uri.clone()),
                        contents.text
                    ),
                })),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// Claude Code's own mention of a file: `@path`, quoted when the path has
/// whitespace.
pub(crate) fn mention(path: &str) -> String {
    if path.chars().any(char::is_whitespace) {
        format!("@\"{path}\"")
    } else {
        format!("@{path}")
    }
}

/// The answers to an AskUserQuestion call: for each question, the options
/// chosen and, when the user wrote an answer of their own, its text.
fn answered(input: &Value, answers: &[Vec<String>]) -> Value {
    let answers: Vec<Value> = choice_questions(input)
        .iter()
        .zip(answers)
        .map(|(question, given)| {
            let (chosen, written): (Vec<&String>, Vec<&String>) = given.iter().partition(|label| {
                question
                    .options
                    .iter()
                    .any(|option| &&option.label == label)
            });
            let mut answer = json!({ "question": question.question, "chosen": chosen });
            if !written.is_empty() {
                answer["text"] = json!(
                    written
                        .iter()
                        .map(|text| text.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            answer
        })
        .collect();
    json!({ "answers": answers })
}

/// The answers as lines of `question → answer`.
fn answer_lines(answers: &Value) -> String {
    answers["answers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|answer| {
            let mut given: Vec<String> = answer["chosen"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|label| label.as_str().map(str::to_string))
                .collect();
            if let Some(text) = answer["text"].as_str() {
                given.push(text.to_string());
            }
            format!(
                "{} → {}",
                answer["question"].as_str().unwrap_or_default(),
                given.join(", ")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The questions of an AskUserQuestion call.
fn choice_questions(input: &Value) -> Vec<ChoiceQuestion> {
    input["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|question| ChoiceQuestion {
            question: question["question"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            header: question["header"].as_str().map(str::to_string),
            options: question["options"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|option| ChoiceOption {
                    label: option["label"].as_str().unwrap_or_default().to_string(),
                    description: option["description"].as_str().map(str::to_string),
                })
                .collect(),
            multiple: question["multiSelect"] == true,
        })
        .collect()
}

/// The permission prompt tool's result for `answer`.
fn reply(call: &PermissionCall, answer: &Answer) -> Value {
    match answer {
        Answer::Selected { option } if option.starts_with("allow") => {
            json!({ "behavior": "allow", "updatedInput": call.input })
        }
        Answer::Chosen { answers } => {
            let mut input = call.input.clone();
            let mut chosen = serde_json::Map::new();
            for (question, labels) in choice_questions(&call.input).iter().zip(answers) {
                chosen.insert(question.question.clone(), json!(labels.join(", ")));
            }
            input["answers"] = Value::Object(chosen);
            json!({ "behavior": "allow", "updatedInput": input })
        }
        Answer::Cancelled | Answer::Form { .. } => {
            json!({ "behavior": "deny", "message": "The user dismissed the request." })
        }
        Answer::Selected { .. } => {
            json!({ "behavior": "deny", "message": "The user rejected this tool call." })
        }
    }
}

#[cfg(test)]
mod tests;
