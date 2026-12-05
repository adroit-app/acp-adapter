//! The ACP Agent side acp-adapter shares across agents.
//!
//! An agent is plugged in as a [`Backend`]: it opens a link to the agent for
//! each session, over which the agent's translation reports
//! [`AgentEvent`]s and takes [`AgentCommand`]s. [`Adapter`] speaks ACP to the
//! client and keeps, per session, the state the agent lacks ([`Session`]).

pub mod agent;
pub mod ext;
pub mod server;
pub mod session;

pub use agent::{
    AgentCommand, AgentEvent, Answer, AskId, ChoiceOption, ChoiceQuestion, PromptId, Question,
};
pub use server::{Adapter, AgentInfo, AgentLink, Backend, Open, Opened};
pub use session::{ClientView, Effect, Held, Outcome, RequestId, Session, Submit};

/// The ACP SDK this crate speaks through, so that users name the same
/// version.
pub use agent_client_protocol as acp;
