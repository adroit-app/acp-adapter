//! Codex's app-server protocol, translated: what the app server says becomes
//! [`AgentEvent`]s, and [`AgentCommand`]s become what it is sent. No IO.
//!
//! The app server speaks JSON-RPC over stdio, one message a line, without
//! the `jsonrpc` member. A session is one thread: the translation
//! initializes the server, starts, resumes or forks the thread, and then runs each
//! prompt as a turn (`turn/start`). The prompt is taken once the server
//! answers `turn/start`, or says the turn started, whichever comes first;
//! `turn/completed` ends it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;

use crate::acp::v1::schema::{
    AvailableCommandsUpdate, CompactionStatus, CompactionUpdate, ContentBlock, ContentChunk,
    IdleStateUpdate, IdleStopReason, ImageContent, McpServer, MessageId, Meta, Plan, ResourceLink,
    RunningStateUpdate, SessionId, SessionUpdate, StateUpdate, StopReason, SubagentUpdate,
    ToolCall, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields, UsageUpdate,
};
use crate::acp::v1::schema::{SessionConfigOption, SessionConfigOptionValue};
use crate::adapter::{AgentCommand, AgentEvent, AskId, Doing, Ending, HistoryEntry, PromptId};
use crate::codex::options::{self, Options};
use serde_json::{Value, json};

use crate::acp::v1::schema::EmbeddedResourceResource;
use crate::claude::translate::mention;
use crate::codex::commands::{self, Run, Skill};
use crate::codex::{asks, auth, items, usage};
use crate::links::file_path;
use crate::usage::AccountUsage;

#[cfg(feature = "v2")]
mod background;
#[cfg(feature = "v2")]
use background::Ended;

/// A question's id, from the JSON-RPC id of the server request it answers.
fn ask_id(id: &Value) -> AskId {
    AskId(match id {
        Value::String(id) => format!("ask-{id}"),
        other => format!("ask-{other}"),
    })
}

/// How many items a page of a thread's history holds.
const HISTORY_PAGE: u64 = 200;

/// The name acp-adapter gives itself to the app server.
pub const CLIENT_NAME: &str = "acp-adapter";

/// What a session asks of its thread.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Start {
    pub cwd: PathBuf,
    pub model: Option<String>,
    /// The thread the session goes on with; a new thread starts without one.
    pub thread: Option<String>,
    /// Whether the session runs on a copy of `thread` (`thread/fork`)
    /// rather than on the thread itself, which is then left as it is.
    pub fork: bool,
    /// Whether the thread's history is read back, for the session to replay.
    pub replay: bool,
    /// MCP servers the client gave the session, added to Codex's own.
    pub mcp_servers: Vec<McpServer>,
    /// Whether the thread opens only once the app server says an account is
    /// signed in.
    pub check_sign_in: bool,
    /// The session's standing instructions, given as the thread's developer
    /// instructions, and with each prompt of a thread gone on with.
    pub instructions: Option<String>,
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
    pub history: Vec<HistoryEntry>,
    /// The ids of the prompts the history holds.
    pub prompts: Vec<PromptId>,
}

impl Thread {
    /// The updates the history tells, without the turns they fall in.
    pub fn updates(&self) -> impl Iterator<Item = (&SessionId, &SessionUpdate)> {
        self.history.iter().filter_map(|entry| match entry {
            HistoryEntry::Update { session, update } => Some((session, update.as_ref())),
            _ => None,
        })
    }

    fn said(&mut self, session: SessionId, update: SessionUpdate) {
        self.history.push(HistoryEntry::from((session, update)));
    }
}

/// Why the thread could not be opened.
#[derive(Clone, Debug, PartialEq)]
pub enum Refused {
    /// Codex has no thread by the id asked for.
    NoThread(String),
    /// Codex is not signed in.
    SignedOut(String),
    /// The app server refused to start; its reason.
    Failed(String),
}

#[derive(Debug)]
enum Call {
    Initialize,
    Account,
    Thread,
    /// A turn for this prompt.
    Turn(PromptId),
    /// This prompt, steered into the turn in flight.
    Steer(PromptId),
    Interrupt,
    Skills,
    /// A page of the thread's items, for its history.
    Items,
    ItemsRead {
        entry: Value,
        remaining: Vec<Value>,
        next: Option<String>,
    },
    /// The thread with its turns, for the history of a thread whose items
    /// cannot be listed.
    Read,
    /// A page of the models Codex offers.
    Models,
    /// The account's usage limits.
    RateLimits,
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
    launch_policy: super::launch_permissions::Policy,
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
    /// Whether the prompt being sent starts a turn of the model's, which
    /// Codex can be steered in, rather than a built-in operation.
    sending_steerable: bool,
    /// Whether the turn in flight can be steered.
    steerable: bool,
    /// Whether the turn in flight takes the prompts handed to it: Codex
    /// took it and named it.
    receptive: bool,
    /// The prompts handed to the turn in flight that Codex has not taken,
    /// in the order they were handed.
    handed: VecDeque<Handed>,
    /// The prompt still being steered that the session runs next, stopped
    /// before Codex answered the steer.
    stopping: Option<PromptId>,
    /// Whether the last turn ended needing a sign-in: the session holds what
    /// was handed until it sends a prompt again, so nothing handed starts.
    signed_out: bool,
    /// The prompt whose turn the translation started on its own, from those
    /// handed to the turn before, while that turn runs.
    by_itself: Option<PromptId>,
    /// Whether that turn is no longer the session's, its prompt withdrawn.
    unreported: bool,
    /// An interrupt waits for the id of the turn it stops.
    interrupting: bool,
    /// Agent messages whose text came as deltas, so the whole item does not
    /// repeat it.
    streamed: HashSet<String>,
    /// Reasoning items whose text came as deltas, with the summary part the
    /// last delta belonged to.
    thoughts: HashMap<String, Option<u64>>,
    /// v2: when each reasoning item running started.
    #[cfg(feature = "v2")]
    reasoning_started: HashMap<String, u64>,
    /// The thread's own reasoning item that the client was told runs.
    reasoning_item: Option<String>,
    tools: HashMap<String, Tool>,
    compactions: HashMap<String, (SessionId, u64)>,
    /// The subagents' threads, with the state each was last told in.
    children: HashMap<String, Option<SubagentState>>,
    /// When each subagent started running.
    child_started: HashMap<String, u64>,
    /// The thread's latest token usage, told when the turn ends.
    usage: Option<Value>,
    /// The tokens the turn in flight spent reasoning so far.
    reasoning: u64,
    /// The tokens of each kind the turn in flight spent so far, by Codex's
    /// name for the kind.
    #[cfg(feature = "turn-usage")]
    spent: HashMap<&'static str, u64>,
    /// The time, in milliseconds since the epoch, for an item Codex did not
    /// stamp.
    clock: fn() -> u64,
    /// The server requests the user is asked, by the question's id.
    asks: HashMap<AskId, Ask>,
    /// The skills Codex listed, offered as commands.
    skills: Vec<Skill>,
    /// The history read back so far, while the thread opens.
    history: Thread,
    /// The turn the listed history is in, and when its latest item ended.
    listed_turn: Option<(String, Option<u64>)>,
    /// The thread's model and reasoning effort.
    options: Options,
    /// The models listed so far, while Codex lists them page by page.
    listing: Vec<options::Model>,
    options_ready: bool,
    /// The model and the effort the client chose, which each turn started
    /// from then on sets.
    chosen_model: Option<String>,
    chosen_effort: Option<String>,
    /// Which login the session's Codex runs under, as its usage limits name
    /// it.
    account: Option<String>,
    /// Whether the usage limits are being read.
    reading_limits: bool,
    /// What Codex runs outside the session's turns.
    #[cfg(feature = "v2")]
    background: background::Background,
}

#[derive(Debug)]
struct Tool {
    session: SessionId,
    /// When the call started, in milliseconds since the epoch.
    started: u64,
    title: String,
    item: Value,
    output: String,
}

/// A prompt handed to the turn in flight.
#[derive(Debug)]
struct Handed {
    id: PromptId,
    prompt: Vec<ContentBlock>,
    context: Vec<String>,
    /// Whether it is being steered into the turn; otherwise it waits for the
    /// turn to end, and runs as the next.
    steering: bool,
}

/// A server request waiting on the user's answer.
#[derive(Debug)]
struct Ask {
    id: Value,
    method: String,
    params: Value,
}

/// A subagent's state as its client is told it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum SubagentState {
    Running,
    Done,
    Stopped,
}

/// Milliseconds since the epoch, now.
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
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
    pub(super) fn set_launch_policy(&mut self, policy: super::launch_permissions::Policy) {
        self.launch_policy = policy;
    }
    pub fn new(start: Start) -> Self {
        Self::with_clock(start, now)
    }

    /// A translation that reads the time from `clock` when an item has no
    /// time of its own.
    pub fn with_clock(start: Start, clock: fn() -> u64) -> Self {
        Self {
            launch_policy: super::launch_permissions::Policy::default(),
            session: SessionId::new(start.thread.clone().unwrap_or_default()),
            start,
            phase: Phase::Opening,
            thread: None,
            next: 0,
            calls: HashMap::new(),
            sending: None,
            turn: None,
            in_turn: false,
            sending_steerable: false,
            steerable: false,
            receptive: false,
            handed: VecDeque::new(),
            stopping: None,
            signed_out: false,
            by_itself: None,
            unreported: false,
            interrupting: false,
            streamed: HashSet::new(),
            thoughts: HashMap::new(),
            #[cfg(feature = "v2")]
            reasoning_started: HashMap::new(),
            reasoning_item: None,
            tools: HashMap::new(),
            compactions: HashMap::new(),
            children: HashMap::new(),
            child_started: HashMap::new(),
            usage: None,
            reasoning: 0,
            #[cfg(feature = "turn-usage")]
            spent: HashMap::new(),
            clock,
            asks: HashMap::new(),
            skills: Vec::new(),
            history: Thread::default(),
            listed_turn: None,
            options: Options::default(),
            listing: Vec::new(),
            options_ready: false,
            chosen_model: None,
            chosen_effort: None,
            account: None,
            reading_limits: false,
            #[cfg(feature = "v2")]
            background: background::Background::default(),
        }
    }

    /// The session's config options as they now stand: the thread's model
    /// and reasoning effort.
    pub fn config_options(&self) -> Vec<SessionConfigOption> {
        self.options.offered()
    }

    /// Whether the native model catalog finished loading for setup.
    pub fn options_ready(&self) -> bool {
        self.options_ready
    }

    fn models_request(&mut self, cursor: Option<String>) -> Value {
        self.request(Call::Models, "model/list", json!({ "cursor": cursor }))
    }

    /// Sets the model and effort the client chose on a turn's parameters:
    /// `turn/start` takes them for that turn and the turns after it.
    fn chosen(&self, mut params: Value) -> Value {
        if let Some(model) = &self.chosen_model {
            params["model"] = json!(model);
        }
        if let Some(effort) = &self.chosen_effort {
            params["effort"] = json!(effort);
        }
        params
    }

    /// The login the session's Codex runs under, which the usage limits it
    /// tells are of ([`crate::codex::usage::account`]).
    pub fn set_account(&mut self, account: Option<String>) {
        self.account = account;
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

    fn skills_request(&mut self, reload: bool) -> Value {
        let params = json!({ "cwds": [self.start.cwd], "forceReload": reload });
        self.request(Call::Skills, "skills/list", params)
    }

    fn items_request(&mut self, cursor: Option<String>) -> Value {
        let params = json!({
            "threadId": self.thread,
            "cursor": cursor,
            "limit": HISTORY_PAGE,
            "sortDirection": "asc",
        });
        self.request(Call::Items, "thread/items/list", params)
    }

    /// The thread is open, with its history read when it was asked for.
    fn ready(&mut self, step: &mut Step) {
        let Some(id) = self.thread.clone() else {
            return;
        };
        let history = std::mem::take(&mut self.history);
        // What replaying left behind is not the live session's.
        self.tools.clear();
        self.streamed.clear();
        self.thoughts.clear();
        #[cfg(feature = "v2")]
        self.reasoning_started.clear();
        step.opened = Some(Ok(Thread { id, ..history }));
        let skills = self.skills_request(false);
        step.send.push(skills);
        let models = self.models_request(None);
        step.send.push(models);
        #[cfg(feature = "v2")]
        {
            self.forget_replayed();
            self.read_background(step);
        }
    }

    /// One item of the thread's history, told as it was live: started at
    /// `started` and ended at `ended`.
    fn replay(&mut self, item: &Value, started: Option<u64>, ended: Option<u64>) {
        let session = self.session.clone();
        let mut step = Step::default();
        if item["type"] == "agentMessage" && item["delivery"] == "async" {
            if let Some(text) = item["text"].as_str() {
                let id = item["id"].as_str().unwrap_or_default();
                self.history.said(session, message_chunk(id, text));
            }
            return;
        }
        if item["type"] == "userMessage" {
            let id = item["clientId"]
                .as_str()
                .or(item["id"].as_str())
                .unwrap_or_default()
                .to_string();
            if let Some(client) = item["clientId"].as_str() {
                self.history.prompts.push(PromptId(client.to_string()));
            }
            for part in item["content"].as_array().into_iter().flatten() {
                let block = match part["type"].as_str() {
                    Some("text") => part["text"]
                        .as_str()
                        .map(|text| ContentBlock::from(text.to_string())),
                    Some("image") => part["url"].as_str().map(|url| {
                        let inline = url
                            .strip_prefix("data:")
                            .and_then(|data| data.split_once(";base64,"));
                        let (mime, data) = inline.unwrap_or(("image/png", ""));
                        ContentBlock::Image(ImageContent::new(data, mime).uri(url.to_string()))
                    }),
                    Some("localImage") => part["path"].as_str().map(|path| {
                        ContentBlock::ResourceLink(ResourceLink::new(
                            "Image",
                            items::file_uri(path),
                        ))
                    }),
                    Some("mention") => part["path"].as_str().map(|path| {
                        ContentBlock::from(format!(
                            "[{}]({path})",
                            part["name"].as_str().unwrap_or(path)
                        ))
                    }),
                    Some("skill") => part["name"]
                        .as_str()
                        .map(|name| ContentBlock::from(format!("${name}"))),
                    _ => None,
                };
                if let Some(block) = block {
                    let chunk = ContentChunk::new(block).message_id(MessageId::new(id.as_str()));
                    self.history
                        .said(session.clone(), SessionUpdate::UserMessageChunk(chunk));
                }
            }
            #[cfg(feature = "v2")]
            if let Some(at) = started {
                self.history
                    .history
                    .push(HistoryEntry::user_message_taken(session, &id, at));
            }
            return;
        }
        let started = started.unwrap_or_else(self.clock);
        self.item_started(session.clone(), item, started, &mut step);
        if item["status"] != "inProgress" {
            self.item_completed(session, item, ended.unwrap_or(started), &mut step);
        }
        for event in step.events {
            match event {
                AgentEvent::Update { session, update } => self.history.said(session, update),
                #[cfg(feature = "v2")]
                AgentEvent::V2Update { session, update } => {
                    self.history.history.push(HistoryEntry::V2Update {
                        session,
                        update: Box::new(update),
                    });
                }
                _ => {}
            }
        }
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
                "capabilities": { "experimentalApi": true },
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
            AgentCommand::Prompt {
                id,
                prompt,
                context,
            }
            | AgentCommand::Deliver {
                id,
                prompt,
                context,
                ..
            } => {
                if self.phase == Phase::Gone {
                    step.events.push(AgentEvent::TurnFailed {
                        error: "Codex's app server has ended".into(),
                    });
                    return step;
                }
                if self.in_turn || self.sending.is_some() {
                    self.hand(id, prompt, context, &mut step);
                } else {
                    self.signed_out = false;
                    self.by_itself = None;
                    self.start_turn(id, prompt, context, &mut step);
                }
            }
            AgentCommand::Interrupt => {
                #[cfg(feature = "v2")]
                if let Some(turn) = self.unasked_turn() {
                    let params = json!({ "threadId": self.thread, "turnId": turn });
                    let request = self.request(Call::Interrupt, "turn/interrupt", params);
                    step.send.push(request);
                }
                if self.sending.is_none() && !self.in_turn {
                    // The session runs the first prompt handed to the turn
                    // that ended; still being steered, it is not started.
                    self.stopping = self
                        .handed
                        .front()
                        .filter(|handed| handed.steering)
                        .map(|handed| handed.id.clone());
                    return step;
                }
                self.interrupting = true;
                self.interrupt(&mut step);
            }
            // A prompt already steered stays with Codex, which takes no steer
            // back; its turn being stopped, Codex runs it no further.
            AgentCommand::Withdraw { ids } => {
                for id in &ids {
                    let recalled = self
                        .handed
                        .iter()
                        .any(|handed| handed.id == *id && !handed.steering);
                    step.events.push(AgentEvent::Recalled {
                        id: id.clone(),
                        recalled,
                    });
                }
                self.handed.retain(|handed| !ids.contains(&handed.id));
                // Started as the next turn before the withdrawal came: the
                // session no longer waits on it, so it is stopped and nothing
                // of its end is told.
                if self.by_itself.as_ref().is_some_and(|id| ids.contains(id)) {
                    self.unreported = true;
                    self.interrupting = true;
                    self.interrupt(&mut step);
                }
            }
            AgentCommand::SetConfigOption {
                change,
                config,
                value,
            } => {
                if self.phase == Phase::Gone {
                    step.events.push(AgentEvent::ConfigRefused {
                        change,
                        error: "Codex's app server has ended".into(),
                    });
                    return step;
                }
                // The session refuses an option Codex's session does not
                // offer, and a value its selects do not list, before asking.
                let SessionConfigOptionValue::ValueId { value } = value else {
                    return step;
                };
                let value = value.0.to_string();
                match config.0.as_ref() {
                    options::MODEL => {
                        match self.options.choose_model(&value) {
                            options::EffortAfter::Kept => {}
                            options::EffortAfter::Moved(effort) => {
                                self.chosen_effort = Some(effort);
                            }
                            options::EffortAfter::Dropped => self.chosen_effort = None,
                        }
                        self.chosen_model = Some(value);
                    }
                    options::THOUGHT_LEVEL => {
                        self.options.choose_effort(&value);
                        self.chosen_effort = Some(value);
                    }
                    _ => return step,
                }
                // Nothing reaches Codex until the next turn starts, which
                // sets them.
                step.events.push(AgentEvent::ConfigOptions {
                    options: self.options.offered(),
                    change: Some(change),
                });
            }
            // It does not tell what fills its context, so it is not asked.
            AgentCommand::ReadContext { .. } => {}
            // Its MCP servers are not managed, so it is not asked for them.
            AgentCommand::Mcp { .. } => {}
            AgentCommand::Answer { ask, answer } => {
                // A request Codex withdrew, or one of an ended server, has
                // no one waiting on its answer.
                if let Some(asked) = self.asks.remove(&ask) {
                    let result = asks::reply(&asked.method, &asked.params, &answer);
                    step.send.push(json!({ "id": asked.id, "result": result }));
                }
            }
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
        let ended_something = self.phase == Phase::Open || self.in_turn || self.sending.is_some();
        self.phase = Phase::Gone;
        #[cfg(feature = "v2")]
        self.lose_background(self.in_turn || self.sending.is_some(), &mut step);
        self.stop_reasoning(&mut step);
        let now = (self.clock)();
        for (id, (session, started)) in self.compactions.drain() {
            step.events.push(update(
                session,
                SessionUpdate::CompactionUpdate(
                    CompactionUpdate::new(id, CompactionStatus::Cancelled)
                        .meta(timing(started, Some(now))),
                ),
            ));
        }
        self.calls.clear();
        self.asks.clear();
        self.sending = None;
        self.turn = None;
        self.in_turn = false;
        self.steerable = false;
        self.receptive = false;
        // The session holds them again, to send to the next app server.
        self.handed.clear();
        self.stopping = None;
        self.by_itself = None;
        self.unreported = false;
        self.interrupting = false;
        if ended_something {
            step.events.push(AgentEvent::Exited);
        }
        step
    }

    /// The input `prompt` gives a turn of the model's, or the method and
    /// parameters of the built-in operation it runs instead.
    fn turn_input(&self, prompt: &[ContentBlock]) -> Result<Vec<Value>, (&'static str, Value)> {
        match commands::run(prompt, &self.skills) {
            Run::Turn => Ok(input(prompt)),
            Run::Skill { skill, rest } => {
                // Codex's composer names a skill as `$name` in the text
                // beside the skill itself.
                let mut given = vec![text_input(format!("${} {rest}", skill.name).trim_end())];
                given.push(json!({ "type": "skill", "name": skill.name, "path": skill.path }));
                given.extend(input(&prompt[1..]));
                Ok(given)
            }
            Run::Compact => Err(("thread/compact/start", json!({ "threadId": self.thread }))),
            Run::Review(target) => Err((
                "review/start",
                json!({ "threadId": self.thread, "target": target, "delivery": "inline" }),
            )),
        }
    }

    /// Runs `prompt` as a turn of its own.
    fn start_turn(
        &mut self,
        id: PromptId,
        prompt: Vec<ContentBlock>,
        context: Vec<String>,
        step: &mut Step,
    ) {
        let (method, params, steerable) = match self.turn_input(&prompt) {
            Ok(input) => {
                let mut params = self.chosen(json!({
                    "threadId": self.thread,
                    "input": input,
                    "clientUserMessageId": id.0,
                }));
                self.give_context(&mut params, &id, &context);
                ("turn/start", params, true)
            }
            Err((method, params)) => (method, params, false),
        };
        #[cfg(feature = "v2")]
        self.forget_reading();
        self.sending = Some(id.clone());
        self.sending_steerable = steerable;
        let request = self.request(Call::Turn(id), method, params);
        step.send.push(request);
    }

    /// Takes `prompt`, handed while a turn runs, into that turn when Codex
    /// can be steered with it; otherwise it runs once the turn ends.
    fn hand(
        &mut self,
        id: PromptId,
        prompt: Vec<ContentBlock>,
        context: Vec<String>,
        step: &mut Step,
    ) {
        self.handed.push_back(Handed {
            id,
            prompt,
            context,
            steering: false,
        });
        self.steer(step);
    }

    /// Steers the turn in flight with the prompts handed to it, from the
    /// first not yet steered, until one Codex cannot be steered with: that
    /// one, and every one after it, wait for the turn to end, in order.
    fn steer(&mut self, step: &mut Step) {
        let Some(turn) = self.turn.clone().filter(|_| self.in_turn && self.steerable) else {
            return;
        };
        for index in 0..self.handed.len() {
            if self.handed[index].steering {
                continue;
            }
            let Ok(input) = self.turn_input(&self.handed[index].prompt) else {
                break;
            };
            let id = self.handed[index].id.clone();
            self.handed[index].steering = true;
            let mut params = json!({
                "threadId": self.thread,
                "expectedTurnId": turn,
                "input": input,
                "clientUserMessageId": id.0,
            });
            self.give_context(&mut params, &id, &self.handed[index].context);
            let request = self.request(Call::Steer(id), "turn/steer", params);
            step.send.push(request);
        }
    }

    /// Gives Codex `context` with the input `params` send, as application
    /// context: Codex tells it the model as a developer message, which its
    /// thread never shows as the user's.
    ///
    /// Codex keeps the context a thread was last given, across a resume too,
    /// and tells the model only what changed under a key. So each item is
    /// keyed by the prompt it came with, which no earlier prompt shares even
    /// across a resume, and padded so Codex, ordering by key, keeps the order
    /// it was given in; and every prompt without context clears it, since
    /// the adapter cannot know what Codex kept.
    ///
    /// A thread gone on with is given its standing instructions the same way:
    /// Codex tells the model a thread's developer instructions only as the
    /// thread starts or is compacted, not those it is resumed or forked with.
    /// Their key stays the same, so the model is told them only when they
    /// changed.
    fn give_context(&self, params: &mut Value, prompt: &PromptId, context: &[String]) {
        let mut given: serde_json::Map<_, _> = context
            .iter()
            .enumerate()
            .map(|(index, item)| {
                (
                    format!("context_{}_{index:010}", prompt.0),
                    json!({ "kind": "application", "value": item }),
                )
            })
            .collect();
        if let Some(instructions) = &self.start.instructions
            && self.start.thread.is_some()
        {
            let value = format!(
                "These standing instructions replace any given earlier in this conversation.\n\n{instructions}"
            );
            given.insert(
                "standing_instructions".into(),
                json!({ "kind": "application", "value": value }),
            );
        }
        params["additionalContext"] = Value::Object(given);
    }

    /// Codex took `id`, steered into the turn in flight.
    fn steered(&mut self, id: &str, step: &mut Step) {
        let Some(index) = self
            .handed
            .iter()
            .position(|handed| handed.steering && handed.id.0 == id)
        else {
            return;
        };
        if let Some(handed) = self.handed.remove(index) {
            step.events.push(AgentEvent::Taken { id: handed.id });
        }
    }

    /// Steers the turn in flight with the prompts already handed to it, once
    /// Codex took it and named it.
    fn open(&mut self, step: &mut Step) {
        if self.receptive
            || self.unreported
            || !self.in_turn
            || !self.steerable
            || self.turn.is_none()
        {
            return;
        }
        self.receptive = true;
        self.steer(step);
    }

    /// Runs the first prompt left for the next turn, once no turn runs and
    /// none handed before it is still being steered.
    fn next_turn(&mut self, step: &mut Step) {
        if self.in_turn || self.sending.is_some() || self.signed_out || self.phase == Phase::Gone {
            return;
        }
        if self.handed.front().is_some_and(|handed| !handed.steering)
            && let Some(handed) = self.handed.pop_front()
        {
            self.by_itself = Some(handed.id.clone());
            self.start_turn(handed.id, handed.prompt, handed.context, step);
        }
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
        self.launch_policy.apply(&mut params);
        if let Some(model) = &self.start.model {
            params["model"] = json!(model);
        }
        if let Some(instructions) = &self.start.instructions {
            params["developerInstructions"] = json!(instructions);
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
                let method = if self.start.fork {
                    "thread/fork"
                } else {
                    "thread/resume"
                };
                self.request(Call::Thread, method, params)
            }
            None => self.request(Call::Thread, "thread/start", params),
        }
    }

    fn response(&mut self, message: &Value, step: &mut Step) {
        #[cfg(feature = "v2")]
        if let Some(read) = background::read_id(message) {
            return self.listed(read, message, step);
        }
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
                    let request = if self.start.check_sign_in {
                        let params = json!({ "refreshToken": false });
                        self.request(Call::Account, "account/read", params)
                    } else {
                        self.thread_request()
                    };
                    step.send.push(request);
                }
            },
            Call::Account => {
                if error.is_none() && auth::signed_out(result) {
                    step.opened = Some(Err(Refused::SignedOut(
                        "Codex is not signed in".to_string(),
                    )));
                } else {
                    // An answer that cannot be read leaves the turn to tell.
                    let request = self.thread_request();
                    step.send.push(request);
                }
            }
            Call::Thread => match (error, result["thread"]["id"].as_str()) {
                (None, Some(id)) => {
                    self.thread = Some(id.to_string());
                    self.session = SessionId::new(id);
                    self.options
                        .opened(result["model"].as_str(), result["reasoningEffort"].as_str());
                    if let Some(name) = result["thread"]["name"]
                        .as_str()
                        .filter(|name| !name.is_empty())
                    {
                        // Told once the session is open.
                        step.events.push(AgentEvent::Titled {
                            title: name.to_string(),
                            by_user: false,
                        });
                    }
                    self.phase = Phase::Open;
                    if self.start.replay {
                        let request = self.items_request(None);
                        step.send.push(request);
                    } else {
                        self.ready(step);
                    }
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
                        #[cfg(feature = "v2")]
                        if self.hold(Ended::Refused(error.clone()), step) {
                            return;
                        }
                        self.turn_refused(error, step);
                        #[cfg(feature = "v2")]
                        self.read_background(step);
                    }
                }
                // A response for a prompt no longer being sent, as when its
                // turn already started and ended, says nothing of the next.
                None if self.sending.as_ref() == Some(&id) => {
                    if let Some(turn) = result["turn"]["id"].as_str() {
                        self.turn = Some(turn.to_string());
                    }
                    self.taken(step);
                    #[cfg(feature = "v2")]
                    if let Some(turn) = self.taken_into_ended(&result["turn"]) {
                        return self.turn_completed(&turn, step);
                    }
                    self.open(step);
                    self.interrupt(step);
                }
                None => {}
            },
            Call::Steer(id) => match error {
                None => self.steered(id.0.as_ref(), step),
                Some(error) => {
                    tracing::debug!(%error, "Codex refused a steer; the prompt runs once the turn ends");
                    if self.stopping.as_ref() == Some(&id) {
                        self.stopping = None;
                        self.handed.retain(|handed| handed.id != id);
                        step.events.push(AgentEvent::TurnEnded {
                            stop: StopReason::Cancelled,
                        });
                        return;
                    }
                    let Some(handed) = self.handed.iter_mut().find(|handed| handed.id == id) else {
                        return;
                    };
                    handed.steering = false;
                    // What else is handed waits with it, in order.
                    self.steerable = false;
                    self.receptive = false;
                    self.next_turn(step);
                }
            },
            Call::Items => match error {
                None => {
                    let entries = result["data"].as_array().cloned().unwrap_or_default();
                    let next = result["nextCursor"].as_str().map(str::to_string);
                    self.history_entries(entries, next, step);
                }
                Some(error) => {
                    tracing::debug!(%error, "Codex did not list the thread's items; reading its turns");
                    self.history = Thread::default();
                    self.listed_turn = None;
                    let params = json!({ "threadId": self.thread, "includeTurns": true });
                    let request = self.request(Call::Read, "thread/read", params);
                    step.send.push(request);
                }
            },
            Call::ItemsRead {
                mut entry,
                remaining,
                next,
            } => {
                let full = result["data"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|full| full["item"]["id"] == entry["item"]["id"]);
                if error.is_some() || full.is_none_or(|full| full["outputDeferred"] == true) {
                    step.opened = Some(Err(Refused::Failed(
                        "Codex could not read deferred history output".into(),
                    )));
                    return;
                }
                entry["item"] = full.unwrap()["item"].clone();
                self.replay_entry(&entry);
                self.history_entries(remaining, next, step);
            }
            Call::Read => {
                if let Some(error) = error {
                    step.opened = Some(Err(Refused::Failed(format!(
                        "Codex could not read the thread's history: {error}"
                    ))));
                    return;
                }
                for turn in result["thread"]["turns"].as_array().into_iter().flatten() {
                    // Turns stamp themselves in seconds; their items are not.
                    let started = turn["startedAt"].as_u64().map(|at| at * 1000);
                    let completed = turn["completedAt"].as_u64().map(|at| at * 1000);
                    let ended = completed.or(started);
                    self.history
                        .history
                        .push(HistoryEntry::TurnBegan { at: started });
                    for item in turn["items"].as_array().into_iter().flatten() {
                        self.replay(item, started, ended);
                    }
                    if turn["status"] != "inProgress" {
                        self.history.history.push(HistoryEntry::TurnEnded {
                            ending: Some(ending(turn)),
                            at: completed,
                        });
                    }
                }
                self.ready(step);
            }
            Call::Skills => {
                if error.is_none() {
                    self.skills = commands::skills(result);
                    let offered = AvailableCommandsUpdate::new(commands::available(&self.skills));
                    step.events.push(update(
                        self.session.clone(),
                        SessionUpdate::AvailableCommandsUpdate(offered),
                    ));
                }
            }
            Call::RateLimits => {
                self.reading_limits = false;
                match error {
                    None => step.events.push(AgentEvent::UsageLimits(AccountUsage {
                        agent: "codex".into(),
                        account: self.account.clone(),
                        limits: usage::limits(result),
                    })),
                    Some(error) => {
                        tracing::debug!(%error, "Codex did not read its usage limits");
                    }
                }
            }
            Call::Interrupt => {
                if let Some(error) = error {
                    tracing::debug!(%error, "Codex refused an interrupt");
                }
            }
            Call::Models => {
                if let Some(error) = error {
                    // The session keeps offering the model the thread has.
                    tracing::debug!(%error, "Codex did not list its models");
                    self.listing.clear();
                    self.options_ready = true;
                    return;
                }
                self.listing.extend(options::page(result));
                if let Some(cursor) = result["nextCursor"].as_str() {
                    let request = self.models_request(Some(cursor.to_string()));
                    step.send.push(request);
                    return;
                }
                self.options_ready = true;
                let before = self.options.offered();
                self.options.listed(std::mem::take(&mut self.listing));
                let options = self.options.offered();
                if options != before {
                    step.events.push(AgentEvent::ConfigOptions {
                        options,
                        change: None,
                    });
                }
            }
        }
    }

    fn replay_entry(&mut self, entry: &Value) {
        let started = entry["startedAtMs"].as_u64();
        let ended = entry["completedAtMs"].as_u64().or(started);
        if let Some(turn) = entry["turnId"].as_str()
            && self
                .listed_turn
                .as_ref()
                .is_none_or(|(listed, _)| listed != turn)
        {
            self.end_listed_turn();
            self.history
                .history
                .push(HistoryEntry::TurnBegan { at: started });
            self.listed_turn = Some((turn.to_string(), None));
        }
        if let Some((_, last)) = &mut self.listed_turn {
            *last = ended.or(*last);
        }
        self.replay(&entry["item"], started, ended);
    }

    /// Ends the turn the listed history is in, where its latest item ended:
    /// the items do not say how it ended.
    fn end_listed_turn(&mut self) {
        if let Some((_, at)) = self.listed_turn.take() {
            self.history
                .history
                .push(HistoryEntry::TurnEnded { ending: None, at });
        }
    }

    fn history_entries(&mut self, entries: Vec<Value>, next: Option<String>, step: &mut Step) {
        let mut entries = entries.into_iter();
        while let Some(entry) = entries.next() {
            if entry["outputDeferred"] == true {
                let params = json!({ "threadId": self.thread, "turnId": entry["turnId"], "itemIds": [entry["item"]["id"]] });
                let request = self.request(
                    Call::ItemsRead {
                        entry,
                        remaining: entries.collect(),
                        next,
                    },
                    "thread/items/read",
                    params,
                );
                step.send.push(request);
                return;
            }
            self.replay_entry(&entry);
        }
        if let Some(cursor) = next {
            let request = self.items_request(Some(cursor));
            step.send.push(request);
        } else {
            self.end_listed_turn();
            self.ready(step);
        }
    }

    /// The prompt sent is now part of the conversation.
    fn taken(&mut self, step: &mut Step) {
        if let Some(id) = self.sending.take() {
            self.in_turn = true;
            #[cfg(feature = "v2")]
            self.asked(step);
            self.steerable = self.sending_steerable;
            self.reasoning = 0;
            #[cfg(feature = "turn-usage")]
            self.spent.clear();
            if !self.unreported {
                step.events.push(AgentEvent::Taken { id });
            }
        }
    }

    /// The session a notification belongs to: the session itself for its
    /// own thread, a subagent's child session for the subagent's thread.
    fn session_of(&self, params: &Value) -> Option<SessionId> {
        let thread = params["threadId"].as_str()?;
        if Some(thread) == self.thread.as_deref() {
            Some(self.session.clone())
        } else if self.children.contains_key(thread) {
            Some(SessionId::new(thread))
        } else {
            None
        }
    }

    /// Tells when the thread's own reasoning items start and end; what comes
    /// after one ends it too, for one Codex cut off.
    fn follow_reasoning(&mut self, method: &str, params: &Value, step: &mut Step) {
        let item = &params["item"];
        let id = item["id"].as_str();
        match method {
            "item/started" if item["type"] == "reasoning" => {
                self.reasoning_item = id.map(str::to_string);
                step.events.push(AgentEvent::Doing(Some(Doing::Thinking {
                    started_at: params["startedAtMs"].as_u64().unwrap_or_else(self.clock),
                    tokens: None,
                })));
            }
            "item/completed" if id != self.reasoning_item.as_deref() => {}
            "item/started" | "item/completed" | "item/agentMessage/delta" | "turn/completed" => {
                self.stop_reasoning(step);
            }
            _ => {}
        }
    }

    fn stop_reasoning(&mut self, step: &mut Step) {
        if self.reasoning_item.take().is_some() {
            step.events.push(AgentEvent::Doing(None));
        }
    }

    fn notification(&mut self, method: &str, params: &Value, step: &mut Step) {
        if method == "skills/changed" {
            let skills = self.skills_request(true);
            step.send.push(skills);
            return;
        }
        if method == usage::UPDATED {
            // The update may tell only the limits that moved; all of them
            // are read.
            if !self.reading_limits {
                self.reading_limits = true;
                let read = self.request(Call::RateLimits, usage::METHOD, Value::Null);
                step.send.push(read);
            }
            return;
        }
        let Some(session) = self.session_of(params) else {
            return;
        };
        let own = session == self.session;
        if own {
            self.follow_reasoning(method, params, step);
        }
        match method {
            "turn/started" if own => {
                #[cfg(feature = "v2")]
                if self.unasked_started(params["turn"]["id"].as_str(), step) {
                    return;
                }
                if let Some(turn) = params["turn"]["id"].as_str() {
                    self.turn = Some(turn.to_string());
                }
                self.taken(step);
                self.open(step);
                self.interrupt(step);
            }
            "item/started" if own && params["item"]["type"] == "userMessage" => {
                if let Some(id) = params["item"]["clientId"].as_str() {
                    self.steered(id, step);
                }
            }
            "turn/completed" if own => self.turn_completed(&params["turn"], step),
            "turn/started" => {
                let at = turn_time(&params["turn"]["startedAt"]).unwrap_or_else(self.clock);
                self.subagent(session.0.as_ref(), SubagentState::Running, at, step);
                #[cfg(feature = "v2")]
                {
                    self.subagent_runs(session.0.as_ref(), true);
                    self.background_changed(step);
                }
            }
            "turn/completed" => {
                let state = match params["turn"]["status"].as_str() {
                    Some("completed") => SubagentState::Done,
                    _ => SubagentState::Stopped,
                };
                let at = turn_time(&params["turn"]["completedAt"]).unwrap_or_else(self.clock);
                self.subagent(session.0.as_ref(), state, at, step);
                #[cfg(feature = "v2")]
                {
                    self.subagent_runs(session.0.as_ref(), false);
                    self.background_changed(step);
                }
            }
            "thread/name/updated" if own => {
                if let Some(name) = params["threadName"]
                    .as_str()
                    .filter(|name| !name.is_empty())
                {
                    step.events.push(AgentEvent::Titled {
                        title: name.to_string(),
                        by_user: false,
                    });
                }
            }
            "thread/tokenUsage/updated" if own => {
                let usage = &params["tokenUsage"];
                // The thread's total grows by what each request spent; the
                // first update known counts its own request.
                let grown = |key: &str| {
                    let count = |usage: &Value, of: &str| usage[of][key].as_u64().unwrap_or(0);
                    match &self.usage {
                        Some(before) => {
                            count(usage, "total").saturating_sub(count(before, "total"))
                        }
                        None => count(usage, "last"),
                    }
                };
                let in_turn = self.in_turn || self.sending.is_some();
                if in_turn {
                    self.reasoning += grown("reasoningOutputTokens");
                    // Codex fills the total to the window when the context
                    // overflows: no request spent that.
                    #[cfg(feature = "turn-usage")]
                    if usage["total"]["inputTokens"] != 0 || usage["total"]["outputTokens"] != 0 {
                        for kind in [
                            "totalTokens",
                            "inputTokens",
                            "cachedInputTokens",
                            "cacheWriteInputTokens",
                            "outputTokens",
                            "reasoningOutputTokens",
                        ]
                        .into_iter()
                        .filter(|kind| usage["last"][kind].is_u64())
                        {
                            let grown = grown(kind);
                            *self.spent.entry(kind).or_default() += grown;
                        }
                    }
                }
                self.usage = Some(usage.clone());
                if in_turn {
                    step.events.extend(self.usage());
                }
            }
            "turn/plan/updated" => {
                let plan = Plan::new(items::plan(&params["plan"]));
                step.events.push(update(session, SessionUpdate::Plan(plan)));
            }
            "item/agentMessage/delta" => {
                let (Some(item), Some(delta)) =
                    (params["itemId"].as_str(), params["delta"].as_str())
                else {
                    return;
                };
                self.streamed.insert(item.to_string());
                if !delta.is_empty() {
                    step.events
                        .push(update(session, message_chunk(item, delta)));
                }
            }
            "item/commandExecution/outputDelta" => {
                let (Some(id), Some(delta)) = (params["itemId"].as_str(), params["delta"].as_str())
                else {
                    return;
                };
                if let Some(tool) = self.tools.get_mut(id) {
                    tool.output.push_str(delta);
                    let mut item = tool.item.clone();
                    item["aggregatedOutput"] = json!(tool.output);
                    let fields = ToolCallUpdateFields::new().content(items::ended(&item).content);
                    step.events.push(update(
                        session,
                        SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(id.to_string(), fields)),
                    ));
                }
            }
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                let (Some(item), Some(delta)) =
                    (params["itemId"].as_str(), params["delta"].as_str())
                else {
                    return;
                };
                let part = params["summaryIndex"]
                    .as_u64()
                    .or(params["contentIndex"].as_u64());
                #[cfg(feature = "v2")]
                if !self.thoughts.contains_key(item) {
                    let started = self.reasoning_started.get(item).copied();
                    step.events.push(AgentEvent::thought_times(
                        session.clone(),
                        item,
                        started,
                        None,
                    ));
                }
                // A new summary part is a new paragraph.
                let text = match self.thoughts.insert(item.to_string(), part) {
                    Some(previous) if previous != part => format!("\n\n{delta}"),
                    _ => delta.to_string(),
                };
                if !text.is_empty() {
                    step.events
                        .push(update(session, thought_chunk(item, &text)));
                }
            }
            "serverRequest/resolved" => {
                // A request still open was settled by Codex itself, as when
                // its turn ended, not by the answer given.
                let ask = ask_id(&params["requestId"]);
                if self.asks.remove(&ask).is_some() {
                    step.events.push(AgentEvent::Withdrawn { ask });
                }
            }
            "item/started" => {
                let at = params["startedAtMs"].as_u64().unwrap_or_else(self.clock);
                self.item_started(session, &params["item"], at, step);
            }
            "item/completed" => {
                let at = params["completedAtMs"].as_u64().unwrap_or_else(self.clock);
                self.item_completed(session, &params["item"], at, step);
                #[cfg(feature = "v2")]
                if matches!(
                    params["item"]["type"].as_str(),
                    Some("commandExecution" | "subAgentActivity" | "collabAgentToolCall")
                ) {
                    self.background_changed(step);
                }
            }
            _ => {}
        }
    }

    fn item_started(&mut self, session: SessionId, item: &Value, at: u64, step: &mut Step) {
        let Some(id) = item["id"].as_str() else {
            return;
        };
        #[cfg(feature = "v2")]
        if item["type"] == "reasoning" {
            self.reasoning_started.insert(id.to_string(), at);
        }
        if item["type"] == "contextCompaction" {
            if !self.compactions.contains_key(id) {
                self.compactions
                    .insert(id.to_string(), (session.clone(), at));
                step.events.push(update(
                    session,
                    SessionUpdate::CompactionUpdate(
                        CompactionUpdate::new(id.to_string(), CompactionStatus::InProgress)
                            .meta(timing(at, None)),
                    ),
                ));
            }
            return;
        }
        if !items::is_tool(item) || self.tools.contains_key(id) {
            return;
        }
        self.tools.insert(
            id.to_string(),
            Tool {
                session: session.clone(),
                started: at,
                title: items::describe(item).title,
                item: item.clone(),
                output: String::new(),
            },
        );
        let call = tool_call(id, item, ToolCallStatus::InProgress, timing(at, None));
        step.events
            .push(update(session, SessionUpdate::ToolCall(call)));
    }

    fn item_completed(&mut self, session: SessionId, item: &Value, at: u64, step: &mut Step) {
        let Some(id) = item["id"].as_str() else {
            return;
        };
        match item["type"].as_str() {
            Some("subAgentActivity") => {
                let Some(thread) = item["agentThreadId"].as_str() else {
                    return;
                };
                if !self.children.contains_key(thread) {
                    self.children.insert(thread.to_string(), None);
                    let mut child =
                        SubagentUpdate::new(SessionId::new(thread)).cwd(self.start.cwd.clone());
                    if let Some(path) = item["agentPath"].as_str() {
                        child = child.title(path.to_string());
                    }
                    if let Some(model) = item["model"].as_str() {
                        child = child.description(model.to_string());
                    }
                    step.events
                        .push(update(session, SessionUpdate::SubagentUpdate(child)));
                }
                let state = match item["kind"].as_str() {
                    Some("completed") => SubagentState::Done,
                    Some("interrupted") => SubagentState::Stopped,
                    _ => SubagentState::Running,
                };
                self.subagent(thread, state, at, step);
                // A message only left for a subagent starts no turn of its.
                #[cfg(feature = "v2")]
                if item["kind"] == "started" {
                    self.subagent_runs(thread, true);
                }
            }
            Some("contextCompaction") => {
                let started = self
                    .compactions
                    .remove(id)
                    .map_or(at, |(_, started)| started);
                step.events.push(update(
                    session,
                    SessionUpdate::CompactionUpdate(
                        CompactionUpdate::new(id.to_string(), CompactionStatus::Completed)
                            .meta(timing(started, Some(at))),
                    ),
                ));
            }
            Some("agentMessage") => {
                if let Some(question) = asks::async_question(item, session.clone()) {
                    self.streamed.remove(id);
                    step.events.push(AgentEvent::Asked {
                        ask: AskId(format!("async-{id}")),
                        question,
                    });
                    return;
                }
                if !self.streamed.remove(id)
                    && let Some(text) = item["text"].as_str().filter(|text| !text.is_empty())
                {
                    step.events.push(update(session, message_chunk(id, text)));
                }
            }
            // A plan Codex proposes, and a review it finished, are its
            // words to the user.
            Some("plan") | Some("exitedReviewMode") => {
                let text = item["text"].as_str().or(item["review"].as_str());
                if let Some(text) = text.filter(|text| !text.is_empty()) {
                    step.events.push(update(session, message_chunk(id, text)));
                }
            }
            Some("reasoning") => {
                let streamed = self.thoughts.remove(id).is_some();
                let text = if streamed {
                    String::new()
                } else {
                    reasoning_text(item)
                };
                if !text.is_empty() {
                    step.events
                        .push(update(session.clone(), thought_chunk(id, &text)));
                }
                #[cfg(feature = "v2")]
                {
                    let started = self.reasoning_started.remove(id);
                    if streamed || !text.is_empty() {
                        step.events
                            .push(AgentEvent::thought_times(session, id, started, Some(at)));
                    }
                }
            }
            _ if items::is_tool(item) => {
                let ended = items::ended(item);
                match self.tools.remove(id) {
                    Some(tool) => {
                        let mut fields = ToolCallUpdateFields::new().status(ended.status);
                        if let Some(content) = ended.content {
                            fields = fields.content(content);
                        }
                        if let Some(output) = ended.raw_output {
                            fields = fields.raw_output(output);
                        }
                        let described = items::describe(item);
                        fields = fields
                            .title(described.title)
                            .kind(described.kind)
                            .locations(described.locations)
                            .raw_input(described.raw_input);
                        if item["type"] == "fileChange" {
                            fields = fields.content(described.content);
                        }
                        let ended_call = ToolCallUpdate::new(id.to_string(), fields)
                            .meta(timing(tool.started, Some(at)));
                        step.events.push(update(
                            tool.session,
                            SessionUpdate::ToolCallUpdate(ended_call),
                        ));
                    }
                    None => {
                        // Told only once it ended.
                        let mut call = tool_call(id, item, ended.status, timing(at, Some(at)));
                        if let Some(content) = ended.content {
                            call.content.extend(content);
                        }
                        if let Some(output) = ended.raw_output {
                            call = call.raw_output(output);
                        }
                        step.events
                            .push(update(session.clone(), SessionUpdate::ToolCall(call)));
                    }
                }
                if item["type"] == "collabAgentToolCall" {
                    self.subagents(&session, item, at, step);
                }
            }
            _ => {}
        }
    }

    /// The subagents a collaboration call names: new ones get a child
    /// session, and each is told the state Codex says it is in.
    fn subagents(&mut self, parent: &SessionId, item: &Value, at: u64, step: &mut Step) {
        let receivers: Vec<&str> = item["receiverThreadIds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if item["tool"] == "spawnAgent" {
            for thread in &receivers {
                if self.children.contains_key(*thread) {
                    continue;
                }
                self.children.insert(thread.to_string(), None);
                let mut child =
                    SubagentUpdate::new(SessionId::new(*thread)).cwd(self.start.cwd.clone());
                if let Some(title) = item["prompt"].as_str().and_then(items::task_title) {
                    child = child.title(title);
                }
                if let Some(model) = item["model"].as_str() {
                    child = child.description(model.to_string());
                }
                step.events
                    .push(update(parent.clone(), SessionUpdate::SubagentUpdate(child)));
                self.subagent(thread, SubagentState::Running, at, step);
                #[cfg(feature = "v2")]
                self.subagent_runs(thread, true);
            }
        }
        // The states below may be from before the call acted, or from before a
        // turn whose start was told first: only the subagent's own turns say
        // whether it is at work.
        for (thread, state) in item["agentsStates"].as_object().into_iter().flatten() {
            let state = match state["status"].as_str() {
                Some("pendingInit" | "running") => SubagentState::Running,
                Some("completed") => SubagentState::Done,
                _ => SubagentState::Stopped,
            };
            self.subagent(thread, state, at, step);
        }
    }

    /// Tells a subagent's state, when it changed.
    fn subagent(&mut self, thread: &str, state: SubagentState, at: u64, step: &mut Step) {
        let Some(told) = self.children.get_mut(thread) else {
            return;
        };
        if *told == Some(state) {
            return;
        }
        *told = Some(state);
        let started = *self.child_started.entry(thread.to_string()).or_insert(at);
        let times = match state {
            SubagentState::Running => timing(started, None),
            SubagentState::Done | SubagentState::Stopped => timing(started, Some(at)),
        };
        let state = match state {
            SubagentState::Running => StateUpdate::Running(RunningStateUpdate::new()),
            SubagentState::Done => {
                StateUpdate::Idle(IdleStateUpdate::new().stop_reason(Some(IdleStopReason::EndTurn)))
            }
            SubagentState::Stopped => StateUpdate::Idle(IdleStateUpdate::new()),
        };
        let child = SubagentUpdate::new(SessionId::new(thread))
            .state(state)
            .meta(times);
        step.events.push(update(
            self.session.clone(),
            SessionUpdate::SubagentUpdate(child),
        ));
    }

    /// The turn's usage: the context the last request filled, the window's
    /// size, and the tokens the turn spent reasoning.
    fn usage(&self) -> Option<AgentEvent> {
        let usage = self.usage.as_ref()?;
        let size = usage["modelContextWindow"].as_u64()?;
        let used = usage["last"]["totalTokens"].as_u64().unwrap_or(0);
        let mut told = UsageUpdate::new(used, size);
        let thinking = self.reasoning;
        if thinking > 0 {
            let mut meta = Meta::new();
            meta.insert("acpAdapter".into(), json!({ "thinkingTokens": thinking }));
            told = told.meta(meta);
        }
        Some(update(
            self.session.clone(),
            SessionUpdate::UsageUpdate(told),
        ))
    }

    /// What the turn spent, when Codex counted it: its input includes what
    /// was read from and written to the cache, and its output what was spent
    /// reasoning. A kind an older Codex does not count is not told.
    #[cfg(feature = "turn-usage")]
    fn turn_usage(&mut self) -> Option<AgentEvent> {
        if self.spent.is_empty() {
            return None;
        }
        let spent = std::mem::take(&mut self.spent);
        let usage = serde_json::from_value(json!({
            "totalTokens": spent.get("totalTokens"), "inputTokens": spent.get("inputTokens"),
            "outputTokens": spent.get("outputTokens"),
            "thoughtTokens": spent.get("reasoningOutputTokens"),
            "cachedReadTokens": spent.get("cachedInputTokens"),
            "cachedWriteTokens": spent.get("cacheWriteInputTokens"),
        }))
        .ok()?;
        Some(AgentEvent::TurnUsage { usage })
    }

    fn turn_completed(&mut self, turn: &Value, step: &mut Step) {
        #[cfg(feature = "v2")]
        if self.unasked_ended(turn, step) {
            return;
        }
        // A turn the session did not start, such as one Codex runs on its
        // own, ends nothing the session waits on.
        if !self.in_turn && self.sending.is_none() {
            return;
        }
        self.taken(step);
        #[cfg(feature = "v2")]
        if self.hold(Ended::Turn(turn.clone()), step) {
            return;
        }
        self.end_turn(turn, step);
        #[cfg(feature = "v2")]
        self.read_background(step);
    }

    /// Codex refused the turn of the prompt sent.
    fn turn_refused(&mut self, error: String, step: &mut Step) {
        self.sending = None;
        self.interrupting = false;
        self.by_itself = None;
        if !std::mem::take(&mut self.unreported) {
            step.events.push(AgentEvent::TurnFailed { error });
        }
        self.next_turn(step);
    }

    /// Ends the session's turn, which ended as `turn` says.
    fn end_turn(&mut self, turn: &Value, step: &mut Step) {
        let status = if turn["status"] == "interrupted" {
            CompactionStatus::Cancelled
        } else {
            CompactionStatus::Failed
        };
        let session = self.session.clone();
        let ended: Vec<_> = self
            .compactions
            .extract_if(|_, (owner, _)| *owner == session)
            .collect();
        let at = turn_time(&turn["completedAt"]).unwrap_or_else(self.clock);
        for (id, (owner, started)) in ended {
            step.events.push(update(
                owner,
                SessionUpdate::CompactionUpdate(
                    CompactionUpdate::new(id, status.clone()).meta(timing(started, Some(at))),
                ),
            ));
        }
        self.turn = None;
        self.in_turn = false;
        self.steerable = false;
        self.receptive = false;
        self.interrupting = false;
        self.streamed.clear();
        self.thoughts.clear();
        #[cfg(feature = "v2")]
        self.reasoning_started.clear();
        if std::mem::take(&mut self.unreported) {
            self.by_itself = None;
            self.next_turn(step);
            return;
        }
        self.by_itself = None;
        step.events.extend(self.usage());
        #[cfg(feature = "turn-usage")]
        step.events.extend(self.turn_usage());
        let event = match ending(turn) {
            Ending::Stopped(stop) => AgentEvent::TurnEnded { stop },
            Ending::Failed(error) => AgentEvent::TurnFailed { error },
            Ending::AuthRequired(error) => AgentEvent::SignInRequired { error },
        };
        // The session runs the first prompt handed to the turn that the turn
        // did not take as the next turn, but none before a sign-in.
        self.signed_out = matches!(event, AgentEvent::SignInRequired { .. });
        step.events.push(event);
        self.next_turn(step);
    }

    fn server_request(&mut self, method: &str, id: Value, message: &Value, step: &mut Step) {
        let params = &message["params"];
        if asks::answers(method) {
            let session = self
                .session_of(params)
                .unwrap_or_else(|| self.session.clone());
            let title = params["itemId"]
                .as_str()
                .and_then(|item| self.tools.get(item))
                .map(|tool| tool.title.clone());
            if let Some(question) = asks::question(method, params, session, title) {
                let ask = ask_id(&id);
                self.asks.insert(
                    ask.clone(),
                    Ask {
                        id,
                        method: method.to_string(),
                        params: params.clone(),
                    },
                );
                step.events.push(AgentEvent::Asked { ask, question });
                return;
            }
        }
        // What acp-adapter does not answer is refused, so the turn goes on.
        step.send.push(json!({
            "id": id,
            "error": { "code": -32601, "message": format!("acp-adapter does not answer {method}") },
        }));
    }
}

fn update(session: SessionId, update: SessionUpdate) -> AgentEvent {
    AgentEvent::Update { session, update }
}

/// A chunk of the reasoning item `item`, a message of its own.
fn thought_chunk(item: &str, text: &str) -> SessionUpdate {
    SessionUpdate::AgentThoughtChunk(
        ContentChunk::new(text.to_string().into()).message_id(MessageId::new(item)),
    )
}

/// A reasoning item's text: its summary, or its raw content when it has no
/// summary, one paragraph a part.
fn reasoning_text(item: &Value) -> String {
    let parts = |key: &str| -> Vec<String> {
        item[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|part| part.as_str().filter(|part| !part.is_empty()))
            .map(str::to_string)
            .collect()
    };
    let summary = parts("summary");
    if summary.is_empty() {
        parts("content").join("\n\n")
    } else {
        summary.join("\n\n")
    }
}

/// The reasoning tokens a thread's usage counts so far.
/// `_meta` saying when a tool call started and, once it has, ended.
fn timing(started: u64, ended: Option<u64>) -> Meta {
    let mut times = json!({ "startedAt": started });
    if let Some(ended) = ended {
        times["endedAt"] = json!(ended);
    }
    let mut meta = Meta::new();
    meta.insert("acpAdapter".into(), times);
    meta
}

/// A tool item as a new tool call.
fn tool_call(id: &str, item: &Value, status: ToolCallStatus, meta: Meta) -> ToolCall {
    let described = items::describe(item);
    ToolCall::new(id.to_string(), described.title)
        .name(item["type"].as_str().unwrap_or_default().to_string())
        .kind(described.kind)
        .status(status)
        .locations(described.locations)
        .content(described.content)
        .raw_input(described.raw_input)
        .meta(meta)
}

/// A chunk of the agent message `item`.
/// How `turn`, ended, ended.
fn ending(turn: &Value) -> Ending {
    let error = |otherwise: &str| {
        turn["error"]["message"]
            .as_str()
            .filter(|message| !message.is_empty())
            .unwrap_or(otherwise)
            .to_string()
    };
    match turn["status"].as_str() {
        Some("interrupted") => Ending::Stopped(StopReason::Cancelled),
        Some("failed") if auth::unauthorized(&turn["error"]) => {
            Ending::AuthRequired(error("Codex is not signed in"))
        }
        Some("failed") => Ending::Failed(error("the turn failed")),
        _ => Ending::Stopped(StopReason::EndTurn),
    }
}

/// A turn's time, which Codex stamps in seconds, in milliseconds.
fn turn_time(seconds: &Value) -> Option<u64> {
    seconds.as_u64().map(|seconds| seconds * 1000)
}

fn message_chunk(item: &str, text: &str) -> SessionUpdate {
    SessionUpdate::AgentMessageChunk(
        ContentChunk::new(text.to_string().into()).message_id(MessageId::new(item)),
    )
}

fn text_input(text: &str) -> Value {
    json!({ "type": "text", "text": text, "text_elements": [] })
}

/// A prompt's content as the app server's user input. A linked file goes
/// as an `@path` mention in the text, as Codex's own composer mentions
/// files: the app server's `mention` input names apps and plugins, not
/// files, and the model would not see a file passed that way.
pub(crate) fn input(prompt: &[ContentBlock]) -> Vec<Value> {
    prompt
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(text_input(&text.text)),
            ContentBlock::Image(image) => Some(match image.uri.as_deref().and_then(file_path) {
                Some(path) if image.data.is_empty() => {
                    json!({ "type": "localImage", "path": path })
                }
                _ => json!({
                    "type": "image",
                    "url": format!("data:{};base64,{}", image.mime_type, image.data),
                }),
            }),
            ContentBlock::ResourceLink(link) => Some(text_input(&match file_path(&link.uri) {
                Some(path) => mention(&path),
                None => format!("[{}]({})", link.name, link.uri),
            })),
            ContentBlock::Resource(resource) => match &resource.resource {
                EmbeddedResourceResource::TextResourceContents(contents) => {
                    Some(text_input(&format!(
                        "<context ref=\"{}\">\n{}\n</context>",
                        file_path(&contents.uri).unwrap_or_else(|| contents.uri.clone()),
                        contents.text
                    )))
                }
                _ => None,
            },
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
