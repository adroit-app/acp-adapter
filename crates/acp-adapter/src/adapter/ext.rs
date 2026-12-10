//! acp-adapter's own additions to ACP v1: what v2 makes part of the protocol,
//! offered to v1 clients as `_meta` fields and extension methods.
//!
//! - `_meta.idempotencyKey` on `session/prompt`: v2's `idempotencyKey`.
//! - `_meta.acpAdapter.steer` on `session/prompt`: stop the turn in flight and
//!   take this prompt next.
//! - `_acp-adapter/queue/list` and `_acp-adapter/queue/remove`: the prompts
//!   held while a turn runs, and withdrawing one.
//! - `_acp-adapter/queue/changed`: sent whenever the held prompts change.
//! - `_acp-adapter/usage-limits/changed`: how much of the account's usage
//!   limits is used, as the agent reports it during a session.

use agent_client_protocol::v1::schema::{ContentBlock, Meta, SessionId};
use agent_client_protocol::{JsonRpcNotification, JsonRpcRequest, JsonRpcResponse};
use serde::{Deserialize, Serialize};

use crate::adapter::session::Held;
use crate::usage::AccountUsage;

/// The `_meta` key of the idempotency key.
pub const IDEMPOTENCY_KEY: &str = "idempotencyKey";

/// The `_meta` key acp-adapter's own fields live under.
pub const META: &str = "acpAdapter";

/// What a prompt's `_meta` asks of acp-adapter.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PromptMeta {
    pub key: Option<String>,
    pub steer: bool,
}

impl PromptMeta {
    /// Reads `meta`. A key that is not a string is kept as an empty one, so
    /// that the session rejects it rather than taking it for no key.
    pub fn read(meta: Option<&Meta>) -> Self {
        let Some(meta) = meta else {
            return Self::default();
        };
        let key = meta.get(IDEMPOTENCY_KEY).and_then(|key| match key {
            serde_json::Value::Null => None,
            serde_json::Value::String(key) => Some(key.clone()),
            _ => Some(String::new()),
        });
        let steer = meta
            .get(META)
            .and_then(|ours| ours.get("steer"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        Self { key, steer }
    }
}

/// A held prompt, as the extension methods list it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeldPrompt {
    pub prompt_id: String,
    pub prompt: Vec<ContentBlock>,
}

impl From<Held> for HeldPrompt {
    fn from(held: Held) -> Self {
        Self {
            prompt_id: held.id.0,
            prompt: held.prompt,
        }
    }
}

/// Lists the prompts a session holds, in the order they will be taken.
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

/// Withdraws a held prompt. Its `session/prompt` request is answered with
/// the stop reason `cancelled`.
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
    /// False when no held prompt has that id, as when the agent already took
    /// it.
    pub removed: bool,
}

/// The prompts a session holds changed.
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
    use serde_json::json;

    fn meta(value: serde_json::Value) -> Meta {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn a_prompt_without_meta_has_no_key_and_does_not_steer() {
        assert_eq!(PromptMeta::read(None), PromptMeta::default());
    }

    #[test]
    fn the_key_and_steering_are_read_from_meta() {
        let read = PromptMeta::read(Some(&meta(
            json!({ "idempotencyKey": "k1", "acpAdapter": { "steer": true } }),
        )));
        assert_eq!(
            read,
            PromptMeta {
                key: Some("k1".into()),
                steer: true
            }
        );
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
