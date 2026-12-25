//! What an agent's translation and the shared session say to each other.
//!
//! A translation turns the agent's own messages into [`AgentEvent`]s and
//! turns [`AgentCommand`]s into the agent's own messages. It never decides
//! what the client sees beyond translating; the session does.

use std::path::PathBuf;

use agent_client_protocol::v1::schema::{
    ContentBlock, PermissionOption, SessionConfigId, SessionConfigOption, SessionConfigOptionValue,
    SessionId, SessionUpdate, StopReason, ToolCallUpdate, ToolKind,
};

use crate::context::ContextBreakdown;
use crate::mcp::{McpAnswer, McpAsk};
use crate::usage::AccountUsage;

/// The id of one prompt, unique in its session. Agents that record the ids
/// of user messages are given this one, so a reloaded history names the
/// same prompts.
#[derive(
    Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct PromptId(pub String);

impl std::fmt::Display for PromptId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// The id of one question the agent asked, unique in its session.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AskId(pub String);

impl std::fmt::Display for AskId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// The id of one change to a session's config options the client asked
/// for, unique in its session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ChangeId(pub u64);

/// The id of one reading of the context window the client asked for, unique
/// in its session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ReadId(pub u64);

/// How a prompt sent while a turn runs reaches the agent.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Delivery {
    /// The agent is given it at once; the turn in flight ends at its next
    /// step, and a new turn starts with it.
    Now,
    /// The agent is given it at once and takes it into the turn in flight at
    /// its next step.
    Next,
    /// It is held until the turn in flight ends.
    #[default]
    Later,
}

/// Which deliveries an agent honours, as its backend says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Delivering {
    /// What a prompt asking for [`Delivery::Now`] is delivered as.
    pub now: Delivery,
    /// What a prompt asking for [`Delivery::Next`] is delivered as.
    pub next: Delivery,
    /// Whether the agent gives back a prompt it was given and has not taken
    /// in ([`AgentCommand::Withdraw`]).
    pub recall: bool,
}

impl Delivering {
    /// An agent that takes no prompt into a running turn: every prompt sent
    /// during a turn is held until it ends.
    pub const HOLD: Self = Self {
        now: Delivery::Later,
        next: Delivery::Later,
        recall: false,
    };

    /// What a prompt asking for `asked` is delivered as.
    pub fn honoured(&self, asked: Delivery) -> Delivery {
        match asked {
            Delivery::Now => self.now,
            Delivery::Next => self.next,
            Delivery::Later => Delivery::Later,
        }
    }
}

impl Default for Delivering {
    fn default() -> Self {
        Self::HOLD
    }
}

/// What the session tells the agent to do.
#[derive(Clone, Debug, PartialEq)]
pub enum AgentCommand {
    /// Take this prompt as the user's next message.
    Prompt {
        id: PromptId,
        prompt: Vec<ContentBlock>,
        /// Text to give the agent after the prompt that is not the user's
        /// message, for a backend that takes context; others leave it out.
        context: Vec<String>,
    },
    /// Take this prompt in during the turn in flight, as `delivery`, which is
    /// never [`Delivery::Later`]. Sent only to an agent whose backend honours
    /// it; [`AgentEvent::Taken`] tells when the agent took it in.
    Deliver {
        id: PromptId,
        prompt: Vec<ContentBlock>,
        delivery: Delivery,
        /// As [`AgentCommand::Prompt`]'s.
        context: Vec<String>,
    },
    /// Stop the turn in flight, or else what the agent runs of its own accord
    /// between turns. Work it can name goes on.
    Interrupt,
    /// Give back these prompts, delivered during the turn and not yet taken
    /// in: they are not to run. Each is answered with
    /// [`AgentEvent::Recalled`].
    Withdraw { ids: Vec<PromptId> },
    /// The answer to a question the agent asked.
    Answer { ask: AskId, answer: Answer },
    /// Set one of the config options the agent offers; answered with
    /// [`AgentEvent::ConfigOptions`] or [`AgentEvent::ConfigRefused`] naming
    /// `change`.
    SetConfigOption {
        change: ChangeId,
        config: SessionConfigId,
        value: SessionConfigOptionValue,
    },
    /// Tell what fills the context window; answered with
    /// [`AgentEvent::ContextRead`] naming `read`. Sent only to an agent whose
    /// backend tells it ([`Backend::tells_context`]).
    ///
    /// [`Backend::tells_context`]: crate::adapter::Backend::tells_context
    ReadContext { read: ReadId },
    /// Tell the MCP servers, or change one; answered with
    /// [`AgentEvent::McpAnswered`] naming `read`. Sent only to an agent whose
    /// backend manages them ([`Backend::manages_mcp`]).
    ///
    /// [`Backend::manages_mcp`]: crate::adapter::Backend::manages_mcp
    Mcp { read: ReadId, ask: McpAsk },
}

/// What the agent is at while nothing of it is told yet: thinking, or
/// writing the input of a tool call that is not made yet.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Doing {
    Thinking {
        /// When it began, in milliseconds since the epoch.
        started_at: u64,
        /// The tokens it took so far, as the agent estimates them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tokens: Option<u64>,
    },
    ToolInput {
        /// The tool, by the agent's name for it.
        name: String,
        /// The kind the call itself is told with.
        kind: ToolKind,
        /// The file the call touches, once the whole path is written.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<PathBuf>,
        /// How many lines of the content or command are written, for a tool
        /// that takes one, from its first line on.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lines: Option<u64>,
        /// When it began, in milliseconds since the epoch.
        started_at: u64,
    },
}

/// What the agent did, as its translation tells it.
#[derive(Clone, Debug, PartialEq)]
pub enum AgentEvent {
    /// v2: the backend has settled its initial configuration, or lost that process.
    #[cfg(feature = "v2")]
    ConfigurationReady { ready: bool },
    /// v2: observed work that can outlive foreground prompts; `None` is unknown.
    #[cfg(feature = "v2")]
    Background {
        work: Option<Vec<agent_client_protocol::v2::schema::BackgroundWork>>,
    },
    /// The agent took the prompt: it is now part of the conversation and its
    /// turn runs.
    Taken { id: PromptId },
    /// The agent's answer to [`AgentCommand::Withdraw`] for one prompt:
    /// `recalled` when it gave the prompt back, which then never runs;
    /// otherwise it took the prompt in, or will.
    Recalled { id: PromptId, recalled: bool },
    /// Something for the client to see, on the session or on one of its
    /// subagents' sessions.
    Update {
        session: SessionId,
        update: SessionUpdate,
    },
    /// v2: something for the client to see that only ACP v2 carries, on the
    /// session or on one of its subagents' sessions. A v1 client is not told.
    #[cfg(feature = "v2")]
    V2Update {
        session: SessionId,
        update: agent_client_protocol::v2::schema::SessionUpdate,
    },
    /// v2: the tokens the turn in flight spent, as the agent counted them,
    /// told once, before it ends.
    #[cfg(feature = "turn-usage")]
    TurnUsage {
        usage: agent_client_protocol::v2::schema::Usage,
    },
    /// The prompt the agent predicts the user sends next, once a turn ended.
    /// It replaces the one suggested before.
    #[cfg(feature = "prompt-suggestions")]
    Suggested { prompt: Vec<ContentBlock> },
    /// What the session's agent, not a subagent of its, is at now; none once
    /// that ended. It replaces the one told before.
    Doing(Option<Doing>),
    /// The turn in flight ended.
    TurnEnded { stop: StopReason },
    /// The turn in flight failed.
    TurnFailed { error: String },
    /// The turn in flight failed because the agent is not signed in, or its
    /// credentials are no longer valid.
    SignInRequired { error: String },
    /// The agent asks the user something and waits for the answer.
    Asked { ask: AskId, question: Question },
    /// The agent no longer waits on a question it asked: it was settled
    /// another way, and the answer goes nowhere.
    Withdrawn { ask: AskId },
    /// The agent's process ended. Its turn, if one ran, is over, and the
    /// questions it asked are gone.
    Exited,
    /// The agent's title for the session: one it generated, or, with
    /// `by_user`, one the user set, which no generated title replaces.
    Titled { title: String, by_user: bool },
    /// The session's config options as they now stand: after the change the
    /// client asked for, or, without one, changed by the agent on its own.
    ConfigOptions {
        options: Vec<SessionConfigOption>,
        change: Option<ChangeId>,
    },
    /// The agent did not make a change the client asked for.
    ConfigRefused { change: ChangeId, error: String },
    /// How much of the account's usage limits is used, as the agent
    /// reported it: every limit it reported, replacing what it reported
    /// before.
    UsageLimits(AccountUsage),
    /// What fills the context window, or why the agent did not say.
    ContextRead {
        read: ReadId,
        result: Result<ContextBreakdown, String>,
    },
    /// What the agent answered about its MCP servers, or why it did not do
    /// what was asked.
    McpAnswered {
        read: ReadId,
        result: Result<McpAnswer, String>,
    },
}

impl AgentEvent {
    /// v2: when the thought of message `message` started and ended, in
    /// milliseconds since the epoch, as far as known.
    #[cfg(feature = "v2")]
    pub fn thought_times(
        session: SessionId,
        message: &str,
        started: Option<u64>,
        ended: Option<u64>,
    ) -> Self {
        let mut times = serde_json::Map::new();
        if let Some(started) = started {
            times.insert("startedAt".into(), started.into());
        }
        if let Some(ended) = ended {
            times.insert("endedAt".into(), ended.into());
        }
        let update = serde_json::from_value(serde_json::json!({
            "sessionUpdate": "agent_thought", "messageId": message,
            "_meta": { "acpAdapter": times },
        }))
        .expect("an agent_thought upsert");
        Self::V2Update { session, update }
    }
}

/// A question the agent waits on.
#[derive(Clone, Debug, PartialEq)]
pub enum Question {
    /// A native structured form, kept in the official SDK's shape.
    Form {
        session: SessionId,
        request: crate::acp::v1::schema::CreateElicitationRequest,
    },
    /// May this tool call go ahead?
    Permission {
        /// The session the tool call belongs to: the session itself or one
        /// of its subagents'.
        session: SessionId,
        tool_call: ToolCallUpdate,
        options: Vec<PermissionOption>,
        /// What an "always" answer allows from then on, when the agent can
        /// be allowed this kind of call for the rest of the session.
        rule: Option<String>,
    },
    /// Pick answers to one or more questions, each from its own options.
    /// A nonblocking question whose answer is a new user prompt. It may
    /// remain open after the foreground turn finishes.
    Prompt {
        session: SessionId,
        tool_call: ToolCallUpdate,
        questions: Vec<ChoiceQuestion>,
    },
    Choice {
        session: SessionId,
        tool_call: ToolCallUpdate,
        questions: Vec<ChoiceQuestion>,
    },
}

impl Question {
    /// Whether the agent waits for this answer before continuing its turn.
    pub fn blocking(&self) -> bool {
        !matches!(self, Self::Prompt { .. })
    }

    /// The session the question belongs to.
    pub fn session(&self) -> &SessionId {
        match self {
            Self::Form { session, .. }
            | Self::Permission { session, .. }
            | Self::Choice { session, .. }
            | Self::Prompt { session, .. } => session,
        }
    }
}

/// One question of a [`Question::Choice`].
#[derive(Clone, Debug, PartialEq)]
pub struct ChoiceQuestion {
    pub question: String,
    /// A short label for the question.
    pub header: Option<String>,
    pub options: Vec<ChoiceOption>,
    /// Whether several options may be picked.
    pub multiple: bool,
}

/// One option of a [`ChoiceQuestion`].
#[derive(Clone, Debug, PartialEq)]
pub struct ChoiceOption {
    pub label: String,
    pub description: Option<String>,
}

/// The user's answer to a [`Question`].
#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    /// The result of a native structured form.
    Form {
        response: crate::acp::v1::schema::CreateElicitationResponse,
    },
    /// The permission option the user picked, by its id.
    Selected { option: String },
    /// The labels picked for each question of a choice, in question order.
    Chosen { answers: Vec<Vec<String>> },
    /// The question was withdrawn without an answer: the turn was cancelled,
    /// or the user dismissed it.
    Cancelled,
}
