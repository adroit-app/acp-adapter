//! The ACP Agent side every agent shares.
//!
//! An agent is plugged in as a [`Backend`]: it opens a link to the agent for
//! each session, over which the agent's translation reports
//! [`AgentEvent`]s and takes [`AgentCommand`]s. [`Adapter`] speaks ACP to the
//! client and keeps, per session, the state the agent lacks ([`Session`]).

pub mod agent;
pub mod client;
#[cfg(feature = "v2")]
pub mod convert;
mod ending;
pub mod ext;
pub mod instructions;
pub mod permissions;
pub mod server;
pub mod session;
#[cfg(feature = "v2")]
pub mod v2;

pub use agent::{
    AgentCommand, AgentEvent, Answer, AskId, ChangeId, ChoiceOption, ChoiceQuestion, Delivering,
    Delivery, Doing, PromptId, Question, ReadId,
};
pub use client::ClientSide;
pub use server::{
    Adapter, AgentInfo, AgentLink, Backend, GivenUp, HistoryEntry, ListQuery, Open, Opened,
    SessionPage,
};
pub use session::{
    Activity, Checkpoint, ClientView, Effect, Ending, Held, Outcome, Protocol, Redelivery,
    RequestId, Restoration, Session, Submit,
};
