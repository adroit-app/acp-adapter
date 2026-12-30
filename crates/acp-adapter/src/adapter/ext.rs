//! acp-adapter's own additions to ACP v1: what v2 makes part of the protocol,
//! offered to v1 clients as `_meta` fields and extension methods.
//!
//! - `_meta.idempotencyKey` on `session/prompt`: v2's `idempotencyKey`.
//! - `_meta.acpAdapter.delivery` on `session/prompt`: how a prompt sent while
//!   a turn runs reaches the agent: `now`, `next` or `later`, the default.
//! - `_meta.acpAdapter.delivery` in `initialize`: which deliveries the agent
//!   honours, and whether it gives back a prompt it was delivered.
//! - `_meta.acpAdapter.context` on `session/prompt`: text the agent is given
//!   with the prompt that is not the user's message; in `initialize`, `1`
//!   when the agent honours it.
//! - `_acp-adapter/queue/list`, `_acp-adapter/queue/remove` and
//!   `_acp-adapter/queue/deliver`: the prompts queued while a turn runs,
//!   removing one, and changing how one is delivered.
//! - `_acp-adapter/queue/changed`: sent whenever the queued prompts change.
//! - `_acp-adapter/usage-limits/changed`: how much of the account's usage
//!   limits is used, as the agent reports it during a session.
//! - `_acp-adapter/session/activity`: what the agent is thinking or writing
//!   while nothing of it is told yet.
//! - `_acp-adapter/session/context`: what fills the context window.
//! - `_acp-adapter/session/mcp` and `_acp-adapter/session/mcp/change`: the
//!   agent's MCP servers, and a change to one.

use agent_client_protocol::v1::schema::{ContentBlock, Meta, SessionId};
use agent_client_protocol::{JsonRpcNotification, JsonRpcRequest, JsonRpcResponse};
use serde::{Deserialize, Serialize};

use crate::adapter::agent::{Delivery, Doing};
use crate::adapter::session::{Held, Redelivery};
use crate::context::ContextBreakdown;
use crate::mcp::{McpChange, McpServerState};
use crate::usage::AccountUsage;

/// The `_meta` key of the idempotency key.
pub const IDEMPOTENCY_KEY: &str = "idempotencyKey";

/// The `_meta` key acp-adapter's own fields live under.
pub const META: &str = "acpAdapter";

/// The `_meta.acpAdapter` key of a prompt's delivery, and of the deliveries
/// an agent honours in `initialize`.
pub const DELIVERY: &str = "delivery";

/// The `_meta.acpAdapter` key of a prompt's context, and of whether the agent
/// honours it in `initialize`.
pub const CONTEXT: &str = "context";

/// The `_meta.acpAdapter` key that says, in `initialize`, that the agent
/// tells what fills its context window.
pub const CONTEXT_BREAKDOWN: &str = "contextBreakdown";

/// The `_meta.acpAdapter` key that says, in `initialize`, that the agent
/// tells its MCP servers and changes them.
pub const MCP: &str = "mcp";

/// What a prompt's `_meta` asks of acp-adapter.
#[derive(Clone, Debug, PartialEq)]
pub struct PromptMeta {
    pub key: Option<String>,
    /// How it is delivered, or why the delivery asked for is not one.
    pub delivery: Result<Delivery, String>,
    /// The text the agent is given with the prompt that is not the user's,
    /// without empty items, or why the context sent is not one.
    pub context: Result<Vec<String>, String>,
}

impl PromptMeta {
    /// Reads `meta`. A key that is not a string is kept as an empty one, so
    /// that the session rejects it rather than taking it for no key.
    pub fn read(meta: Option<&Meta>) -> Self {
        let Some(meta) = meta else {
            return Self {
                key: None,
                delivery: Ok(Delivery::default()),
                context: Ok(Vec::new()),
            };
        };
        let key = meta.get(IDEMPOTENCY_KEY).and_then(|key| match key {
            serde_json::Value::Null => None,
            serde_json::Value::String(key) => Some(key.clone()),
            _ => Some(String::new()),
        });
        let delivery = match meta.get(META).and_then(|ours| ours.get(DELIVERY)) {
            None | Some(serde_json::Value::Null) => Ok(Delivery::default()),
            Some(delivery) => serde_json::from_value(delivery.clone()).map_err(|_| {
                format!("a delivery is \"now\", \"next\" or \"later\", not {delivery}")
            }),
        };
        let context = match meta.get(META).and_then(|ours| ours.get(CONTEXT)) {
            None | Some(serde_json::Value::Null) => Ok(Vec::new()),
            Some(context) => serde_json::from_value::<Vec<String>>(context.clone())
                .map(|items| {
                    items
                        .into_iter()
                        .filter(|item| !item.trim().is_empty())
                        .collect()
                })
                .map_err(|_| format!("a context is a list of strings, not {context}")),
        };
        Self {
            key,
            delivery,
            context,
        }
    }
}

/// A queued prompt, as the extension methods list it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeldPrompt {
    pub prompt_id: String,
    pub prompt: Vec<ContentBlock>,
    /// How it reaches the agent, as the agent honours it.
    pub delivery: Delivery,
}

impl From<Held> for HeldPrompt {
    fn from(held: Held) -> Self {
        Self {
            prompt_id: held.id.0,
            prompt: held.prompt,
            delivery: held.delivery,
        }
    }
}

/// Lists the prompts a session queues, in the order they will be taken.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonRpcRequest)]
#[request(method = "_acp-adapter/queue/list", response = QueueListResponse)]
#[serde(rename_all = "camelCase")]
pub struct QueueListRequest {
    pub session_id: SessionId,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonRpcResponse)]
#[serde(rename_all = "camelCase")]
pub struct QueueListResponse {
    pub prompts: Vec<HeldPrompt>,
}

/// Removes a queued prompt. Its `session/prompt` request is answered with
/// the stop reason `cancelled`. One delivered to the agent is answered once
/// the agent gave it back, or kept it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonRpcRequest)]
#[request(method = "_acp-adapter/queue/remove", response = QueueRemoveResponse)]
#[serde(rename_all = "camelCase")]
pub struct QueueRemoveRequest {
    pub session_id: SessionId,
    pub prompt_id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonRpcResponse)]
#[serde(rename_all = "camelCase")]
pub struct QueueRemoveResponse {
    /// False when no queued prompt has that id, as when the agent already
    /// took it in, or when the agent keeps it.
    pub removed: bool,
}

/// Changes how a queued prompt is delivered. One delivered to the agent is
/// answered once the agent gave it back, or kept it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonRpcRequest)]
#[request(method = "_acp-adapter/queue/deliver", response = QueueDeliverResponse)]
#[serde(rename_all = "camelCase")]
pub struct QueueDeliverRequest {
    pub session_id: SessionId,
    pub prompt_id: String,
    pub delivery: Delivery,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonRpcResponse)]
#[serde(rename_all = "camelCase")]
pub struct QueueDeliverResponse {
    pub status: Redelivery,
}

/// The prompts a session queues changed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonRpcNotification)]
#[notification(method = "_acp-adapter/queue/changed")]
#[serde(rename_all = "camelCase")]
pub struct QueueChangedNotification {
    pub session_id: SessionId,
    pub prompts: Vec<HeldPrompt>,
}

/// How much of the account's usage limits is used, as the agent of a
/// session reported it. Each tells every limit the agent reported, so it
/// replaces the one before.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonRpcNotification)]
#[notification(method = "_acp-adapter/usage-limits/changed")]
#[serde(rename_all = "camelCase")]
pub struct UsageLimitsChangedNotification {
    pub session_id: SessionId,
    #[serde(flatten)]
    pub usage: AccountUsage,
}

/// What a session's agent is at while nothing of it is told yet. Each tells
/// the whole of it, so it replaces the one before; null once it ended. It is
/// no part of the conversation: it is never recorded or replayed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonRpcNotification)]
#[notification(method = "_acp-adapter/session/activity")]
#[serde(rename_all = "camelCase")]
pub struct ActivityNotification {
    pub session_id: SessionId,
    pub activity: Option<Doing>,
}

/// Describes how to resume an idle conversation in its native UI (ACP v2 only).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonRpcRequest)]
#[request(method = "_acp-adapter/session/tui", response = TuiResponse)]
#[serde(rename_all = "camelCase")]
pub struct TuiRequest {
    pub session_id: SessionId,
}

/// Describes a private native continuation, not a conversation update. The
/// caller must release the ACP writer before executing it in a terminal.
#[derive(Clone, PartialEq, Serialize, Deserialize, JsonRpcResponse)]
pub struct TuiResponse {
    pub terminal: agent_client_protocol::v1::schema::CreateTerminalRequest,
}

impl std::fmt::Debug for TuiResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TuiResponse(<private command>)")
    }
}

/// Reports adapter-owned idleness without consulting native history (ACP v2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonRpcRequest)]
#[request(method = "_acp-adapter/session/idle", response = IdleResponse)]
#[serde(rename_all = "camelCase")]
pub struct IdleRequest {
    pub session_id: SessionId,
}

/// A snapshot of the prompt boundary, never permission to perform an action.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonRpcResponse)]
pub struct IdleResponse {
    pub idle: bool,
}

/// Asks what fills a session's context window, whether a turn runs or not
/// (ACP v2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonRpcRequest)]
#[request(method = "_acp-adapter/session/context", response = ContextResponse)]
#[serde(rename_all = "camelCase")]
pub struct ContextRequest {
    pub session_id: SessionId,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonRpcResponse)]
#[serde(transparent)]
pub struct ContextResponse(pub ContextBreakdown);

/// Asks for the MCP servers of a session's agent, whether a turn runs or not
/// (ACP v2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonRpcRequest)]
#[request(method = "_acp-adapter/session/mcp", response = McpResponse)]
#[serde(rename_all = "camelCase")]
pub struct McpRequest {
    pub session_id: SessionId,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonRpcResponse)]
pub struct McpResponse {
    pub servers: Vec<McpServerState>,
}

/// Changes one MCP server (ACP v2).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonRpcRequest)]
#[request(method = "_acp-adapter/session/mcp/change", response = McpChangeResponse)]
#[serde(rename_all = "camelCase")]
pub struct McpChangeRequest {
    pub session_id: SessionId,
    pub server: String,
    #[serde(flatten)]
    pub change: McpChange,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonRpcResponse)]
#[serde(rename_all = "camelCase")]
pub struct McpChangeResponse {
    /// The address the user opens to go on signing in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in_url: Option<String>,
}

/// Captures the adapter-owned state of an idle session (ACP v2 only).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonRpcRequest)]
#[request(method = "_acp-adapter/session/checkpoint", response = CheckpointResponse)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointRequest {
    pub session_id: SessionId,
}

/// A private token: preserve it unchanged and never put it in a conversation log.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionCheckpoint(pub(crate) String);

impl std::fmt::Debug for SessionCheckpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionCheckpoint(<opaque>)")
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonRpcResponse)]
pub struct CheckpointResponse {
    pub checkpoint: SessionCheckpoint,
}

/// Restores a checkpoint after resuming its conversation, before any prompt.
#[cfg(feature = "v2")]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonRpcRequest)]
#[request(method = "_acp-adapter/session/restore", response = RestoreResponse)]
#[serde(rename_all = "camelCase")]
pub struct RestoreRequest {
    pub session_id: SessionId,
    pub checkpoint: SessionCheckpoint,
    /// The folder the checkpoint was taken in, when the client moved the
    /// conversation out of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<std::path::PathBuf>,
}

#[cfg(feature = "v2")]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonRpcResponse)]
#[serde(rename_all = "camelCase")]
pub struct RestoreResponse {
    pub config_options: Vec<agent_client_protocol::v2::schema::SessionConfigOption>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::v1::schema::ToolKind;
    use serde_json::json;

    #[test]
    fn an_activity_reads_as_the_extension_s_format_says() {
        for (activity, expected) in [
            (
                Some(Doing::Thinking {
                    started_at: 5,
                    tokens: Some(350),
                }),
                json!({ "type": "thinking", "startedAt": 5, "tokens": 350 }),
            ),
            (
                Some(Doing::Thinking {
                    started_at: 5,
                    tokens: None,
                }),
                json!({ "type": "thinking", "startedAt": 5 }),
            ),
            (
                Some(Doing::ToolInput {
                    name: "Write".into(),
                    kind: ToolKind::Edit,
                    path: Some("/work/mock.html".into()),
                    lines: Some(312),
                    started_at: 5,
                }),
                json!({
                    "type": "tool_input", "name": "Write", "kind": "edit",
                    "path": "/work/mock.html", "lines": 312, "startedAt": 5,
                }),
            ),
            (
                Some(Doing::ToolInput {
                    name: "mcp__x__y".into(),
                    kind: ToolKind::Other,
                    path: None,
                    lines: None,
                    started_at: 5,
                }),
                json!({ "type": "tool_input", "name": "mcp__x__y", "kind": "other", "startedAt": 5 }),
            ),
            (None, json!(null)),
        ] {
            let notification = ActivityNotification {
                session_id: SessionId::new("s"),
                activity,
            };
            assert_eq!(
                serde_json::to_value(notification).unwrap(),
                json!({ "sessionId": "s", "activity": expected })
            );
        }
    }

    fn meta(value: serde_json::Value) -> Meta {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn a_prompt_without_meta_has_no_key_and_is_delivered_later() {
        assert_eq!(
            PromptMeta::read(None),
            PromptMeta {
                key: None,
                delivery: Ok(Delivery::Later),
                context: Ok(Vec::new()),
            }
        );
    }

    #[test]
    fn the_key_and_the_delivery_are_read_from_meta() {
        let read = PromptMeta::read(Some(&meta(
            json!({ "idempotencyKey": "k1", "acpAdapter": { "delivery": "now" } }),
        )));
        assert_eq!(
            read,
            PromptMeta {
                key: Some("k1".into()),
                delivery: Ok(Delivery::Now),
                context: Ok(Vec::new()),
            }
        );
    }

    #[test]
    fn a_null_delivery_is_later_and_an_unknown_one_is_kept_to_be_rejected() {
        let read = |delivery| {
            PromptMeta::read(Some(&meta(
                json!({ "acpAdapter": { "delivery": delivery } }),
            )))
            .delivery
        };
        assert_eq!(read(json!(null)), Ok(Delivery::Later));
        assert_eq!(read(json!("next")), Ok(Delivery::Next));
        assert!(read(json!("soon")).is_err());
        assert!(read(json!(true)).is_err());
    }

    #[test]
    fn a_prompt_without_context_has_none() {
        assert_eq!(PromptMeta::read(None).context, Ok(Vec::new()));
        let read = |context| {
            PromptMeta::read(Some(&meta(json!({ "acpAdapter": { "context": context } })))).context
        };
        assert_eq!(read(json!(null)), Ok(Vec::new()));
        assert_eq!(read(json!([])), Ok(Vec::new()));
    }

    #[test]
    fn the_context_is_read_in_order_and_its_empty_items_are_skipped() {
        let read = PromptMeta::read(Some(&meta(json!({
            "acpAdapter": { "context": ["The timeline is empty.", "", "  \n", "Name: work"] }
        }))));
        assert_eq!(
            read.context,
            Ok(vec!["The timeline is empty.".into(), "Name: work".into()])
        );
    }

    #[test]
    fn a_context_that_is_not_a_list_of_text_is_kept_to_be_rejected() {
        let read = |context| {
            PromptMeta::read(Some(&meta(json!({ "acpAdapter": { "context": context } })))).context
        };
        assert!(read(json!("a reminder")).is_err());
        assert!(read(json!(["a reminder", 7])).is_err());
        assert!(read(json!({ "text": "a reminder" })).is_err());
    }

    #[test]
    fn steer_is_no_longer_read() {
        let read = PromptMeta::read(Some(&meta(json!({ "acpAdapter": { "steer": true } }))));
        assert_eq!(read.delivery, Ok(Delivery::Later));
    }

    #[test]
    fn a_queued_prompt_is_listed_with_its_delivery() {
        let listed = serde_json::to_value(HeldPrompt {
            prompt_id: "p1".into(),
            prompt: Vec::new(),
            delivery: Delivery::Next,
        })
        .unwrap();
        assert_eq!(
            listed,
            json!({ "promptId": "p1", "prompt": [], "delivery": "next" })
        );
    }

    #[test]
    fn a_change_of_delivery_is_answered_with_its_status() {
        for (status, name) in [
            (Redelivery::Changed, "changed"),
            (Redelivery::Taken, "taken"),
            (Redelivery::Kept, "kept"),
            (Redelivery::Absent, "absent"),
        ] {
            assert_eq!(
                serde_json::to_value(QueueDeliverResponse { status }).unwrap(),
                json!({ "status": name })
            );
        }
    }

    #[test]
    fn a_null_key_is_no_key_and_a_key_of_another_type_is_kept_to_be_rejected() {
        assert_eq!(
            PromptMeta::read(Some(&meta(json!({ "idempotencyKey": null })))).key,
            None
        );
        assert_eq!(
            PromptMeta::read(Some(&meta(json!({ "idempotencyKey": 7 })))).key,
            Some(String::new())
        );
    }
}
