//! Make coding agents speak the Agent Client Protocol, with the same
//! capabilities whatever the agent.
//!
//! - [`adapter`] is the ACP Agent side every agent shares: sessions, the
//!   queue of prompts sent while a turn runs and their delivery,
//!   permission requests, deduplication of resent prompts.
//! - [`claude`] puts Claude Code behind it.
//! - [`codex`] puts Codex behind it.
//! - [`goose`] puts Goose behind it.
//! - [`pi`] puts Pi behind it.
//! - [`opencode`] puts OpenCode behind it.
//! - [`gemini`] puts Gemini CLI behind it.
//! - [`antigravity`] puts Antigravity CLI behind it, through [`wrap`].
//! - [`wrap`] puts an agent that already speaks ACP behind it, or passes
//!   its ACP through.
//! - [`qwen`] puts Qwen Code behind it, through [`wrap`].
//! - [`usage`] reads how much of an account's usage limits is used, with no
//!   session running.
//! - [`context`] is what fills a session's context window, as an agent tells
//!   it.
//! - [`command`] is how the agents' programs are run: the environment each
//!   configuration sets on them, and the command that signs an agent in.
//!
//! ```no_run
//! use acp_adapter::acp::{Agent, Client, ConnectTo};
//! use acp_adapter::claude::{self, ClaudeConfig};
//!
//! # async fn run() -> Result<(), acp_adapter::acp::Error> {
//! // The program that serves Claude Code's permission prompt tool; see
//! // `claude::permission::serve`.
//! let helper = vec!["/path/to/my-app".into(), "--serve-permission-tool".into()];
//! let agent = claude::adapter(ClaudeConfig::new(helper));
//! Client
//!     .v1()
//!     .connect_with(agent, async |cx| {
//!         // initialize, session/new, session/prompt, …
//!         Ok(())
//!     })
//!     .await
//! # }
//! ```

pub mod adapter;
pub mod antigravity;
pub mod auth;
pub mod claude;
pub mod codex;
pub mod command;
pub mod context;
pub mod gemini;
pub mod goose;
mod links;
pub mod mcp;
pub mod opencode;
pub mod pi;
pub mod qwen;
pub mod revision;
pub mod usage;
pub mod wrap;

/// The ACP SDK this crate speaks through, so that users name the same
/// version.
pub use agent_client_protocol as acp;

pub use adapter::{Adapter, Backend};
pub use claude::ClaudeConfig;
pub use codex::CodexConfig;
pub use gemini::GeminiConfig;
pub use goose::GooseConfig;
pub use opencode::OpenCodeConfig;
pub use pi::PiConfig;
pub use revision::{AcpRevision, acp_revision};
pub use wrap::WrapConfig;
