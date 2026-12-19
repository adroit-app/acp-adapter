//! The MCP servers a session's agent has, in one shape whatever the agent.
//!
//! A client asks for them when it shows them
//! ([`crate::adapter::ext::McpRequest`]), and asks for one change at a time
//! ([`crate::adapter::ext::McpChangeRequest`]). A server's configuration is
//! never told: its arguments, environment and headers may hold secrets.

use serde::{Deserialize, Serialize};

/// One MCP server, as the agent has it now.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerState {
    /// The agent's name for it, which a change names it by.
    pub name: String,
    pub status: McpStatus,
    /// Why it failed, as the agent says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Where it is configured, in the agent's word, as `user` or `project`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// How the agent reaches it, in the agent's word, as `stdio` or `http`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    /// The names of the tools it gives the agent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// The changes that make sense for it as it stands.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<McpAction>,
}

/// How a server stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpStatus {
    Connected,
    Connecting,
    /// It waits for the user to sign in.
    NeedsSignIn,
    Failed,
    Disabled,
    /// The agent says something this version does not know.
    Unknown,
}

/// A change a client can offer for a server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpAction {
    Enable,
    Disable,
    Reconnect,
    SignIn,
    SignOut,
}

/// A change to one server.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "action",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum McpChange {
    Enable,
    Disable,
    Reconnect,
    /// Start signing in; answered with the address to open, if one is needed.
    SignIn,
    /// End a sign-in whose last page the user's browser could not open, by
    /// the address it was sent to.
    FinishSignIn {
        callback_url: String,
    },
    SignOut,
}

/// What a client asks of the agent's MCP servers.
#[derive(Clone, Debug, PartialEq)]
pub enum McpAsk {
    List,
    Change { server: String, change: McpChange },
}

/// What the agent answered.
#[derive(Clone, Debug, PartialEq)]
pub enum McpAnswer {
    Servers(Vec<McpServerState>),
    /// The change was made, or a sign-in started: then `sign_in_url` is the
    /// address the user opens to go on with it.
    Changed {
        sign_in_url: Option<String>,
    },
}
