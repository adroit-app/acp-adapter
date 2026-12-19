//! What fills a session's context window, in one shape whatever the agent.
//!
//! `usage_update` tells how full the window is; this tells with what. It
//! changes with every message, so a client asks for it when it shows it
//! ([`crate::adapter::ext::ContextRequest`]) rather than being told.

use serde::{Deserialize, Serialize};

/// The window and everything that has a place in it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextBreakdown {
    /// The model whose window it is, when the agent says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The tokens in the window.
    pub used: u64,
    /// The tokens the window holds.
    pub size: u64,
    /// The window's parts, in the order the agent gives them.
    pub parts: Vec<ContextPart>,
}

/// One part of the window, as the system prompt or the messages are.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextPart {
    /// The agent's name for it, to show.
    pub name: String,
    pub tokens: u64,
    pub kind: PartKind,
    /// What the part is made of, as far as the agent says, largest first.
    /// Their tokens need not add up to the part's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<ContextItem>,
}

/// How a part stands to the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PartKind {
    /// It is in the window.
    Used,
    /// Room left in the window.
    Free,
    /// Room the agent keeps for compacting the conversation.
    Reserved,
    /// It is outside the window until the agent needs it.
    Deferred,
}

/// One thing a part is made of: a memory file, a tool, a skill.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextItem {
    pub name: String,
    /// Where it comes from, as the MCP server of a tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub tokens: u64,
}
